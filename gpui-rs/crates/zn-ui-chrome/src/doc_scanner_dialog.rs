//! Document Citation Scanner modal ("Scan Document Citations (RTF / Markdown)…").
//!
//! Lets the user choose a Markdown (`.md` / `.txt`) or RTF (`.rtf`) manuscript, choose a CSL
//! citation style, preview matched vs. unmatched citation markers (`[@key]`, `{Author, Year #key}`),
//! and export a formatted copy (`<name> (cited).<ext>`) with bibliography without ever overwriting
//! the source file.

use std::path::PathBuf;

use gpui::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    AnyElement, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::{CiteFolderStatus, DocWatchMode, ToastKind};
use zn_ui_state::{AppState, ScanPreviewResult, default_scanned_output_path};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, icon, with_alpha,
};

use crate::overlays::OverlayHostView;

const SCAN_STYLE_PRESETS: &[(&str, &str)] = &[
    ("apa", "APA 7th"),
    ("vancouver", "Vancouver"),
    ("ieee", "IEEE"),
    ("chicago-author-date", "Chicago (author-date)"),
    ("chicago-note-bibliography", "Chicago (notes)"),
    ("harvard-cite-them-right", "Harvard"),
    ("nature", "Nature"),
    ("mla", "MLA 9th"),
];

pub struct DocumentScannerDialog {
    state: Entity<AppState>,
    path_input: Entity<ZnTextInput>,
    needs_input_focus: bool,
    selected_style: String,
    preview: Option<ScanPreviewResult>,
    preview_error: Option<String>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    scan_generation: u64,
    scanning: bool,
}

impl DocumentScannerDialog {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let initial_style = state.read(cx).cite_style.clone();
        let path_input = cx.new(|cx| {
            ZnTextInput::new("Path to a .docx, .odt, .rtf, or .md manuscript…", cx)
                .with_bordered()
                .with_font_size(12.5)
        });

        cx.subscribe(&path_input, |this, _inp, ev: &TextInputEvent, cx| match ev {
            TextInputEvent::Changed(_) => {
                this.scan_generation = this.scan_generation.wrapping_add(1);
                this.scanning = false;
                this.preview_error = None;
                cx.notify();
            }
            TextInputEvent::Submit(_) => {
                this.refresh_preview(cx);
            }
            TextInputEvent::Cancel => {
                this.close(cx);
            }
        })
        .detach();

        Self {
            state,
            path_input,
            needs_input_focus: true,
            selected_style: if initial_style.trim().is_empty() {
                "apa".to_owned()
            } else {
                initial_style
            },
            preview: None,
            preview_error: None,
            scan_generation: 0,
            scanning: false,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn browse_input_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Word (.docx), LibreOffice (.odt), RTF, or Markdown document to scan".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let path_str = path.to_string_lossy().into_owned();
                let _ = this.update(cx, |dlg, cx| {
                    dlg.path_input
                        .update(cx, |inp, cx| inp.set_text(path_str.clone(), cx));
                    dlg.refresh_preview(cx);
                });
            }
        })
        .detach();
    }

    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let raw_path = self.path_input.read(cx).text().trim().to_owned();
        if raw_path.is_empty() {
            self.scanning = false;
            self.preview = None;
            self.preview_error =
                Some("Choose a .docx, .odt, .rtf, or .md file first.".into());
            cx.notify();
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let generation = self.scan_generation;
            let path = PathBuf::from(&raw_path);
            let bg_path = path.clone();
            self.scanning = true;
            self.preview = None;
            self.preview_error = None;
            cx.notify();

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                // Pre-read file bytes off the UI thread so disk/cloud-drive I/O never stalls painting.
                let read_check = cx
                    .background_executor()
                    .spawn(async move { std::fs::read(&bg_path).map(|_| ()) })
                    .await;
                let _ = this.update(cx, |dlg, cx| {
                    if dlg.scan_generation != generation {
                        return;
                    }
                    dlg.scanning = false;
                    match read_check {
                        Err(err) => {
                            dlg.preview = None;
                            dlg.preview_error = Some(format!("Could not read file: {err}"));
                        }
                        Ok(()) => match dlg.state.read(cx).preview_document_file(&path) {
                            Ok(preview) => {
                                dlg.preview = Some(preview);
                                dlg.preview_error = None;
                            }
                            Err(err) => {
                                dlg.preview = None;
                                dlg.preview_error = Some(format!("Could not read file: {err}"));
                            }
                        },
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.scanning = false;
            self.preview = None;
            self.preview_error = Some(
                "Local file scanning is available in the Zinc desktop app.".to_owned(),
            );
            cx.notify();
        }
    }

    pub fn export_formatted(&mut self, cx: &mut Context<Self>) {
        let raw_path = self.path_input.read(cx).text().trim().to_owned();
        if raw_path.is_empty() {
            self.preview_error =
                Some("Choose a .docx, .odt, .rtf, or .md file first.".into());
            cx.notify();
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let input_path = PathBuf::from(&raw_path);
            let style = self.selected_style.clone();
            let outcome = self
                .state
                .read(cx)
                .scan_document_file_and_export(&input_path, &style);
            match outcome {
                Ok((out_path, res)) => {
                    let summary = format!(
                        "{} of {} citation(s) formatted → {}",
                        res.matched_clusters,
                        res.total_clusters,
                        out_path.display()
                    );
                    self.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.toast(
                            "Document citations formatted",
                            Some(summary),
                            ToastKind::Success,
                            cx,
                        );
                        cx.notify();
                    });
                }
                Err(err) => {
                    self.preview_error = Some(format!("Export failed: {err}"));
                    cx.notify();
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.preview_error = Some(
                "Local file export is available in the Zinc desktop app.".to_owned(),
            );
            cx.notify();
        }
    }
}

/// One watched document or folder: its name, how it is doing, and its buttons.
#[cfg(not(target_arch = "wasm32"))]
fn watch_row(name: String, status: String, buttons: Vec<AnyElement>, theme: &ThemeTokens) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .px(px(6.))
        .py(px(4.))
        .rounded(px(theme.radius_md))
        .bg(theme.muted)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.popover_foreground)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(status)),
                ),
        )
        .child(div().flex().items_center().gap(px(4.)).children(buttons))
}

/// A titled box around the rows of [`watch_row`].
#[cfg(not(target_arch = "wasm32"))]
fn watch_list(
    id: &'static str,
    title: &'static str,
    rows: Vec<gpui::Div>,
    theme: &ThemeTokens,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(title),
        )
        .when(!rows.is_empty(), |d| {
            d.child(
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .max_h(px(150.))
                    .overflow_y_scroll()
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(6.))
                    .children(rows),
            )
        })
}

/// A line that explains a list, and the button that goes with it.
#[cfg(not(target_arch = "wasm32"))]
fn hint_row(hint: &'static str, action: AnyElement, theme: &ThemeTokens) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(hint),
        )
        .child(action)
}

/// How a watched note folder is doing, in one line.
#[cfg(not(target_arch = "wasm32"))]
fn note_folder_status(paused: bool, watching: bool, status: Option<&CiteFolderStatus>) -> String {
    if paused {
        return "Paused".to_owned();
    }
    let Some(status) = status else {
        return "Starting…".to_owned();
    };
    if let Some(error) = &status.error {
        return format!("Not watched: {error}");
    }
    if !watching {
        return "Another Zinc is keeping this folder up to date".to_owned();
    }
    let mut line = format!(
        "{} note(s), {} with Zinc citations",
        status.notes, status.citing
    );
    if status.with_problems > 0 {
        line.push_str(&format!(
            " · {} left as they are: {}",
            status.with_problems,
            status.problems.join("; ")
        ));
    }
    line
}

#[cfg(not(target_arch = "wasm32"))]
impl DocumentScannerDialog {
    fn watched_documents(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let st = self.state.read(cx);
        let documents = st.watched_documents.clone();
        if documents.is_empty() {
            return None;
        }
        let entries = st.cite_watch_status.documents.clone();
        let all_while_closed = documents.iter().all(|doc| doc.while_closed);
        let mut rows = Vec::with_capacity(documents.len());
        for (idx, doc) in documents.into_iter().enumerate() {
            let paused = doc.paused;
            let entry = entries.iter().find(|e| e.source_path == doc.source_path);
            let status = match entry {
                _ if paused => "Paused".to_owned(),
                Some(entry) if entry.last_error.is_some() => {
                    format!("Error: {}", entry.last_error.as_deref().unwrap_or_default())
                }
                Some(entry) if entry.last_scan_ms.is_some() => {
                    format!("{} · {} citation(s) synced", doc.style_id, entry.last_scan_citations)
                }
                _ => format!("{} · watching on save", doc.style_id),
            };
            let while_closed = doc.while_closed;
            let status = if while_closed {
                status
            } else {
                format!("{status} · only while Zinc is open")
            };
            let name = doc
                .source_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document")
                .to_owned();
            let (mode_label, other_mode) = match doc.mode {
                DocWatchMode::LiveCitedCopy => ("Safe Copy", DocWatchMode::InPlaceWhenUnlocked),
                DocWatchMode::InPlaceWhenUnlocked => ("In-Place", DocWatchMode::LiveCitedCopy),
            };
            let (for_mode, for_pause) = (doc.source_path.clone(), doc.source_path.clone());
            let for_closed = doc.source_path.clone();
            let buttons = vec![
                button(("doc-watch-mode", idx), mode_label, None, ButtonVariant::Outline, 22., theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.update_watched_document(&for_mode, |doc| doc.mode = other_mode, cx);
                        });
                    }))
                    .into_any_element(),
                button(
                    ("doc-watch-while-closed", idx),
                    if while_closed { "Only While Open" } else { "Also While Closed" },
                    None,
                    ButtonVariant::Outline,
                    22.,
                    theme,
                )
                .debug_selector(move || format!("doc-watch-while-closed-{idx}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.update_watched_document(
                            &for_closed,
                            |doc| doc.while_closed = !while_closed,
                            cx,
                        );
                    });
                }))
                .into_any_element(),
                button(
                    ("doc-watch-pause", idx),
                    if paused { "Resume" } else { "Pause" },
                    None,
                    ButtonVariant::Outline,
                    22.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.update_watched_document(&for_pause, |doc| doc.paused = !paused, cx);
                    });
                }))
                .into_any_element(),
                button(("doc-watch-remove", idx), "Remove", None, ButtonVariant::Ghost, 22., theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.unwatch_document(&doc.source_path, cx);
                        });
                    }))
                    .into_any_element(),
            ];
            rows.push(watch_row(name, status, buttons, theme));
        }
        let list = watch_list(
            "doc-scan-watched-list",
            "Watched manuscripts (auto-refresh on save)",
            rows,
            theme,
        );
        Some(list.when(!all_while_closed, |list| {
            list.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        "New: Zinc can also refresh a document while its window is closed. Choose \"Also While Closed\" for the ones you want.",
                    ),
            )
        }))
    }

    /// Folders of Markdown notes whose citation links and reference lists are kept current.
    fn note_folders(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> gpui::Div {
        let st = self.state.read(cx);
        let folders = st.watched_note_folders.clone();
        let status = st.cite_watch_status.clone();
        let any = !folders.is_empty();
        let mut rows = Vec::with_capacity(folders.len());
        for (idx, folder) in folders.into_iter().enumerate() {
            let paused = folder.paused;
            let line = note_folder_status(
                paused,
                status.active,
                status.folders.iter().find(|s| s.path == folder.path),
            );
            let name = folder.path.to_string_lossy().into_owned();
            let for_pause = folder.path.clone();
            let buttons = vec![
                button(
                    ("note-folder-pause", idx),
                    if paused { "Resume" } else { "Pause" },
                    None,
                    ButtonVariant::Outline,
                    22.,
                    theme,
                )
                .debug_selector(move || format!("note-folder-pause-{idx}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.set_note_folder_paused(&for_pause, !paused, cx);
                    });
                }))
                .into_any_element(),
                button(("note-folder-remove", idx), "Remove", None, ButtonVariant::Ghost, 22., theme)
                    .debug_selector(move || format!("note-folder-remove-{idx}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.unwatch_note_folder(&folder.path, cx);
                        });
                    }))
                    .into_any_element(),
            ];
            rows.push(watch_row(name, line, buttons, theme));
        }
        let hint = if any {
            "Goes on after you close the Zinc window, but not after Quit. After a restart of the computer, open Zinc once, or turn on \"Start background service at login\" in Settings."
        } else {
            "Zinc keeps citations and {{BIBLIOGRAPHY}} lists in your Obsidian or other Markdown notes up to date, in the notes themselves. Notes without them are never changed."
        };
        let add = button(
            "note-folder-add",
            "Add Folder…",
            Some("folder-open"),
            ButtonVariant::Outline,
            26.,
            theme,
        )
        .debug_selector(|| "note-folder-add".into())
        .on_click(cx.listener(|this, _, _, cx| {
            let style = this.selected_style.clone();
            this.state
                .update(cx, |st, cx| st.choose_note_folder_to_watch(style, cx));
        }));
        // Text of the user's that Zinc could not put back into its note comes first.
        let notices = status.stopped.into_iter().chain(status.notices).map(|notice| {
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.destructive)
                .child(SharedString::from(notice))
        });
        watch_list("doc-scan-note-folders", "Note folders", rows, theme)
            .children(notices)
            .child(hint_row(hint, add.into_any_element(), theme))
    }
}

impl Render for DocumentScannerDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_input_focus {
            self.needs_input_focus = false;
            let fh = self.path_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }
        let theme = cx.global::<ThemeTokens>().clone();
        let raw_path = self.path_input.read(cx).text().trim().to_owned();
        let out_preview = if raw_path.is_empty() {
            None
        } else {
            Some(
                default_scanned_output_path(&PathBuf::from(&raw_path))
                    .to_string_lossy()
                    .into_owned(),
            )
        };

        let mut styles: Vec<(String, String)> = SCAN_STYLE_PRESETS
            .iter()
            .map(|(id, name)| ((*id).to_owned(), (*name).to_owned()))
            .collect();
        if !styles
            .iter()
            .any(|(id, _)| id.eq_ignore_ascii_case(&self.selected_style))
        {
            styles.insert(0, (self.selected_style.clone(), self.selected_style.clone()));
        }

        let hover_bg = with_alpha(theme.primary, 0.08);
        let mut style_pills = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (idx, (id, label)) in styles.into_iter().enumerate() {
            let active = id.eq_ignore_ascii_case(&self.selected_style);
            let id_click = id.clone();
            style_pills = style_pills.child(
                div()
                    .id(("doc-scan-style", idx))
                    .debug_selector(move || format!("doc-scan-style-{idx}"))
                    .flex()
                    .h(px(crate::grow(theme.scale, 25.)))
                    .items_center()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .px(px(8.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_style = id_click.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .whitespace_nowrap()
                            .child(SharedString::from(label)),
                    ),
            );
        }

        let mut col = div()
            .debug_selector(|| "doc-scanner-dialog".into())
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .child(
                div()
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.popover_foreground)
                    .child("Scan Document Citations (.docx / .odt / .rtf / .md)"),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Resolves [@citekey], {Author, Year #key}, and existing Zinc citations with citeproc-rs while preserving Word/LibreOffice Track Changes, tables, and figures."),
            );

        // Input file picker row
        let mut file_row = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .child(
                div()
                    .debug_selector(|| "doc-scan-path-input".into())
                    .flex_1()
                    .child(self.path_input.clone()),
            );

        #[cfg(not(target_arch = "wasm32"))]
        {
            file_row = file_row.child(
                button(
                    "doc-scan-browse",
                    "Browse…",
                    Some("folder-open"),
                    ButtonVariant::Outline,
                    30.,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.browse_input_file(cx))),
            );
        }
        file_row = file_row.child(
            button(
                "doc-scan-preview",
                if self.scanning { "Scanning…" } else { "Scan" },
                Some("search"),
                ButtonVariant::Outline,
                30.,
                &theme,
            )
            .debug_selector(|| "doc-scan-preview".into())
            .on_click(cx.listener(|this, _, _, cx| this.refresh_preview(cx))),
        );
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child("Source manuscript (.docx, .odt, .rtf, .md, .txt)"),
                )
                .child(file_row),
        );

        // Style selector
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child("Citation style"),
                )
                .child(style_pills),
        );

        // Error banner if any
        if let Some(ref err) = self.preview_error {
            col = col.child(
                div()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.destructive)
                    .bg(with_alpha(theme.destructive, 0.08))
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.destructive)
                    .child(SharedString::from(err.clone())),
            );
        }

        // Scan preview panel
        if self.scanning {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Scanning document citations…"),
                    )
                    .child(
                        div()
                            .rounded(px(theme.radius_lg))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.background)
                            .p(px(6.))
                            .child(zn_ui_theme::skeleton::list_rows(4, true, &theme)),
                    ),
            );
        } else if let Some(ref preview) = self.preview {
            let unmatched_count = preview.unmatched_markers.len();
            let summary_line = format!(
                "{} · {} cluster(s) found · {} matched · {} unmatched",
                preview.kind.label(),
                preview.total_clusters,
                preview.matched_clusters,
                unmatched_count,
            );
            let mut rows = div()
                .id("doc-scan-preview-list")
                .occlude()
                .flex()
                .flex_col()
                .gap(px(4.))
                .max_h(px(170.))
                .overflow_y_scroll()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .p(px(6.));

            if preview.preview.is_empty() {
                rows = rows.child(
                    div()
                        .px(px(8.))
                        .py(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("No [@citekey] or {Author, Year #key} markers detected in this file."),
                );
            } else {
                for (idx, row) in preview.preview.iter().enumerate() {
                    let all_matched = row.unmatched_queries.is_empty() && !row.matched_keys.is_empty();
                    let detail = if all_matched {
                        row.matched_titles.join("; ")
                    } else if !row.matched_titles.is_empty() {
                        format!(
                            "{} (unmatched: {})",
                            row.matched_titles.join("; "),
                            row.unmatched_queries.join(", ")
                        )
                    } else {
                        format!("Unmatched: {}", row.unmatched_queries.join(", "))
                    };
                    rows = rows.child(
                        div()
                            .id(("doc-scan-row", idx))
                            .debug_selector(move || format!("doc-scan-row-{idx}"))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(6.))
                            .py(px(4.))
                            .rounded(px(theme.radius_sm))
                            .bg(if all_matched {
                                theme.muted
                            } else {
                                with_alpha(theme.destructive, 0.08)
                            })
                            .child(icon(
                                if all_matched { "check" } else { "alert-triangle" },
                                13.,
                                if all_matched {
                                    theme.primary_deep
                                } else {
                                    theme.destructive
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.popover_foreground)
                                            .child(SharedString::from(format!(
                                                "Line {} · {}",
                                                row.line, row.raw_marker
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(SharedString::from(detail)),
                                    ),
                            ),
                    );
                }
            }

            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .debug_selector(|| "doc-scan-summary".into())
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.secondary_foreground)
                            .child(SharedString::from(summary_line)),
                    )
                    .child(rows),
            );
        }

        // Output destination preview (never overwrites source)
        if let Some(dest) = out_preview {
            col = col.child(
                div()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(format!(
                        "Will save formatted copy to: {dest} (original file is untouched)"
                    ))),
            );
        }

        // Documents and note folders kept current in the background
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(documents) = self.watched_documents(&theme, cx) {
                col = col.child(documents);
            }
            col = col.child(self.note_folders(&theme, cx));
        }

        let can_export = !raw_path.is_empty();
        #[cfg(not(target_arch = "wasm32"))]
        let watch_path_str = raw_path.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let watch_style = self.selected_style.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let already_watched = !watch_path_str.is_empty()
            && self
                .state
                .read(cx)
                .watched_documents
                .iter()
                .any(|doc| doc.source_path == PathBuf::from(&watch_path_str));
        #[cfg_attr(
            target_arch = "wasm32",
            expect(unused_mut, reason = "watch-on-save button is native-only")
        )]
        let mut actions = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .pt(px(4.))
            .child(
                button(
                    "doc-scan-cancel",
                    "Cancel",
                    None,
                    ButtonVariant::Outline,
                    30.,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            );
        #[cfg(not(target_arch = "wasm32"))]
        {
            let watch_label = if already_watched {
                "Stop Watching"
            } else {
                "Watch on Save"
            };
            actions = actions.child(
                button(
                    "doc-scan-watch-btn",
                    watch_label,
                    Some("eye"),
                    ButtonVariant::Outline,
                    30.,
                    &theme,
                )
                .debug_selector(|| "doc-scan-watch-btn".into())
                .when(!can_export, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if watch_path_str.is_empty() {
                        return;
                    }
                    let path = PathBuf::from(&watch_path_str);
                    if already_watched {
                        this.state.update(cx, |st, cx| {
                            st.unwatch_document(&path, cx);
                        });
                    } else {
                        this.state.update(cx, |st, cx| {
                            st.watch_document_on_save(
                                path.clone(),
                                watch_style.clone(),
                                DocWatchMode::LiveCitedCopy,
                                true,
                                cx,
                            );
                        });
                    }
                })),
            );
        }
        col.child(
            actions.child(
                button(
                    "doc-scan-export",
                    "Export Formatted Document",
                    Some("file-check"),
                    if can_export {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Outline
                    },
                    30.,
                    &theme,
                )
                .debug_selector(|| "doc-scan-export".into())
                .when(!can_export, |d| d.opacity(0.55))
                .on_click(cx.listener(|this, _, _, cx| this.export_formatted(cx))),
            ),
        )
    }
}

pub fn show(
    slot: &mut Option<Entity<DocumentScannerDialog>>,
    state: &Entity<AppState>,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let entity = slot
        .get_or_insert_with(|| cx.new(|cx| DocumentScannerDialog::new(state.clone(), cx)))
        .clone();
    entity.into_any_element()
}

pub fn submit(slot: &Option<Entity<DocumentScannerDialog>>, cx: &mut Context<OverlayHostView>) {
    if let Some(entity) = slot {
        entity.update(cx, |dlg, cx| dlg.export_formatted(cx));
    }
}
