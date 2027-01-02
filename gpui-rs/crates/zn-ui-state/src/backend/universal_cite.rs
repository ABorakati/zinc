//! Universal Floating Citation Picker ("SmartCite Anywhere") & Document Citation Scanner
//! state methods on [`AppState`].

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::Result;
use gpui::{ClipboardItem, Context};
use serde_json::{Value, json};
#[cfg(not(target_arch = "wasm32"))]
use zn_doc_cite::default_scanned_output_path;
use zn_doc_cite::{
    ClipboardRefreshResult, ScanDocumentOptions, ScanDocumentResult, ScanPreviewResult, UniversalCiteFormat, UniversalCiteItem, UniversalCiteOptions, UniversalCiteOutput, normalize_latex_command, refresh_clipboard_citations as runtime_refresh_clipboard, format_universal_cluster, preview_scan_document, scan_and_format_document,
};
use zn_db::db::items::{ListOptions, get_item_detail};
#[cfg(not(target_arch = "wasm32"))]
use zn_doc_cite::DocWatchMode;
#[cfg(not(target_arch = "wasm32"))]
use zn_services::CiteFolderConfig;
#[cfg(not(target_arch = "wasm32"))]
use zn_services::CiteWatchConfig;
use zn_doc_cite::DocWatchConfig;

use super::AppState;
use crate::types::{
    ActiveDialog, CitationTab, CitationWindowPlace, EDGE_CITE_SIDEBAR_MAX_W, EDGE_CITE_SIDEBAR_MIN_W, ToastKind,
    default_edge_cite_sidebar_width,
};

/// Prefix used for Universal Floating Citation Picker synthetic dialog IDs.
pub const UNIVERSAL_CITE_DIALOG_PREFIX: &str = "universal-cite-";

/// Kind string identifying Universal Floating Citation Picker dialogs inside `IntegrationDialogView`.
pub const UNIVERSAL_CITE_DIALOG_KIND: &str = "universal_citation";

/// Callback signature for writing plain text, and rich HTML when there is any, to the native OS
/// clipboard so that it stays there after Zinc closes. Returns `false` when that is not possible.
pub type RichClipboardWriter = Arc<dyn Fn(&str, Option<&str>) -> bool + Send + Sync>;

/// Callback signature for asking the OS which app is in front
/// (see `zn_doc_cite::normalize_app_id`).
pub type ForegroundAppFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Callback signature for reading `(plain_text, rich_html)` from the native OS clipboard.
pub type RichClipboardReader = Arc<dyn Fn() -> (Option<String>, Option<String>) + Send + Sync>;

/// Callback signature for dispatching a native OS paste keystroke (`Ctrl+V` / `Cmd+V`) into the
/// previously focused writing application. Returns `true` if the paste event was dispatched, or
/// `false` when synthetic input is unavailable or blocked.
pub type SystemPasteFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// Put one copy on the clipboard. The native writer keeps both forms and outlives Zinc, so
/// GPUI's own plain-text copy, which would replace it, is only the fallback.
pub(super) fn write_clipboard(
    writer: Option<&RichClipboardWriter>,
    plain: &str,
    html: Option<&str>,
    cx: &mut gpui::App,
) {
    if !writer.is_some_and(|write| write(plain, html)) {
        cx.write_to_clipboard(ClipboardItem::new_string(plain.to_owned()));
    }
}

/// The command that opens the citation picker, to bind to a key in the desktop's settings.
#[cfg(not(target_arch = "wasm32"))]
pub fn cite_picker_command() -> String {
    // An AppImage runs from a folder that is gone once it closes; `APPIMAGE` is the file itself.
    let exe = std::env::var_os("APPIMAGE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("zinc-gpui"));
    cite_picker_command_for(&exe)
}

#[cfg(not(target_arch = "wasm32"))]
fn cite_picker_command_for(exe: &Path) -> String {
    let exe = exe.to_string_lossy();
    let plain = |c: char| c.is_alphanumeric() || "/\\:._-+".contains(c);
    if exe.chars().all(plain) {
        format!("{exe} --cite-picker")
    } else {
        format!("\"{exe}\" --cite-picker")
    }
}

/// Whether nobody can see a main window: every one is closed, whichever was the first or the last,
/// or the only one is in the tray.
fn is_main_window_closed(open: usize, in_tray: bool) -> bool {
    open <= usize::from(in_tray)
}

/// How many citation styles used last are remembered.
pub const RECENT_CITE_STYLES: usize = 3;

/// Whether the person is in a window of Zinc right now. Wayland does not say which other app is in
/// front, but every desktop says this.
fn is_zinc_in_front(cx: &gpui::App) -> bool {
    cx.active_window().is_some()
}

/// Add the items of other libraries whose keys are in `texts`. Only those: a marker that names
/// just author and year must not become ambiguous by a copy of the paper in a group.
fn add_mentioned(items: &mut Vec<Value>, others: Vec<Value>, texts: &[&str]) {
    items.extend(others.into_iter().filter(|item| {
        ["key", "citationKey"]
            .iter()
            .filter_map(|field| item.get(*field).and_then(Value::as_str))
            .any(|key| !key.is_empty() && texts.iter().any(|text| text.contains(key)))
    }));
}

/// An item for [`AppState::open_cite_picker_with`].
pub(super) fn picker_item(key: &str, data: &serde_json::Map<String, Value>, page: &str) -> Value {
    let cols = zn_db::db::keys::derive_columns(data);
    json!({
        "key": key,
        "title": cols.title,
        "creators": cols.creators_summary,
        "year": cols.year.map(|y| y.to_string()).unwrap_or_default(),
        "citationKey": data.get("citationKey").and_then(Value::as_str).unwrap_or_default(),
        "locator": page,
        "label": "page",
    })
}

impl AppState {
    /// Register the desktop native rich-HTML clipboard writer (`CF_HTML` on Windows,
    /// `NSPasteboard` on macOS, X11/Wayland on Linux). On `wasm32` or headless tests this
    /// stays `None` and GPUI's built-in plain-text clipboard is used.
    pub fn set_rich_clipboard_writer(&mut self, writer: RichClipboardWriter) {
        self.cite_rt.rich_clipboard_writer = Some(writer);
    }

    /// Register the desktop native rich-HTML clipboard reader so Clipboard Format & Refresh
    /// can inspect `#zn-cite:` anchors copied from Google Docs, Word, LibreOffice, or email.
    pub fn set_rich_clipboard_reader(&mut self, reader: RichClipboardReader) {
        self.cite_rt.rich_clipboard_reader = Some(reader);
    }

    /// Register the desktop native synthetic paste callback (`SendInput` on Windows, `osascript`
    /// on macOS, `wtype`/`ydotool`/`xdotool` on Linux) for direct citation insertion.
    pub fn set_system_paste_fn(&mut self, f: SystemPasteFn) {
        self.cite_rt.system_paste_fn = Some(f);
    }

    /// Register how to find out which app the user is citing in.
    pub fn set_foreground_app_fn(&mut self, f: ForegroundAppFn) {
        self.cite_rt.foreground_app_fn = Some(f);
    }

    /// Whether a citation the user chose to insert is still on its way to the writing app.
    pub fn has_pending_paste(&self) -> bool {
        self.cite_rt.pending_pastes > 0
    }

    /// Name of the app the open picker was called from, when the desktop tells.
    pub fn universal_picker_app_name(&self) -> Option<&str> {
        self.cite_rt
            .universal_picker_app
            .as_deref()
            .map(zn_doc_cite::app_display_name)
    }

    /// Wait `delay_ms` so the citation manager hides and returns OS focus to the writing app,
    /// invoke the registered [`SystemPasteFn`], optionally wait briefly (`80ms`) and reopen a
    /// pinned sidebar without stealing focus back from the user's editor. Shows a subtle fallback
    /// info toast if synthetic paste is unavailable or returns `false`.
    pub fn trigger_system_paste_and_reopen(
        &mut self,
        delay_ms: u64,
        reopen_sidebar: bool,
        cx: &mut Context<Self>,
    ) {
        self.cite_rt.pending_pastes += 1;
        let paste_fn = self.cite_rt.system_paste_fn.clone();
        cx.spawn(async move |this, cx| {
            if delay_ms > 0 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay_ms))
                    .await;
            }
            let pasted = match paste_fn {
                Some(f) => cx.background_executor().spawn(async move { f() }).await,
                None => false,
            };
            if reopen_sidebar {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(80))
                    .await;
            }
            let _ = this.update(cx, |st, cx| {
                st.cite_rt.pending_pastes -= 1;
                if reopen_sidebar {
                    st.set_edge_cite_sidebar_open_with_focus(true, false, cx);
                }
                if !pasted {
                    #[cfg(target_os = "macos")]
                    let msg = "Copied — press Cmd+V to paste";
                    #[cfg(not(target_os = "macos"))]
                    let msg = "Copied — press Ctrl+V to paste";
                    st.toast(msg, None, ToastKind::Info, cx);
                }
            });
        })
        .detach();
    }

    /// Wait `delay_ms` so the citation manager hides and returns OS focus to the writing app,
    /// then invoke the registered [`SystemPasteFn`]. Shows a subtle fallback info toast only if
    /// synthetic paste is unavailable or returns `false`.
    pub fn trigger_system_paste_async(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        self.trigger_system_paste_and_reopen(delay_ms, false, cx);
    }

    /// Output format to open the Universal Floating Citation Picker with: the one the user picked
    /// for the app they came from, else the one that app takes. When the app is unknown, the last
    /// format picked, else the configured default.
    pub fn effective_universal_picker_format(&self) -> UniversalCiteFormat {
        self.cite_rt
            .universal_picker_app
            .as_deref()
            .and_then(|app| {
                let picked = self.universal_picker_app_formats.get(app).copied();
                picked.or_else(|| zn_doc_cite::format_for_app(app))
            })
            .or(self.universal_picker_last_format)
            .unwrap_or(self.universal_picker_default_format)
    }

    /// Enable or disable the global hotkey for the Universal Floating Citation Picker.
    pub fn set_universal_picker_hotkey_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.universal_picker_hotkey_enabled == enabled {
            return;
        }
        self.universal_picker_hotkey_enabled = enabled;
        if !enabled {
            self.universal_hotkey_status = "Disabled".to_owned();
        }
        self.save_prefs_now();
        cx.notify();
    }

    /// Set the customizable global hotkey string (e.g. `Ctrl+Shift+C` or `Cmd+Shift+C`).
    pub fn set_universal_picker_hotkey(&mut self, hotkey: String, cx: &mut Context<Self>) {
        let trimmed = hotkey.trim().to_owned();
        if trimmed.is_empty() || self.universal_picker_hotkey == trimmed {
            return;
        }
        self.universal_picker_hotkey = trimmed;
        self.save_prefs_now();
        cx.notify();
    }

    /// Set the default output format for the Universal Floating Citation Picker.
    pub fn set_universal_picker_default_format(
        &mut self,
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) {
        self.universal_picker_default_format = format;
        self.universal_picker_last_format = Some(format);
        self.save_prefs_now();
        cx.notify();
    }

    /// Remember the output format chosen inside the floating picker, also for the app it was
    /// called from.
    pub fn set_universal_picker_last_format(
        &mut self,
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) {
        if self.effective_universal_picker_format() == format
            && self.universal_picker_last_format == Some(format)
        {
            return;
        }
        self.universal_picker_last_format = Some(format);
        if let Some(app) = self.cite_rt.universal_picker_app.clone() {
            if zn_doc_cite::format_for_app(&app) == Some(format) {
                self.universal_picker_app_formats.remove(&app);
            } else {
                self.universal_picker_app_formats.insert(app, format);
            }
        }
        self.save_prefs_now();
        cx.notify();
    }

    /// Set the LaTeX cite command (normalized to include leading `\`, e.g. `\parencite`).
    pub fn set_universal_picker_latex_command(&mut self, command: String, cx: &mut Context<Self>) {
        let norm = normalize_latex_command(&command);
        if self.universal_picker_latex_command == norm {
            return;
        }
        self.universal_picker_latex_command = norm;
        self.save_prefs_now();
        cx.notify();
    }

    /// Update the live runtime status of the OS global hotkey backend for Settings > Citations.
    pub fn set_universal_hotkey_status(
        &mut self,
        status: String,
        works: bool,
        cx: &mut Context<Self>,
    ) {
        if self.universal_hotkey_status != status || self.universal_hotkey_works != works {
            self.universal_hotkey_status = status;
            self.universal_hotkey_works = works;
            cx.notify();
        }
    }

    /// Pin or unpin the floating citation picker and edge citation sidebar so copying keeps it open.
    pub fn set_universal_picker_pinned(&mut self, pinned: bool, cx: &mut Context<Self>) {
        if self.universal_picker_pinned == pinned {
            return;
        }
        self.universal_picker_pinned = pinned;
        self.save_prefs_now();
        cx.notify();
    }

    /// Show or hide the slim right-edge citation pull tab. Disabling also collapses the sidebar.
    pub fn set_universal_picker_edge_tab_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let changed = self.universal_picker_edge_tab_enabled != enabled
            || (!enabled && self.edge_cite_sidebar_open);
        if !changed {
            return;
        }
        self.universal_picker_edge_tab_enabled = enabled;
        if !enabled {
            self.edge_cite_sidebar_open = false;
            self.citation_manager_docked = false;
        }
        self.save_prefs_now();
        cx.notify();
    }

    /// Persist the preferred width (logical px) of the docked right-edge citation sidebar,
    /// clamped to `EDGE_CITE_SIDEBAR_MIN_W..=EDGE_CITE_SIDEBAR_MAX_W`.
    pub fn set_edge_cite_sidebar_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let clamped = if width.is_finite() {
            width.clamp(EDGE_CITE_SIDEBAR_MIN_W, EDGE_CITE_SIDEBAR_MAX_W)
        } else {
            default_edge_cite_sidebar_width()
        };
        if (self.edge_cite_sidebar_width - clamped).abs() < 0.01 {
            return;
        }
        self.edge_cite_sidebar_width = clamped;
        self.save_prefs_now();
        cx.notify();
    }

    /// Open or collapse the docked right-edge citation sidebar with an explicit focus preference.
    /// Opening ensures the edge tab is enabled.
    pub fn set_edge_cite_sidebar_open_with_focus(
        &mut self,
        open: bool,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        let need_enable = open && !self.universal_picker_edge_tab_enabled;
        let focus_changed = open && self.edge_cite_sidebar_focus_on_open != focus;
        if self.edge_cite_sidebar_open == open && !need_enable && !focus_changed {
            return;
        }
        if open {
            self.edge_cite_sidebar_focus_on_open = focus;
            // Without the focus it only comes back after an Insert.
            if focus {
                self.note_calling_app(cx);
            }
        }
        self.edge_cite_sidebar_open = open;
        if need_enable {
            self.universal_picker_edge_tab_enabled = true;
            self.save_prefs_now();
        }
        cx.notify();
    }

    /// Open or collapse the docked right-edge citation sidebar. Opening ensures the edge tab is
    /// enabled and requests keyboard focus for the search input.
    pub fn set_edge_cite_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_edge_cite_sidebar_open_with_focus(open, true, cx);
    }

    /// Toggle the docked right-edge citation sidebar open or collapsed.
    pub fn toggle_edge_cite_sidebar(&mut self, cx: &mut Context<Self>) {
        let next = !self.edge_cite_sidebar_open;
        self.set_edge_cite_sidebar_open(next, cx);
    }

    /// Open the floating citation picker in Universal / Anywhere mode (not tied to a word-processor
    /// TCP socket). Never lifts the main Zinc library window when hosted in a standalone window.
    ///
    /// Kept at the side of the screen, it slides out there instead.
    pub fn open_universal_cite_picker(&mut self, cx: &mut Context<Self>) {
        self.read_citation_prefs_again();
        if self.citation_manager_docked && !cfg!(target_arch = "wasm32") {
            self.set_edge_cite_sidebar_open(true, cx);
        } else {
            self.show_cite_picker(Vec::new(), false, cx);
        }
    }

    /// Keep the Citation Manager at the side of the screen, with its tab there, or in a window.
    pub fn set_citation_manager_docked(&mut self, docked: bool, cx: &mut Context<Self>) {
        self.citation_manager_docked = docked;
        self.set_universal_picker_edge_tab_enabled(docked, cx);
        if docked && let Some(id) = self.open_picker_id().map(str::to_owned) {
            self.answer_integration_dialog(&id, "", None, cx);
        }
        self.save_prefs_now();
        cx.notify();
    }

    /// Remember the tab the person chose in the Citation Manager's window.
    pub fn set_citation_manager_tab(&mut self, tab: CitationTab, cx: &mut Context<Self>) {
        if self.citation_manager_tab != tab {
            self.citation_manager_tab = tab;
            self.save_prefs_now();
            cx.notify();
        }
    }

    /// Remember where the Citation Manager's window is and how big it was made.
    pub fn set_citation_window(&mut self, place: CitationWindowPlace, cx: &mut Context<Self>) {
        if self.citation_window == place {
            return;
        }
        self.citation_window = place.clone();
        // A window that is dragged changes its place many times a second.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let _ = this.update(cx, |st, _| {
                if st.citation_window == place {
                    st.save_prefs_now();
                }
            });
        })
        .detach();
    }

    /// The selected rows, as Copy Reference takes them.
    pub fn keys_to_cite(&self) -> &[String] {
        if self.selected_keys.is_empty() {
            self.primary_selected.as_slice()
        } else {
            &self.selected_keys
        }
    }

    /// Open the picker with the selected items filled in. A selected note or file stands for the
    /// item it belongs to. Without any selected item, nothing opens.
    pub fn open_cite_picker_with_selection(&mut self, cx: &mut Context<Self>) {
        let mut seen = std::collections::HashSet::new();
        let items: Vec<Value> = self
            .keys_to_cite()
            .iter()
            .filter_map(|key| {
                let mut key = key.clone();
                let mut data = get_item_detail(&*self.db, &key).ok()??.data;
                while let Some(parent) = data.get("parentItem").and_then(Value::as_str) {
                    key = parent.to_owned();
                    data = get_item_detail(&*self.db, &key).ok()??.data;
                }
                let kind = data.get("itemType").and_then(Value::as_str);
                let citable = !matches!(kind, Some("note" | "attachment"));
                (citable && seen.insert(key.clone())).then(|| picker_item(&key, &data, ""))
            })
            .collect();
        if !items.is_empty() {
            self.open_cite_picker_with(items, true, cx);
        }
    }

    /// Open the picker with `items` (see [`picker_item`]) already in the citation.
    pub(super) fn open_cite_picker_with(
        &mut self,
        items: Vec<Value>,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        self.read_citation_prefs_again();
        self.show_cite_picker(items, copy, cx);
    }

    /// Note which app the person comes from. Asked before the Citation Manager takes the focus;
    /// while it is open it has the focus itself, and the first answer stands.
    fn note_calling_app(&mut self, cx: &gpui::App) {
        let app = self.cite_rt.foreground_app_fn.as_ref().and_then(|app| app());
        let open = self.open_picker_id().is_some() || self.edge_cite_sidebar_open;
        if !open || app.is_some() {
            self.cite_rt.picker_from_zinc = app.is_none() && is_zinc_in_front(cx);
            self.cite_rt.universal_picker_app = app;
        }
    }

    /// `copy` puts the citation of `items` on the clipboard at once.
    fn show_cite_picker(&mut self, items: Vec<Value>, copy: bool, cx: &mut Context<Self>) {
        self.note_calling_app(cx);
        self.cite_rt.universal_picker_seq = self.cite_rt.universal_picker_seq.saturating_add(1);
        let id = format!(
            "{UNIVERSAL_CITE_DIALOG_PREFIX}{}",
            self.cite_rt.universal_picker_seq
        );
        let format = self.effective_universal_picker_format();
        let payload = json!({
            "style": self.cite_style,
            "format": format.id(),
            "latexCommand": self.universal_picker_latex_command,
            "copy": copy,
            "items": items,
        });
        let dlg = zn_engine_ctl::PendingIntegrationDialog {
            id,
            secret: String::new(),
            kind: UNIVERSAL_CITE_DIALOG_KIND.to_owned(),
            payload,
        };
        self.open_dialog = Some(ActiveDialog::IntegrationDialog(dlg));
        cx.notify();
    }

    fn open_picker_id(&self) -> Option<&str> {
        match &self.open_dialog {
            Some(ActiveDialog::IntegrationDialog(d)) if d.kind == UNIVERSAL_CITE_DIALOG_KIND => {
                Some(&d.id)
            }
            _ => None,
        }
    }

    /// Whether the Citation Manager is open, in its window or at the side of the screen.
    pub fn is_citation_manager_open(&self) -> bool {
        self.open_picker_id().is_some() || self.edge_cite_sidebar_open
    }

    /// The person clicked somewhere else, and the sidebar that is not pinned closes.
    pub fn leave_edge_cite_sidebar(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.citation_sidebar_left_at = Some(std::time::Instant::now());
        }
        self.set_edge_cite_sidebar_open(false, cx);
    }

    /// Whether the click that is being handled closed the sidebar already.
    fn just_left_sidebar(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            const ONE_CLICK: std::time::Duration = std::time::Duration::from_millis(500);
            self.citation_sidebar_left_at.take().is_some_and(|at| at.elapsed() < ONE_CLICK)
        }
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// The keys that open the Citation Manager from any app, when they are switched on and the
    /// desktop allows them.
    pub fn citation_manager_keys(&self) -> Option<String> {
        (self.universal_picker_hotkey_enabled
            && self.universal_hotkey_works
            && !cfg!(target_arch = "wasm32"))
        .then(|| self.universal_picker_hotkey.clone())
    }

    /// What the button in the top bar does: open the Citation Manager, or close the open one.
    pub fn toggle_citation_manager(&mut self, cx: &mut Context<Self>) {
        if !self.is_citation_manager_open() {
            if !self.just_left_sidebar() {
                self.open_universal_cite_picker(cx);
            }
            return;
        }
        if let Some(id) = self.open_picker_id().map(str::to_owned) {
            self.answer_integration_dialog(&id, "", None, cx);
        }
        self.set_edge_cite_sidebar_open(false, cx);
    }

    /// Whether the open picker was called from Zinc itself, where Insert has no document to paste
    /// into: then Copy is the main button.
    pub fn is_picker_from_zinc(&self) -> bool {
        self.cite_rt.picker_from_zinc
    }

    /// Use `style` for everything that is cited from now on, and remember it as used last.
    pub fn set_cite_style(&mut self, style: String, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.cite_style, style);
        for used in [old, self.cite_style.clone()] {
            self.recent_cite_styles.retain(|s| !s.eq_ignore_ascii_case(&used));
            self.recent_cite_styles.insert(0, used);
        }
        self.recent_cite_styles.truncate(RECENT_CITE_STYLES);
        self.refresh_cite_preview(cx);
        self.save_prefs_now();
        cx.notify();
    }

    /// Open the Document Citation Scanner (RTF / Markdown) modal.
    pub fn open_document_scanner(&mut self, cx: &mut Context<Self>) {
        self.open_dialog = Some(ActiveDialog::DocumentScanner);
        cx.notify();
    }

    /// Format a cluster from the Universal Citation Picker, remember the chosen format, copy both
    /// plain text and rich HTML (when applicable) to the clipboard, and return the rendered output.
    pub fn format_and_copy_universal_citation(
        &mut self,
        cluster: &[UniversalCiteItem],
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) -> Result<UniversalCiteOutput> {
        self.format_and_write_universal_clipboard(cluster, format, cx)
    }

    /// Quietly format and sync the active citation cluster to the clipboard (plain text + rich
    /// HTML when applicable) on every selection, format, or style change without spamming toasts.
    pub fn sync_universal_cluster_to_clipboard(
        &mut self,
        cluster: &[UniversalCiteItem],
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) -> Result<UniversalCiteOutput> {
        self.format_and_write_universal_clipboard(cluster, format, cx)
    }

    /// The citation key of an item, made now if it has none yet. Items saved while Zinc was
    /// closed have none, and `[@ABCD1234]` with Zotero's item key would match nothing in a
    /// bibliography file.
    pub(super) fn citation_key_or_make(&self, item_key: &str) -> Option<String> {
        let info = zn_services::bbt_service::key_info(&*self.db, item_key).ok()??;
        // A key made just now is Zinc's own change, not one from outside.
        self.services.acknowledge_db_self_write();
        (!info.key.is_empty()).then_some(info.key)
    }

    fn format_and_write_universal_clipboard(
        &mut self,
        cluster: &[UniversalCiteItem],
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) -> Result<UniversalCiteOutput> {
        let mut cluster = cluster.to_vec();
        for entry in &mut cluster {
            if (entry.citekey.trim().is_empty() || entry.citekey == entry.id)
                && let Some(key) = self.citation_key_or_make(&entry.id)
            {
                entry.citekey = key;
            }
        }

        let mut items_json = Vec::with_capacity(cluster.len());
        for entry in &cluster {
            if let Ok(Some(det)) = get_item_detail(&*self.db, &entry.id) {
                let mut map = det.data;
                map.entry("key".to_owned())
                    .or_insert_with(|| Value::String(entry.id.clone()));
                if !entry.citekey.trim().is_empty() {
                    map.entry("citationKey".to_owned())
                        .or_insert_with(|| Value::String(entry.citekey.clone()));
                }
                items_json.push(Value::Object(map));
            }
        }

        let opts = UniversalCiteOptions {
            format,
            style_id: self.cite_style.clone(),
            locale: None,
            latex_command: self.universal_picker_latex_command.clone(),
        };
        let output =
            format_universal_cluster(&*self.cite_runtime, &items_json, &cluster, &opts)?;

        write_clipboard(
            self.cite_rt.rich_clipboard_writer.as_ref(),
            &output.plain,
            output.html.as_deref(),
            cx,
        );

        cx.notify();
        Ok(output)
    }

    /// Read the OS clipboard (both rich HTML and plain text), renumber/restyle all `#zn-cite:`
    /// anchors or inline citation markers (`[@key]`, `{Author, Year}`), update or append the
    /// bibliography, and write the refreshed rich HTML + plain text back to the clipboard.
    pub fn refresh_clipboard_citations(
        &mut self,
        style_override: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<ClipboardRefreshResult> {
        let (native_plain, native_html) = self
            .cite_rt
            .rich_clipboard_reader
            .as_ref()
            .map(|r| r())
            .unwrap_or((None, None));
        let gpui_plain = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|s| !s.is_empty());
        let plain_in = native_plain.or(gpui_plain).unwrap_or_default();
        let html_in = native_html.as_deref();

        if plain_in.trim().is_empty() && html_in.map(str::trim).unwrap_or("").is_empty() {
            let empty = ClipboardRefreshResult {
                plain: String::new(),
                html: String::new(),
                citations_found: 0,
                unique_items: 0,
                unresolved: Vec::new(),
                bibliography_updated: false,
            };
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastClipboardEmpty).to_string(),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastClipboardRefreshHint).to_string().into()),
                ToastKind::Info,
                cx,
            );
            return Ok(empty);
        }

        let style_id = style_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.cite_style.as_str())
            .to_owned();
        let opts = ScanDocumentOptions {
            style_id,
            locale: None,
            kind: None,
            include_bibliography: true,
        };
        let mut library_items = self.load_all_library_items_json();
        add_mentioned(
            &mut library_items,
            self.items_of_other_libraries(),
            &[&plain_in, html_in.unwrap_or_default()],
        );
        let result = runtime_refresh_clipboard(
            &plain_in,
            html_in,
            &library_items,
            &*self.cite_runtime,
            &opts,
        )?;

        if result.citations_found == 0 {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastNoCitationsInClipboard).to_string(),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastCopyCiteMarkersHint).to_string().into()),
                ToastKind::Info,
                cx,
            );
            return Ok(result);
        }

        write_clipboard(
            self.cite_rt.rich_clipboard_writer.as_ref(),
            &result.plain,
            Some(&result.html),
            cx,
        );

        let detail = if result.bibliography_updated {
            format!(
                "Updated {} citation(s) + bibliography ({} source(s)) — paste (Ctrl+V) to apply",
                result.citations_found, result.unique_items
            )
        } else {
            format!(
                "Updated {} citation(s) — paste (Ctrl+V) to apply",
                result.citations_found
            )
        };
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastClipboardCitesRefreshed).to_string(),
            Some(detail),
            ToastKind::Success,
            cx,
        );
        cx.notify();
        Ok(result)
    }

    /// Non-blocking async version of [`Self::refresh_clipboard_citations`] used by interactive
    /// UI buttons (Edge Citation Sidebar & Universal Citation Picker) so native clipboard IPC
    /// (`wl-paste` / `xclip` / `CF_HTML` / `NSPasteboard`) and `citeproc-rs` formatting run off
    /// the GPUI UI thread without stalling a single frame.
    pub fn refresh_clipboard_citations_async(
        &mut self,
        style_override: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let reader = self.cite_rt.rich_clipboard_reader.clone();
        let writer = self.cite_rt.rich_clipboard_writer.clone();
        let gpui_plain = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|s| !s.is_empty());
        let style_id = style_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.cite_style.as_str())
            .to_owned();
        let mut library_items = self.load_all_library_items_json();
        let others = self.items_of_other_libraries();
        let runtime = Arc::clone(&self.cite_runtime);

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let (native_plain, native_html) = reader
                        .as_ref()
                        .map(|r| r())
                        .unwrap_or((None, None));
                    let plain_in = native_plain.or(gpui_plain).unwrap_or_default();
                    let html_in = native_html.as_deref();
                    if plain_in.trim().is_empty()
                        && html_in.map(str::trim).unwrap_or("").is_empty()
                    {
                        return Ok(None);
                    }
                    add_mentioned(
                        &mut library_items,
                        others,
                        &[&plain_in, html_in.unwrap_or_default()],
                    );
                    let opts = ScanDocumentOptions {
                        style_id,
                        locale: None,
                        kind: None,
                        include_bibliography: true,
                    };
                    let res = runtime_refresh_clipboard(
                        &plain_in,
                        html_in,
                        &library_items,
                        &*runtime,
                        &opts,
                    )?;
                    let written = res.citations_found > 0
                        && writer.is_some_and(|w| w(&res.plain, Some(&res.html)));
                    Ok::<_, anyhow::Error>(Some((res, written)))
                })
                .await;

            let _ = this.update(cx, |st, cx| match outcome {
                Ok(None) => {
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastClipboardEmpty).to_string(),
                        Some(
                            zn_i18n::t(zn_i18n::MsgId::ToastClipboardRefreshHint).to_string()
                                .into(),
                        ),
                        ToastKind::Info,
                        cx,
                    );
                }
                Ok(Some((result, _))) if result.citations_found == 0 => {
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastNoCitationsInClipboard).to_string(),
                        Some(
                            zn_i18n::t(zn_i18n::MsgId::ToastCopyCiteMarkersHint).to_string()
                                .into(),
                        ),
                        ToastKind::Info,
                        cx,
                    );
                }
                Ok(Some((result, written))) => {
                    if !written {
                        cx.write_to_clipboard(ClipboardItem::new_string(result.plain.clone()));
                    }
                    let detail = if result.bibliography_updated {
                        format!(
                            "Updated {} citation(s) + bibliography ({} source(s)) — paste (Ctrl+V) to apply",
                            result.citations_found, result.unique_items
                        )
                    } else {
                        format!(
                            "Updated {} citation(s) — paste (Ctrl+V) to apply",
                            result.citations_found
                        )
                    };
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastClipboardCitesRefreshed).to_string(),
                        Some(detail),
                        ToastKind::Success,
                        cx,
                    );
                    cx.notify();
                }
                Err(err) => {
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastClipboardRefreshFailed).to_string(),
                        Some(format!("{err:#}")),
                        ToastKind::Error,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Load all active library items as CSL-ready JSON objects with their citation keys attached.
    pub fn load_all_library_items_json(&self) -> Vec<Value> {
        self.library_items_json(self.library_id)
            .unwrap_or_default()
    }

    fn items_of_other_libraries(&self) -> Vec<Value> {
        self.libraries
            .iter()
            .filter(|library| library.id != self.library_id)
            .filter_map(|library| self.library_items_json(library.id))
            .flatten()
            .collect()
    }

    fn library_items_json(&self, library: i64) -> Option<Vec<Value>> {
        let mut opts = ListOptions {
            library: Some(library),
            // Generated keys are not in an item's own data; without them `[@key]` finds nothing.
            fields: vec!["citationKey".to_owned()],
            ..Default::default()
        };
        let (summaries, _) = super::list_all_items(&*self.db, &mut opts)?;

        let mut out = Vec::with_capacity(summaries.len());
        for summary in summaries {
            if matches!(summary.item_type.as_str(), "attachment" | "note" | "annotation") {
                continue;
            }
            if let Ok(Some(det)) = get_item_detail(&*self.db, &summary.key) {
                let mut map = det.data;
                map.entry("key".to_owned())
                    .or_insert_with(|| Value::String(summary.key.clone()));
                if let Some(ck) = summary
                    .fields
                    .as_ref()
                    .and_then(|f| f.get("citationKey"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    map.entry("citationKey".to_owned())
                        .or_insert_with(|| Value::String(ck.to_owned()));
                }
                out.push(Value::Object(map));
            }
        }
        Some(out)
    }

    /// Preview citations detected in a Markdown or RTF document string against this library.
    pub fn preview_document_scan(&self, content: &str, path: Option<&Path>) -> ScanPreviewResult {
        let library_items = self.load_all_library_items_json();
        preview_scan_document(content, &library_items, path, None)
    }

    /// Scan and format a Markdown or RTF document string using `style_id`.
    pub fn scan_document_citations(
        &self,
        content: &str,
        path: Option<&Path>,
        style_id: &str,
    ) -> Result<ScanDocumentResult> {
        let library_items = self.load_all_library_items_json();
        let opts = ScanDocumentOptions {
            style_id: if style_id.trim().is_empty() {
                self.cite_style.clone()
            } else {
                style_id.trim().to_owned()
            },
            locale: None,
            kind: None,
            include_bibliography: true,
        };
        scan_and_format_document(&*self.cite_runtime, content, &library_items, path, &opts)
    }

    /// Preview citations detected in a document file on disk (`.docx`, `.odt`, `.rtf`, `.md`, `.txt`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn preview_document_file(&self, input_path: &Path) -> Result<ScanPreviewResult> {
        let library_items = self.load_all_library_items_json();
        let opts = ScanDocumentOptions {
            style_id: self.cite_style.clone(),
            locale: None,
            kind: None,
            include_bibliography: true,
        };
        zn_doc_cite::preview_document_file(input_path, &library_items, &opts)
    }

    /// Read an input `.docx`, `.odt`, `.rtf`, or Markdown file, scan & format its citations
    /// through `citeproc-rs`, and write the formatted output to a new non-destructive file
    /// (`<name> (cited).<ext>`). An existing cited copy is never overwritten: the export uses
    /// `<name> (cited 2).<ext>`, `<name> (cited 3).<ext>`, … instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn scan_document_file_and_export(
        &self,
        input_path: &Path,
        style_id: &str,
    ) -> Result<(PathBuf, ScanDocumentResult)> {
        let bytes = std::fs::read(input_path)
            .with_context(|| format!("failed to read {}", input_path.display()))?;
        let library_items = self.load_all_library_items_json();
        let opts = ScanDocumentOptions {
            style_id: if style_id.trim().is_empty() {
                self.cite_style.clone()
            } else {
                style_id.trim().to_owned()
            },
            locale: None,
            kind: None,
            include_bibliography: true,
        };
        let (out_bytes, result) = zn_doc_cite::scan_document_bytes(
            Some(input_path),
            &bytes,
            &library_items,
            &*self.cite_runtime,
            &opts,
        )?;
        let out_path = write_new_cited_bytes(input_path, &out_bytes)?;
        Ok((out_path, result))
    }

    /// Start (or update) Watch-on-Save auto-formatting for a `.docx`, `.odt`, `.rtf`, or `.md` file.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_document_on_save(
        &mut self,
        source_path: PathBuf,
        style_id: String,
        mode: DocWatchMode,
        scan_now: bool,
        cx: &mut Context<Self>,
    ) {
        let effective_style = if style_id.trim().is_empty() {
            self.cite_style.clone()
        } else {
            style_id.trim().to_owned()
        };
        let label = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("document")
            .to_owned();
        let watched = DocWatchConfig {
            source_path: source_path.clone(),
            style_id: effective_style,
            mode,
            paused: false,
            // The message below says so.
            while_closed: true,
        };
        match self
            .watched_documents
            .iter_mut()
            .find(|doc| doc.source_path == source_path)
        {
            Some(doc) => *doc = watched,
            None => self.watched_documents.push(watched),
        }
        self.cite_watch_changed(cx);
        if scan_now && let Some(watch) = self.services.cite_watch() {
            watch.scan_now(source_path);
        }
        self.toast(
            zn_i18n::tf(zn_i18n::MsgId::ToastWatchingOnSave, &[("label", zn_i18n::Arg::Text(&label))]),
            Some(
                zn_i18n::t(zn_i18n::MsgId::ToastWatchOnSaveDesc).to_string()
                    .into(),
            ),
            ToastKind::Success,
            cx,
        );
    }

    /// Whether the main window is currently marked as minimized to the system tray.
    #[doc(hidden)]
    pub fn main_window_in_tray(&self) -> bool {
        self.main_window_in_tray
    }

    /// Tell how many main windows are open now and, when that changed, whether the first one is in
    /// the tray. Without one that anybody can see, documents the user did not allow to be refreshed
    /// then have to wait.
    pub fn set_main_windows(&mut self, open: usize, in_tray: Option<bool>) {
        if let Some(in_tray) = in_tray {
            self.main_window_in_tray = in_tray;
        }
        let closed = is_main_window_closed(open, self.main_window_in_tray);
        if self.main_window_closed == closed {
            return;
        }
        self.main_window_closed = closed;
        // Closing the window may have handed the watching over to the background engine.
        if !closed || self.is_watching_documents() {
            self.sync_cite_watch();
        }
    }

    /// Stop watching a document on save.
    pub fn unwatch_document(&mut self, source_path: &Path, cx: &mut Context<Self>) {
        self.watched_documents
            .retain(|doc| doc.source_path != source_path);
        self.cite_watch_changed(cx);
    }

    /// Change how a watched document is watched: paused or not, and in place or as a copy.
    pub fn update_watched_document(
        &mut self,
        source_path: &Path,
        change: impl FnOnce(&mut DocWatchConfig),
        cx: &mut Context<Self>,
    ) {
        if let Some(doc) = self
            .watched_documents
            .iter_mut()
            .find(|doc| doc.source_path == source_path)
        {
            change(doc);
            self.cite_watch_changed(cx);
        }
    }

    /// Open the system's folder dialog to pick a note folder, such as an Obsidian vault.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn choose_note_folder_to_watch(&mut self, style_id: String, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::StatePromptChooseMarkdownFolder)),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |st, cx| st.watch_note_folder(path, style_id, cx));
            }
        })
        .detach();
    }

    /// Keep the citations of every Markdown note below `path` current, in `style_id`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_note_folder(&mut self, path: PathBuf, style_id: String, cx: &mut Context<Self>) {
        match self
            .watched_note_folders
            .iter_mut()
            .find(|folder| folder.path == path)
        {
            Some(folder) => folder.style_id = style_id,
            None => self.watched_note_folders.push(CiteFolderConfig {
                path,
                style_id,
                paused: false,
                library: Some(PathBuf::from(&self.db_path)),
            }),
        }
        self.cite_watch_changed(cx);
    }

    pub fn unwatch_note_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.watched_note_folders
            .retain(|folder| folder.path != path);
        self.cite_watch_changed(cx);
    }

    pub fn set_note_folder_paused(&mut self, path: &Path, paused: bool, cx: &mut Context<Self>) {
        if let Some(folder) = self
            .watched_note_folders
            .iter_mut()
            .find(|folder| folder.path == path)
        {
            folder.paused = paused;
            self.cite_watch_changed(cx);
        }
    }

    /// Whether this process watches a document or note folder right now.
    pub fn is_watching_documents(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.services.is_watching_documents();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// Whether a document or note folder is to be watched after the window closes.
    pub fn watches_while_closed(&self) -> bool {
        self.watched_note_folders.iter().any(|folder| !folder.paused)
            || self.watched_documents.iter().any(|doc| doc.while_closed && !doc.paused)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn cite_watch_config(&self) -> CiteWatchConfig {
        CiteWatchConfig {
            documents: self
                .watched_documents
                .iter()
                .filter(|doc| doc.while_closed || !self.main_window_closed)
                .cloned()
                .collect(),
            folders: self.watched_note_folders.clone(),
            default_style: self.cite_style.clone(),
            include_paper_urls: self.cite_paper_article_urls,
        }
    }

    fn cite_watch_changed(&mut self, cx: &mut Context<Self>) {
        self.save_prefs_now();
        self.sync_cite_watch();
        // Nothing asks for a watched document, so the engine starts at login to look after it.
        #[cfg(not(target_arch = "wasm32"))]
        if zn_engine_ctl::zotero_compat::on_demand::set_watching_documents(self.watches_while_closed()) {
            self.sync_registration(cx);
        }
        cx.notify();
    }

    /// Hand the watched documents and folders to the background watcher.
    pub(crate) fn sync_cite_watch(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.services_rt.cite_watch_settings =
                (self.cite_style.clone(), self.cite_paper_article_urls);
            if self.is_demo {
                self.services.stop_cite_watch();
            } else {
                let config = self.cite_watch_config();
                self.services.configure_cite_watch(config);
            }
        }
    }

    /// Pick up what the background watcher did; `true` when the window should repaint.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_cite_watch(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(watch) = self.services.cite_watch() else {
            return false;
        };
        let status = watch.take_status();
        let updates = watch.take_updates();
        let (style, paper_urls) = &self.services_rt.cite_watch_settings;
        if *style != self.cite_style || *paper_urls != self.cite_paper_article_urls {
            self.sync_cite_watch();
        }
        let changed = status.is_some();
        if let Some(status) = status {
            if let Some(why) = &status.stopped
                && self.cite_watch_status.stopped.is_none()
            {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastCitationsNotUpdated).to_string(), Some(why.clone()), ToastKind::Error, cx);
            }
            self.cite_watch_status = status;
        }
        for update in updates {
            let name = update
                .output_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document");
            self.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastAutoFormattedDoc, &[("name", zn_i18n::Arg::Text(&name))]),
                Some(zn_i18n::tf(
                        zn_i18n::MsgId::ToastCitationsRefreshedOfTotal,
                        &[
                            ("matched", zn_i18n::Arg::Int(update.matched as i64)),
                            ("total", zn_i18n::Arg::Int(update.total as i64)),
                        ],
                    )),
                ToastKind::Success,
                cx,
            );
        }
        changed
    }
}

/// Most numbered cited copies (`(cited 2)` … `(cited N)`) one source file may accumulate.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CITED_COPIES: u32 = 10_000;

/// Destination for the `copy`-th cited export of `input`: `<name> (cited).<ext>` for the first,
/// `<name> (cited 2).<ext>` for the second, and so on.
#[cfg(not(target_arch = "wasm32"))]
fn numbered_cited_output_path(input: &Path, copy: u32) -> PathBuf {
    let first = default_scanned_output_path(input);
    if copy <= 1 {
        return first;
    }
    let stem = first
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document (cited)");
    let base = stem.strip_suffix(" (cited)").unwrap_or(stem);
    let name = match first.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{base} (cited {copy}).{ext}"),
        _ => format!("{base} (cited {copy})"),
    };
    first.with_file_name(name)
}

/// Write `bytes` to the first free cited destination of `input` and return its path.
///
/// The file is created with `create_new`, so an existing file (for example a cited copy the user
/// edited by hand) is never truncated, even if another process creates it concurrently.
#[cfg(not(target_arch = "wasm32"))]
fn write_new_cited_bytes(input: &Path, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write as _;

    for copy in 1..=MAX_CITED_COPIES {
        let path = numbered_cited_output_path(input, copy);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(bytes)
                    .with_context(|| format!("failed to write {}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("failed to create {}", path.display()));
            }
        }
    }
    anyhow::bail!(
        "too many cited copies of {} already exist; remove or rename some first",
        input.display()
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn write_new_cited_file(input: &Path, contents: &str) -> Result<PathBuf> {
    write_new_cited_bytes(input, contents.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PersistedPrefs;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn picker_command_can_be_pasted_as_one_program_and_one_argument() {
        assert_eq!(
            cite_picker_command_for(Path::new("/home/ann/AppImages/zinc.appimage")),
            "/home/ann/AppImages/zinc.appimage --cite-picker"
        );
        assert_eq!(
            cite_picker_command_for(Path::new("/home/ann/My Apps/zinc.appimage")),
            "\"/home/ann/My Apps/zinc.appimage\" --cite-picker"
        );
    }

    #[test]
    fn persisted_prefs_universal_picker_defaults_and_round_trip() {
        let defaults = PersistedPrefs::default();
        assert!(defaults.universal_picker_hotkey_enabled);
        assert_eq!(
            defaults.universal_picker_default_format,
            UniversalCiteFormat::PlainText
        );
        assert_eq!(defaults.universal_picker_last_format, None);
        assert_eq!(defaults.universal_picker_latex_command, "\\cite");

        let mut custom = defaults.clone();
        custom.universal_picker_hotkey_enabled = false;
        custom.universal_picker_hotkey = "Alt+Shift+Z".into();
        custom.universal_picker_default_format = UniversalCiteFormat::Pandoc;
        custom.universal_picker_last_format = Some(UniversalCiteFormat::Latex);
        custom.universal_picker_latex_command = "\\parencite".into();

        let json = serde_json::to_string(&custom).expect("serialize PersistedPrefs");
        let parsed: PersistedPrefs = serde_json::from_str(&json).expect("deserialize PersistedPrefs");
        assert!(!parsed.universal_picker_hotkey_enabled);
        assert_eq!(parsed.universal_picker_hotkey, "Alt+Shift+Z");
        assert_eq!(parsed.universal_picker_default_format, UniversalCiteFormat::Pandoc);
        assert_eq!(
            parsed.universal_picker_last_format,
            Some(UniversalCiteFormat::Latex)
        );
        assert_eq!(parsed.universal_picker_latex_command, "\\parencite");
    }

    #[test]
    fn documents_wait_exactly_while_no_main_window_can_be_seen() {
        use super::is_main_window_closed;
        // (windows open now, the first one is in the tray, closed for the user)
        for (what, open, in_tray, closed) in [
            ("the only window is open", 1, false, false),
            ("a second one is opened", 2, false, false),
            ("the first is closed, the second stays", 1, false, false),
            ("then the second is closed", 0, false, true),
            ("the first comes back from the Dock", 1, false, false),
            ("a second is opened and closed again", 1, false, false),
            ("the only window goes to the tray", 1, true, true),
            ("a second one opens meanwhile", 2, true, false),
            ("and is closed again", 1, true, true),
        ] {
            assert_eq!(is_main_window_closed(open, in_tray), closed, "{what}");
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod export_tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "zinc-cited-export-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn assert_repeat_exports_never_clobber(dir: &TempDir, input_name: &str, expected: [&str; 3]) {
        let input = dir.0.join(input_name);
        std::fs::write(&input, "source").expect("write source");

        let first = write_new_cited_file(&input, "export 1").expect("first export");
        assert_eq!(first, dir.0.join(expected[0]));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "export 1");

        // The user edits the cited copy by hand, then exports the same source again.
        std::fs::write(&first, "export 1 + manual edits").expect("edit cited copy");
        let second = write_new_cited_file(&input, "export 2").expect("second export");
        assert_eq!(second, dir.0.join(expected[1]));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "export 1 + manual edits");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "export 2");

        let third = write_new_cited_file(&input, "export 3").expect("third export");
        assert_eq!(third, dir.0.join(expected[2]));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "export 1 + manual edits");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "export 2");
        assert_eq!(std::fs::read_to_string(&third).unwrap(), "export 3");
        assert_eq!(std::fs::read_to_string(&input).unwrap(), "source");
    }

    #[test]
    fn repeat_markdown_export_keeps_manually_edited_cited_copies() {
        let dir = TempDir::new("md");
        assert_repeat_exports_never_clobber(
            &dir,
            "paper.md",
            ["paper (cited).md", "paper (cited 2).md", "paper (cited 3).md"],
        );
    }

    #[test]
    fn repeat_rtf_export_keeps_manually_edited_cited_copies() {
        let dir = TempDir::new("rtf");
        assert_repeat_exports_never_clobber(
            &dir,
            "manuscript.rtf",
            [
                "manuscript (cited).rtf",
                "manuscript (cited 2).rtf",
                "manuscript (cited 3).rtf",
            ],
        );
    }

    #[test]
    fn repeat_export_of_extensionless_and_dotted_names_is_numbered() {
        let dir = TempDir::new("names");
        assert_repeat_exports_never_clobber(
            &dir,
            "notes",
            ["notes (cited)", "notes (cited 2)", "notes (cited 3)"],
        );
        assert_repeat_exports_never_clobber(
            &dir,
            "draft v1.2.md",
            [
                "draft v1.2 (cited).md",
                "draft v1.2 (cited 2).md",
                "draft v1.2 (cited 3).md",
            ],
        );
    }

    #[test]
    fn export_skips_numbers_taken_by_other_files() {
        let dir = TempDir::new("gap");
        let input = dir.0.join("paper.md");
        std::fs::write(&input, "source").unwrap();
        std::fs::write(dir.0.join("paper (cited).md"), "a").unwrap();
        std::fs::write(dir.0.join("paper (cited 3).md"), "c").unwrap();

        let out = write_new_cited_file(&input, "new").unwrap();
        assert_eq!(out, dir.0.join("paper (cited 2).md"));
        let out = write_new_cited_file(&input, "newer").unwrap();
        assert_eq!(out, dir.0.join("paper (cited 4).md"));
        assert_eq!(std::fs::read_to_string(dir.0.join("paper (cited 3).md")).unwrap(), "c");
    }
}
