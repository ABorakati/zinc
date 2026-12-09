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
use zn_cite_runtime::default_scanned_output_path;
use zn_cite_runtime::{
    ScanDocumentOptions, ScanDocumentResult, ScanPreviewResult, UniversalCiteFormat,
    UniversalCiteItem, UniversalCiteOptions, UniversalCiteOutput, normalize_latex_command,
};
use zn_db::db::items::{ListOptions, get_item_detail, list_items};

use super::AppState;
use crate::types::{ActiveDialog, ToastKind};

/// Prefix used for Universal Floating Citation Picker synthetic dialog IDs.
pub const UNIVERSAL_CITE_DIALOG_PREFIX: &str = "universal-cite-";

/// Kind string identifying Universal Floating Citation Picker dialogs inside `IntegrationDialogView`.
pub const UNIVERSAL_CITE_DIALOG_KIND: &str = "universal_citation";

/// Callback signature for writing both plain text and rich HTML to the native OS clipboard.
pub type RichClipboardWriter = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

impl AppState {
    /// Register the desktop native rich-HTML clipboard writer (`CF_HTML` on Windows,
    /// `NSPasteboard` on macOS, X11/Wayland on Linux). On `wasm32` or headless tests this
    /// stays `None` and GPUI's built-in plain-text clipboard is used.
    pub fn set_rich_clipboard_writer(&mut self, writer: RichClipboardWriter) {
        self.rich_clipboard_writer = Some(writer);
    }

    /// Output format to open the Universal Floating Citation Picker with:
    /// remembers the last-used format, falling back to the configured default.
    pub fn effective_universal_picker_format(&self) -> UniversalCiteFormat {
        self.universal_picker_last_format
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

    /// Remember the last-used output format chosen inside the floating picker.
    pub fn set_universal_picker_last_format(
        &mut self,
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) {
        if self.universal_picker_last_format == Some(format) {
            return;
        }
        self.universal_picker_last_format = Some(format);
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
    pub fn set_universal_hotkey_status(&mut self, status: String, cx: &mut Context<Self>) {
        if self.universal_hotkey_status != status {
            self.universal_hotkey_status = status;
            cx.notify();
        }
    }

    /// Open the floating citation picker in Universal / Anywhere mode (not tied to a word-processor
    /// TCP socket). Never lifts the main Zinc library window when hosted in a standalone window.
    pub fn open_universal_cite_picker(&mut self, cx: &mut Context<Self>) {
        self.universal_picker_seq = self.universal_picker_seq.saturating_add(1);
        let id = format!("{UNIVERSAL_CITE_DIALOG_PREFIX}{}", self.universal_picker_seq);
        let format = self.effective_universal_picker_format();
        let payload = json!({
            "style": self.cite_style,
            "format": format.id(),
            "latexCommand": self.universal_picker_latex_command,
            "items": [],
        });
        let dlg = zn_services::PendingIntegrationDialog {
            id,
            secret: String::new(),
            kind: UNIVERSAL_CITE_DIALOG_KIND.to_owned(),
            payload,
        };
        self.open_dialog = Some(ActiveDialog::IntegrationDialog(dlg));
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
        self.universal_picker_last_format = Some(format);
        self.save_prefs_now();

        let mut items_json = Vec::with_capacity(cluster.len());
        for entry in cluster {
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
        let output = self
            .cite_runtime
            .format_universal_cluster(&items_json, cluster, &opts)?;

        // Always write plain text through GPUI so in-app tests and plain-text targets see it.
        cx.write_to_clipboard(ClipboardItem::new_string(output.plain.clone()));

        // On desktop, when rich HTML is available, write both plain text and rich HTML to the OS
        // clipboard so Google Docs, Notion, Word, Apple Pages, and email keep italics/superscripts.
        if let Some(ref html) = output.html
            && let Some(ref writer) = self.rich_clipboard_writer
        {
            let _ = writer(&output.plain, html);
        }

        self.toast(
            format!("Copied {}", format.label()),
            Some(output.plain.clone()),
            ToastKind::Success,
            cx,
        );
        cx.notify();
        Ok(output)
    }

    /// Load all active library items as CSL-ready JSON objects with their citation keys attached.
    pub fn load_all_library_items_json(&self) -> Vec<Value> {
        let opts = ListOptions {
            library: Some(self.library_id),
            limit: Some(100_000),
            ..Default::default()
        };
        let summaries = list_items(&*self.db, &opts)
            .map(|r| r.items)
            .unwrap_or_else(|_| self.items.clone());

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
        out
    }

    /// Preview citations detected in a Markdown or RTF document string against this library.
    pub fn preview_document_scan(&self, content: &str, path: Option<&Path>) -> ScanPreviewResult {
        let library_items = self.load_all_library_items_json();
        self.cite_runtime
            .preview_scan_document(content, &library_items, path, None)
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
        self.cite_runtime
            .scan_and_format_document(content, &library_items, path, &opts)
    }

    /// Read an input Markdown or RTF file, scan & format its citations through `citeproc-rs`,
    /// and write the formatted output to a new non-destructive file (`<name> (cited).<ext>`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn scan_document_file_and_export(
        &self,
        input_path: &Path,
        style_id: &str,
    ) -> Result<(PathBuf, ScanDocumentResult)> {
        let content = std::fs::read_to_string(input_path)
            .with_context(|| format!("failed to read {}", input_path.display()))?;
        let result = self.scan_document_citations(&content, Some(input_path), style_id)?;
        let out_path = default_scanned_output_path(input_path);
        std::fs::write(&out_path, &result.output)
            .with_context(|| format!("failed to write {}", out_path.display()))?;
        Ok((out_path, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PersistedPrefs;

    #[test]
    fn persisted_prefs_universal_picker_defaults_and_round_trip() {
        let defaults = PersistedPrefs::default();
        assert!(defaults.universal_picker_hotkey_enabled);
        assert_eq!(defaults.universal_picker_default_format, UniversalCiteFormat::Formatted);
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
}
