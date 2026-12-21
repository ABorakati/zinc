//! Built-in rich note editor wiring (the default note editor).
//!
//! When the setting is on and a note is opened for editing, `ItemPaneView` shows a
//! `RichTextEditor` plus the formatting toolbar instead of the Markdown source input. The note's
//! Zotero HTML is parsed on open and written back with `serialize_note` using the note's own
//! metadata, so what Zotero stores around the body round-trips unchanged.
//!
//! Saving goes through `AppState::save_note_html`, which reports whether the note was written: a
//! refused or failed save keeps the edit in the editor (still unsaved) and says so. Changes are
//! saved ~800 ms after the last edit and always saved when the note is closed, switched to View,
//! another item is selected, the window is closed, or Zinc quits.
//!
//! Two cases are never written over:
//! - a note saved by a newer Zotero (`data-schema-version` above the editor's own) opens read-only,
//!   since saving it here could drop parts this editor does not know;
//! - a note that changed elsewhere (sync, a plugin) since it was opened: the edits are saved as a
//!   separate note next to it, so both versions are kept.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
use std::time::Duration;

use gpui::{AppContext, AsyncApp, Context, Entity, Focusable, Subscription, WeakEntity, Window};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

use zn_richtext::html::{NoteMeta, citation_label, parse_note, serialize_note};
use zn_richtext::model::{Block, BlockKind, Document, InlineKind};
use zn_ui_richtext::{ImageResolver, RichTextEditor, RichTextEvent};
use zn_ui_state::{AppState, ToastKind};
use zn_ui_theme::TextInputEvent;

use crate::ItemPaneView;
#[cfg(not(target_arch = "wasm32"))]
use crate::sections::resolve_attachment_path_and_url;
use crate::note_toolbar::{NotePanel, cited_item_key, normalize_link_target};
use crate::util::open_external_url_in_app;

/// How long after the last edit the note is saved.
pub(crate) const NATIVE_SAVE_DEBOUNCE: Duration = Duration::from_millis(800);

/// What happened when the editor's pending edits were written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteSaveOutcome {
    /// No unsaved edits, or they serialise to what is already stored.
    Nothing,
    Saved,
    /// The note changed elsewhere since it was opened; the edits were saved as a separate note.
    SavedAsCopy,
    /// The edits could not be written and are still in the editor, unsaved.
    Failed,
}

/// The result of [`write_note`].
pub(crate) enum NoteWrite {
    /// Nothing to write; this is what the library holds.
    Unchanged(String),
    /// Written; this is what the library holds now.
    Saved(String),
    /// The note changed elsewhere, so `html` was saved as the separate note `key`.
    Copied { key: String, html: String },
    /// The note was deleted or moved to the Trash.
    Gone,
    /// Not written; the reason has been shown to the user.
    Failed(String),
}

pub(crate) fn is_detail_deleted(data: &Map<String, Value>) -> bool {
    match data.get("deleted") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        _ => false,
    }
}

/// The stored HTML of note `key`, or `None` when it was deleted or moved to the Trash.
pub(crate) fn stored_note_html(state: &AppState, key: &str) -> Option<String> {
    let detail = zn_db::db::items::get_item_detail(state.db(), key)
        .ok()
        .flatten()?;
    (!is_detail_deleted(&detail.data)).then(|| {
        detail
            .data
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    })
}

/// Write `html` to note `key`, which held `loaded_html` when the edit began. A note changed
/// elsewhere since is not written over: the edit is saved as a separate note next to it. Tells the
/// user about that and about a failure; `closing` says the editor is about to go away.
pub(crate) fn write_note<T: 'static>(
    state: &Entity<AppState>,
    key: &str,
    loaded_html: &str,
    html: String,
    closing: bool,
    cx: &mut Context<T>,
) -> NoteWrite {
    // A note just trashed or deleted (e.g. the trash button before the autosave fires) is left
    // alone.
    let Some(stored) = stored_note_html(state.read(cx), key) else {
        return NoteWrite::Gone;
    };
    if html == stored {
        return NoteWrite::Unchanged(stored);
    }
    if stored != loaded_html {
        return match state.update(cx, |s, cx| s.save_note_copy(key, html.clone(), cx)) {
            Ok(copy) => {
                state.update(cx, |s, cx| {
                    s.toast(
                        "This note was changed somewhere else",
                        Some(
                            "Your edits were saved as a separate note next to it, so both \
                             versions are kept."
                                .to_owned(),
                        ),
                        ToastKind::Info,
                        cx,
                    );
                });
                NoteWrite::Copied { key: copy, html }
            }
            Err(reason) => {
                report_unsaved(state, &reason, closing, cx);
                NoteWrite::Failed(reason)
            }
        };
    }
    match state.update(cx, |s, cx| s.save_note_html(key, html.clone(), cx)) {
        // Read back, so the next "changed elsewhere" check compares like with like.
        Ok(()) => NoteWrite::Saved(stored_note_html(state.read(cx), key).unwrap_or(html)),
        Err(reason) => {
            report_unsaved(state, &reason, closing, cx);
            NoteWrite::Failed(reason)
        }
    }
}

pub(crate) fn report_unsaved<T: 'static>(
    state: &Entity<AppState>,
    reason: &str,
    closing: bool,
    cx: &mut Context<T>,
) {
    let detail = if closing {
        format!("{reason} Your latest changes to this note were not kept.")
    } else {
        format!("{reason} Your changes are still in the editor.")
    };
    state.update(cx, |s, cx| {
        s.toast("Your note could not be saved", Some(detail), ToastKind::Error, cx);
    });
}

#[derive(Default)]
pub(crate) struct NativeNote {
    pub editor: Option<Entity<RichTextEditor>>,
    /// The note the editor currently holds.
    pub note_key: Option<String>,
    /// Zotero's wrapper details for that note, kept so saving writes them back unchanged.
    pub meta: Option<NoteMeta>,
    /// The stored note HTML the editor's content came from (or was last saved as). While the note
    /// is only being viewed, a different stored value means it changed elsewhere and is reloaded.
    pub loaded_html: String,
    /// Last selection state reported by the editor (drives the toolbar's pressed buttons).
    pub sel: Value,
    pub dirty: bool,
    /// Bumped on every edit; a pending timer only saves if no newer edit arrived.
    pub save_gen: u64,
    /// A note that could not be read by the rich editor (it falls back to Markdown source).
    pub failed: Option<String>,
    /// The failure was met in View, so the "Opened as text" notice is still owed when Edit starts.
    pub failed_notice_due: bool,
    pub subs: Vec<Subscription>,
    /// Link field finished while no window was at hand: `Some(true)` apply, `Some(false)` cancel.
    pub pending_link: Option<bool>,
    /// The editor asked for the link field (Ctrl/Cmd+K); opened on the next render, which has a window.
    pub pending_link_open: bool,
    /// The note was saved by a newer note editor, so it is shown read-only even in Edit.
    pub newer_schema: bool,
    /// The "read-only" notice for such a note is still owed when Edit starts.
    pub newer_notice_due: bool,
    /// Tests only: treat the next note as unreadable (`parse_note` accepts every input we know of).
    #[cfg(any(test, feature = "test-support"))]
    pub force_parse_error: bool,
}

impl ItemPaneView {
    pub(crate) fn native_setting_on(&self, cx: &Context<Self>) -> bool {
        self.state.read(cx).native_note_editor
    }

    /// True when the open note is being edited with the rich editor (so the toolbar and editor show).
    pub(crate) fn native_editing(&self, note_key: &str) -> bool {
        self.native.editor.is_some() && self.native.note_key.as_deref() == Some(note_key)
    }

    /// The note shown in the pane: the one opened in the Notes section, or the selected note itself.
    fn native_target_key(&self, cx: &Context<Self>) -> Option<String> {
        self.open_note_key.clone().or_else(|| {
            let s = self.state.read(cx);
            s.selected_detail.as_ref().and_then(|d| {
                (d.data.get("itemType").and_then(Value::as_str) == Some("note"))
                    .then(|| d.data.get("key").and_then(Value::as_str).map(str::to_owned))
                    .flatten()
            })
        })
    }

    /// The note that should be shown with the rich editor (read-only in View, editable in Edit),
    /// even before the editor has been built.
    pub(crate) fn native_wanted_key(&self, cx: &Context<Self>) -> Option<String> {
        if !self.native_setting_on(cx) {
            return None;
        }
        self.native_target_key(cx)
            .filter(|k| self.native.failed.as_deref() != Some(k.as_str()))
    }

    /// Create or drop the rich editor so it matches the open note. Runs at the top of every render.
    pub(crate) fn ensure_native_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.native.pending_link_open)
            && self.native.editor.is_some()
            && self.native_panel != NotePanel::Link
        {
            self.toggle_native_panel(NotePanel::Link, window, cx);
        }
        if let Some(apply) = self.native.pending_link.take() {
            if apply {
                self.apply_native_link(window, cx);
            } else {
                self.native_panel = NotePanel::None;
                if let Some(ed) = self.native.editor.clone() {
                    let fh = ed.focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
        }
        let want = self.native_wanted_key(cx);
        let editing = self.is_note_editing();
        if editing && self.native.newer_notice_due && self.native.newer_schema && want == self.native.note_key {
            self.native.newer_notice_due = false;
            self.state.update(cx, |s, cx| {
                s.toast(
                    "This note can only be viewed",
                    Some(
                        "It was saved by a newer version of Zotero. To keep everything in it safe, \
                         it can't be edited here yet."
                            .to_owned(),
                    ),
                    ToastKind::Info,
                    cx,
                );
            });
        }
        if editing && self.native.failed_notice_due && self.native.failed.is_some() {
            self.native.failed_notice_due = false;
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Opened as text",
                    Some("This note has content the rich editor cannot show yet.".to_owned()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
        if want == self.native.note_key && (want.is_none() || self.native.editor.is_some()) {
            // Same note: View and Edit share one editor, so only the read-only switch changes.
            if let (Some(key), Some(ed)) = (want.as_deref(), self.native.editor.clone()) {
                let read_only = !editing || self.native.newer_schema;
                let date_modified = self.note_date_modified_for(key, cx);
                if read_only
                    && !self.native.dirty
                    && self.load_note_html_cached(key, &date_modified, cx) != self.native.loaded_html
                {
                    // Changed elsewhere (sync, plugin) while only being viewed: show the new text.
                } else {
                    if ed.read(cx).read_only != read_only {
                        let placeholder = if read_only { "This note is empty." } else { "Start writing…" };
                        ed.update(cx, |ed, cx| {
                            ed.set_read_only(read_only, cx);
                            ed.set_placeholder(placeholder, cx);
                        });
                        if !read_only {
                            let fh = ed.focus_handle(cx);
                            window.focus(&fh, cx);
                        } else {
                            self.native_panel = NotePanel::None;
                        }
                        cx.notify();
                    }
                    return;
                }
            } else {
                return;
            }
        }
        self.drop_native_editor(cx);
        let Some(key) = want else {
            return;
        };

        let date_modified = self.note_date_modified_for(&key, cx);
        let html = self.load_note_html_cached(&key, &date_modified, cx);
        let parsed = parse_note(&html);
        #[cfg(any(test, feature = "test-support"))]
        let parsed = if self.native.force_parse_error {
            Err(zn_richtext::pm::Error("forced for tests".to_owned()))
        } else {
            parsed
        };
        match parsed {
            Ok((doc, meta)) => {
                let labels = citation_labels(&doc, &meta);
                let image_resolver = self.attachment_image_resolver(&doc, cx);
                let newer = meta.is_newer_than_editor();
                let read_only = !editing || newer;
                let editor = cx.new(|cx| {
                    let mut ed = RichTextEditor::new(doc, window, cx);
                    ed.set_placeholder(if read_only { "This note is empty." } else { "Start writing…" }, cx);
                    ed.set_citation_labels(labels, cx);
                    ed.set_image_resolver(image_resolver, cx);
                    ed.set_read_only(read_only, cx);
                    ed
                });
                let sub = cx.subscribe_in(&editor, window, |this, editor, event: &RichTextEvent, window, cx| {
                    zn_ui_theme::hot_call(|| this.on_native_event(editor, event, window, cx))
                });
                self.native.sel = editor.read(cx).selection_state();
                self.native.subs.push(sub);
                self.native.meta = Some(meta);
                self.native.note_key = Some(key);
                self.native.loaded_html = html;
                self.native.dirty = false;
                self.native.newer_schema = newer;
                self.native.newer_notice_due = newer;
                let fh = editor.focus_handle(cx);
                self.native.editor = Some(editor);
                if !read_only {
                    window.focus(&fh, cx);
                }
                if newer && editing {
                    // Edit was asked for: say why the note stays read-only (on the next render, as for
                    // a note reached in View).
                    cx.notify();
                }
            }
            Err(_) => {
                // Keep today's Markdown editor for notes the rich editor cannot read.
                self.native.failed = Some(key.clone());
                // In View the old read-only renderer shows the note; the text editor is for Edit.
                if editing {
                    self.fill_note_input(&key, &html, cx);
                    self.state.update(cx, |s, cx| {
                        s.toast(
                            "Opened as text",
                            Some("This note has content the rich editor cannot show yet.".to_owned()),
                            ToastKind::Info,
                            cx,
                        );
                    });
                } else {
                    self.native.failed_notice_due = true;
                }
            }
        }
    }

    /// Supplies the files of the attachment-backed images in `doc`. Only the attachment keys the
    /// note names are looked up. The files are read when an image is first painted.
    #[cfg(not(target_arch = "wasm32"))]
    fn attachment_image_resolver(&self, doc: &Document, cx: &Context<Self>) -> Option<ImageResolver> {
        let files: HashMap<String, PathBuf> = image_attachment_keys(doc)
            .into_iter()
            .filter_map(|key| {
                let (path, _url) = resolve_attachment_path_and_url(self, &key, cx);
                path.filter(|p| !p.is_empty()).map(|p| (key, PathBuf::from(p)))
            })
            .collect();
        (!files.is_empty()).then(|| files_resolver(files, MAX_NOTE_IMAGE_BYTES))
    }

    /// The browser has no local files, so attachment-backed images stay unresolved.
    #[cfg(target_arch = "wasm32")]
    fn attachment_image_resolver(&self, _doc: &Document, _cx: &Context<Self>) -> Option<ImageResolver> {
        None
    }

    /// Save pending edits, then release the editor.
    pub(crate) fn drop_native_editor(&mut self, cx: &mut Context<Self>) {
        self.flush_native_note_closing(cx, true);
        self.native.editor = None;
        self.native.note_key = None;
        self.native.meta = None;
        self.native.loaded_html.clear();
        self.native.sel = Value::Null;
        self.native.dirty = false;
        self.native.newer_schema = false;
        self.native.newer_notice_due = false;
        self.native.subs.clear();
        self.native_panel = NotePanel::None;
    }

    fn on_native_event(
        &mut self,
        _editor: &Entity<RichTextEditor>,
        event: &RichTextEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RichTextEvent::Changed => {
                self.native.dirty = true;
                self.native.save_gen = self.native.save_gen.wrapping_add(1);
                self.schedule_native_save(cx);
                cx.notify();
            }
            RichTextEvent::SelectionChanged(v) => {
                self.native.sel = v.clone();
                cx.notify();
            }
            RichTextEvent::LinkRequested => {
                // Ctrl/Cmd+K inside the editor: show the link field.
                self.native.pending_link_open = true;
                cx.notify();
            }
            RichTextEvent::LinkClicked(url) => self.open_note_link(url, cx),
            RichTextEvent::CitationClicked(attrs) => self.open_cited_item(attrs, cx),
        }
    }

    fn schedule_native_save(&mut self, cx: &mut Context<Self>) {
        let generation = self.native.save_gen;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(NATIVE_SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| {
                if view.native.save_gen == generation {
                    view.flush_native_note(cx);
                }
            });
        })
        .detach();
    }

    /// Write the rich editor's content to the library if it has unsaved edits.
    pub(crate) fn flush_native_note(&mut self, cx: &mut Context<Self>) -> NoteSaveOutcome {
        self.flush_native_note_closing(cx, false)
    }

    /// [`Self::flush_native_note`]; `closing` says the editor is about to go away (item switch,
    /// window close, quit), which only changes what the user is told when the save fails.
    pub(crate) fn flush_native_note_closing(&mut self, cx: &mut Context<Self>, closing: bool) -> NoteSaveOutcome {
        if !self.native.dirty || self.native.newer_schema {
            return NoteSaveOutcome::Nothing;
        }
        let (Some(editor), Some(key), Some(meta)) = (
            self.native.editor.clone(),
            self.native.note_key.clone(),
            self.native.meta.as_ref(),
        ) else {
            return NoteSaveOutcome::Nothing;
        };
        let html = serialize_note(editor.read(cx).document(), meta);
        match write_note(&self.state, &key, &self.native.loaded_html, html, closing, cx) {
            NoteWrite::Unchanged(stored) => {
                self.native.dirty = false;
                self.native.loaded_html = stored;
                NoteSaveOutcome::Nothing
            }
            NoteWrite::Saved(stored) => {
                self.invalidate_note_cache(&key);
                self.native.loaded_html = stored;
                self.native.dirty = false;
                NoteSaveOutcome::Saved
            }
            NoteWrite::Copied { key: copy_key, html } => {
                // The editor now holds the copy; the next render reopens the original as stored.
                self.invalidate_note_cache(&key);
                self.invalidate_note_cache(&copy_key);
                self.native.note_key = Some(copy_key);
                self.native.loaded_html = html;
                self.native.dirty = false;
                cx.notify();
                NoteSaveOutcome::SavedAsCopy
            }
            NoteWrite::Gone => {
                self.native.dirty = false;
                NoteSaveOutcome::Nothing
            }
            NoteWrite::Failed(_) => NoteSaveOutcome::Failed,
        }
    }

    /// Save pending edits when `window` is about to close. This sets the window's one
    /// "should close" handler, so call it once, where the window is opened.
    pub fn save_note_edits_before_window_closes(pane: WeakEntity<Self>, window: &Window, cx: &gpui::App) {
        Self::save_note_edits_before_window_closes_then(pane, window, cx, |_, _| {});
    }

    /// Like `save_note_edits_before_window_closes`, and then runs `then`, for other work the
    /// window's single "should close" handler has to do (saving the window's position).
    pub fn save_note_edits_before_window_closes_then(
        pane: WeakEntity<Self>,
        window: &Window,
        cx: &gpui::App,
        then: impl Fn(&mut Window, &mut gpui::App) + 'static,
    ) {
        window.on_window_should_close(cx, move |window, cx| {
            zn_ui_theme::hot_call(|| {
                let _ = pane.update(cx, |pane, cx| pane.flush_pending_edits(cx));
                then(window, cx);
                true
            })
        });
    }

    /// Run an editor command from the toolbar, then hand focus back to the editor.
    pub(crate) fn native_command(
        &mut self,
        name: &str,
        args: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.native.editor.clone() else {
            return;
        };
        editor.update(cx, |ed, cx| {
            ed.run_command(name, &args, window, cx);
        });
        self.native.sel = editor.read(cx).selection_state();
        let fh = editor.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn toggle_native_panel(
        &mut self,
        panel: NotePanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.native_panel == panel {
            self.native_panel = NotePanel::None;
            if let Some(ed) = self.native.editor.clone() {
                let fh = ed.focus_handle(cx);
                window.focus(&fh, cx);
            }
        } else {
            self.native_panel = panel;
            if panel == NotePanel::Link {
                let current = self.native.sel["marks"]["link"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                self.link_input.update(cx, |inp, cx| inp.set_text(current, cx));
                let fh = self.link_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_native_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.link_input.read(cx).text().to_owned();
        self.native_panel = NotePanel::None;
        if let Some(href) = normalize_link_target(&raw) {
            self.native_command("setLink", json!({ "href": href }), window, cx);
        } else if let Some(ed) = self.native.editor.clone() {
            let fh = ed.focus_handle(cx);
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    pub(crate) fn on_link_input_event(
        &mut self,
        _input: Entity<zn_ui_theme::ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        // The window is needed to move focus, so the next render picks this up.
        match event {
            TextInputEvent::Submit(_) => self.native.pending_link = Some(true),
            TextInputEvent::Cancel => self.native.pending_link = Some(false),
            TextInputEvent::Changed(_) => return,
        }
        cx.notify();
    }

    fn open_note_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match open_external_url_in_app(url, cx) {
            Ok(()) => self.state.update(cx, |s, cx| {
                s.toast("Opened link", Some(url.to_owned()), ToastKind::Info, cx);
            }),
            Err(err) => self.state.update(cx, |s, cx| {
                s.toast("Could not open link", Some(err), ToastKind::Error, cx);
            }),
        }
    }

    /// A click on a citation selects the cited item in the library.
    fn open_cited_item(&mut self, attrs: &Value, cx: &mut Context<Self>) {
        let Some(key) = cited_item_key(attrs) else {
            self.state.update(cx, |s, cx| {
                s.toast("This citation has no linked item", None, ToastKind::Info, cx);
            });
            return;
        };
        self.state.update(cx, |s, cx| {
            let exists = zn_db::db::items::get_item_detail(s.db(), &key)
                .ok()
                .flatten()
                .is_some();
            if !exists {
                s.toast(
                    "Cited item not found in this library",
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            }
            let index = s.items.iter().position(|i| i.key == key).unwrap_or(0);
            s.select_item(key, index, false, false, cx);
        });
    }
}

/// Chip text for every citation in the note, keyed by the citation's `nodeID`.
pub(crate) fn citation_labels(doc: &Document, meta: &NoteMeta) -> HashMap<String, String> {
    fn walk(blocks: &[Block], meta: &NoteMeta, out: &mut HashMap<String, String>) {
        for b in blocks {
            for (_, marks) in b.text.spans() {
                if let Some(InlineKind::Citation(attrs)) = &marks.inline {
                    if let Some(id) = attrs["nodeID"].as_str() {
                        out.insert(id.to_owned(), citation_label(attrs, meta));
                    }
                }
            }
            if let BlockKind::Table(t) = &b.kind {
                for cell in t.rows.iter().flatten() {
                    walk(&cell.blocks, meta, out);
                }
            }
            walk(&b.children, meta, out);
        }
    }
    let mut out = HashMap::new();
    walk(&doc.blocks, meta, &mut out);
    out
}

/// Largest attachment file the editor loads as a note image.
#[cfg(not(target_arch = "wasm32"))]
const MAX_NOTE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Attachment keys of the images that need a file: those with an `attachmentKey` and no `data:`
/// source (a `data:` source is shown as is). Table cells included, each key once.
#[cfg(not(target_arch = "wasm32"))]
fn image_attachment_keys(doc: &Document) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    doc.for_each_block(|b| {
        for (_, marks) in b.text.spans() {
            let Some(InlineKind::Image(attrs)) = &marks.inline else {
                continue;
            };
            if attrs.get("src").and_then(Value::as_str).is_some_and(|s| s.starts_with("data:")) {
                continue;
            }
            if let Some(key) = attrs.get("attachmentKey").and_then(Value::as_str).filter(|k| !k.is_empty()) {
                if seen.insert(key.to_owned()) {
                    keys.push(key.to_owned());
                }
            }
        }
    });
    keys
}

/// An image resolver over known attachment files: a key without a file, an unreadable file and
/// one larger than `cap` bytes all resolve to nothing.
#[cfg(not(target_arch = "wasm32"))]
fn files_resolver(files: HashMap<String, PathBuf>, cap: u64) -> ImageResolver {
    Rc::new(move |key| read_capped(files.get(key)?, cap))
}

/// The whole file, or `None` when it is not a regular file, cannot be read or exceeds `cap` bytes.
#[cfg(not(target_arch = "wasm32"))]
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > cap {
        return None;
    }
    let mut bytes = Vec::new();
    // One byte past the cap catches a file that grew after the size check.
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_round_trips_and_labels_citations() {
        let html = "<div data-schema-version=\"10\"><p>Hello <strong>world</strong></p></div>";
        let (doc, meta) = parse_note(html).expect("parse");
        let out = serialize_note(&doc, &meta);
        assert!(out.contains("<strong>world</strong>"), "{out}");
        assert!(out.contains("data-schema-version"), "{out}");
        assert!(citation_labels(&doc, &meta).is_empty());
    }

    #[test]
    fn empty_note_parses() {
        let (doc, meta) = parse_note("").expect("parse empty");
        assert_eq!(serialize_note(&doc, &meta), "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn image_keys_skip_data_sources_and_repeats() {
        let html = "<div data-schema-version=\"10\">\
            <p><img data-attachment-key=\"AAAA1111\" alt=\"a\"> \
            <img data-attachment-key=\"AAAA1111\" alt=\"again\"></p>\
            <p><img data-attachment-key=\"BBBB2222\" src=\"data:image/png;base64,iVBORwEC\"></p>\
            <p><img alt=\"no key\" src=\"https://example.org/x.png\"></p>\
            <p><img data-attachment-key=\"CCCC3333\" alt=\"c\"></p></div>";
        let (doc, _) = parse_note(html).expect("parse");
        assert_eq!(image_attachment_keys(&doc), ["AAAA1111", "CCCC3333"]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn resolver_reads_only_known_bounded_files() {
        let dir = std::env::temp_dir().join(format!("zn-note-image-resolver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let small = dir.join("small.bin");
        let big = dir.join("big.bin");
        std::fs::write(&small, [1u8, 2, 3, 4]).expect("write small");
        std::fs::write(&big, [0u8; 9]).expect("write big");

        let files = HashMap::from([
            ("SMALL".to_owned(), small),
            ("BIG".to_owned(), big),
            ("GONE".to_owned(), dir.join("missing.bin")),
            ("DIR".to_owned(), dir.clone()),
        ]);
        let resolve = files_resolver(files, 8);
        assert_eq!(resolve("SMALL"), Some(vec![1, 2, 3, 4]));
        assert_eq!(resolve("BIG"), None);
        assert_eq!(resolve("GONE"), None);
        assert_eq!(resolve("DIR"), None);
        assert_eq!(resolve("UNKNOWN"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
