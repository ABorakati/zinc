//! Full-screen distraction-free Note Editor & Reader tab view for `ActiveTab::Note(note_key)`.
//!
//! Supports three modes switched from the top header bar:
//! - **Edit** (default): built-in WYSIWYG [`RichTextEditor`] with a clean formatting toolbar and
//!   full Zotero HTML metadata round-tripping via `zn_richtext::html::{parse_note, serialize_note}`.
//! - **Read**: distraction-free editorial reader in a centered `760px` column with comfortable
//!   typography, clickable citations, links, and PDF annotation back-links.
//! - **Source**: the note's text in a multiline [`ZnTextInput`], as Markdown when that can hold
//!   everything in it, else as its HTML ([`note_editable_source`]).
//!
//! If a note cannot be parsed by the rich editor, the tab opens cleanly in **Source** mode.
//! Notes saved by a newer Zotero schema (`data-schema-version` above the editor's own) open
//! read-only so unknown content is never overwritten.
//!
//! Persistence goes through [`write_note`]: `AppState::save_note_html`, or
//! `AppState::save_note_copy` if the note changed elsewhere since it was opened, after which the
//! tab moves to that copy. A tab without unsaved edits reloads a note changed elsewhere.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
use std::ops::Range;
use std::time::Duration;

use gpui::{
    AnyElement, AsyncApp, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, FontStyle,
    FontWeight, HighlightStyle, Hsla, ObjectFit, Render, ScrollHandle, SharedString, Stateful,
    StrikethroughStyle, StyledText, Subscription, UnderlineStyle, WeakEntity, Window, div, img,
    prelude::*, px,
};
use serde_json::{Value, json};
use zn_richtext::html::{NoteMeta, parse_note, serialize_note};
#[cfg(not(target_arch = "wasm32"))]
use zn_richtext::model::InlineKind;
use zn_richtext::model::Document;
use zn_ui_richtext::{ImageResolver, RichTextEditor, RichTextEvent};
use zn_ui_state::{ActiveTab, AppState, ToastKind};
use zn_ui_theme::bidi::{BlockAlign, Dir, auto_bidi, bidi_isolate, block_align, block_dir, is_rtl};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, hot_call, icon,
    parse_hex_color, with_alpha,
};

use crate::native_note::{
    NoteSaveOutcome, NoteWrite, citation_labels, is_detail_deleted, stored_note_html, write_note,
};
use crate::note_toolbar::{
    HIGHLIGHT_PALETTE, NotePanel, TEXT_PALETTE, ToolbarState, cited_item_key,
    normalize_link_target,
};
use crate::rich_note::{
    NoteBlock, NoteInline, note_editable_source, note_html_from_source, parse_note_source,
    parse_zotero_note_html, serialize_zotero_note_html,
};
use crate::util::{first_note_title, open_external_url_in_app, parse_css_color};

/// How long after the last edit the note auto-saves.
const NOTE_TAB_SAVE_DEBOUNCE: Duration = Duration::from_millis(450);

/// Largest attachment file loaded as an inline image in the rich editor.
#[cfg(not(target_arch = "wasm32"))]
const MAX_NOTE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Active view mode inside a full-screen Note tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteTabMode {
    Edit,
    Read,
    Source,
}

/// Full-screen distraction-free Note Editor & Reader tab view.
pub struct NoteTabView {
    note_key: String,
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    mode: NoteTabMode,
    editor: Option<Entity<RichTextEditor>>,
    editor_sub: Option<Subscription>,
    source_input: Entity<ZnTextInput>,
    /// `source_input` holds the note's HTML rather than Markdown.
    source_is_html: bool,
    /// What [`change_stamp`] returned when the stored note was last looked at.
    seen: (u64, bool),
    link_input: Entity<ZnTextInput>,
    meta: Option<NoteMeta>,
    loaded_html: String,
    title: String,
    parent_key: Option<String>,
    parent_title: Option<String>,
    word_count: usize,
    missing: bool,
    newer_schema: bool,
    parse_failed: bool,
    dirty: bool,
    /// `true` when the latest unsaved edits live in `source_input`; `false` when in `editor`.
    dirty_from_source: bool,
    save_error: Option<String>,
    save_gen: u64,
    sel: Value,
    panel: NotePanel,
    pending_link: Option<bool>,
    pending_link_open: bool,
    reader_scroll: ScrollHandle,
    source_scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl NoteTabView {
    pub fn new(
        note_key: String,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        let source_input = cx.new(|cx| {
            ZnTextInput::new("Write a note in Markdown or HTML…", cx)
                .with_multiline()
                .with_transparent_bg()
                .with_font_size(14.5)
        });
        let link_input = cx.new(|cx| {
            ZnTextInput::new("Paste or type a web address…", cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });

        let sub_source = cx.subscribe(&source_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_source_input_event(input.clone(), event, cx))
        });
        let sub_link = cx.subscribe(&link_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_link_input_event(input.clone(), event, cx))
        });
        let sub_quit = cx.on_app_quit(|this: &mut Self, cx| {
            hot_call(|| {
                this.flush_pending(cx);
            });
            async {}
        });
        let sub_state = cx.observe_in(&state, window, |this, _state, window, cx| {
            hot_call(|| this.on_state_changed(window, cx))
        });
        let seen = change_stamp(state.read(cx), &note_key);

        // Load initial note HTML and optional parent item title from the database.
        let (missing, loaded_html, parent_key, parent_title, is_readonly_lib) = {
            let st = state.read(cx);
            let readonly = st.is_active_library_readonly();
            match zn_db::db::items::get_item_detail(st.db(), &note_key)
                .ok()
                .flatten()
            {
                Some(detail) if !is_detail_deleted(&detail.data) => {
                    let html = detail
                        .data
                        .get("note")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let pkey = detail
                        .data
                        .get("parentItem")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let ptitle = pkey.as_deref().and_then(|pk| {
                        zn_db::db::items::get_item_detail(st.db(), pk)
                            .ok()
                            .flatten()
                            .and_then(|pd| {
                                pd.data
                                    .get("title")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|t| !t.is_empty())
                                    .map(str::to_owned)
                            })
                    });
                    (false, html, pkey, ptitle, readonly)
                }
                _ => (true, String::new(), None, None, readonly),
            }
        };

        let title = if missing {
            "Missing note".to_owned()
        } else {
            first_note_title(&loaded_html)
        };
        let word_count = if missing {
            0
        } else {
            count_note_words(&loaded_html)
        };

        let mut view = Self {
            note_key: note_key.clone(),
            state,
            focus_handle,
            mode: NoteTabMode::Edit,
            editor: None,
            editor_sub: None,
            source_input,
            source_is_html: false,
            seen,
            link_input,
            meta: None,
            loaded_html,
            title,
            parent_key,
            parent_title,
            word_count,
            missing,
            newer_schema: false,
            parse_failed: false,
            dirty: false,
            dirty_from_source: false,
            save_error: None,
            save_gen: 0,
            sel: Value::Null,
            panel: NotePanel::None,
            pending_link: None,
            pending_link_open: false,
            reader_scroll: ScrollHandle::new(),
            source_scroll: ScrollHandle::new(),
            _subs: vec![sub_source, sub_link, sub_quit, sub_state],
        };

        if !view.missing {
            view.init_editor_from_loaded_html(is_readonly_lib, window, cx);
            view.sync_tab_title(cx);
        }

        view
    }

    pub fn note_key(&self) -> &str {
        &self.note_key
    }

    /// Save unsaved edits now. Called when the window closes, when Zinc quits and before this
    /// view goes away.
    pub fn flush_pending(&mut self, cx: &mut Context<Self>) {
        let _ = self.flush_internal(true, cx);
    }

    /// Show what the note holds now after it was changed elsewhere (sync, the item pane) while
    /// this tab had no unsaved edits.
    fn on_state_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seen = change_stamp(self.state.read(cx), &self.note_key);
        if seen == self.seen {
            return;
        }
        self.seen = seen;
        if self.dirty || self.missing {
            return;
        }
        let Some(stored) = stored_note_html(self.state.read(cx), &self.note_key) else {
            return;
        };
        if stored == self.loaded_html {
            return;
        }
        self.loaded_html = stored;
        self.title = first_note_title(&self.loaded_html);
        self.word_count = count_note_words(&self.loaded_html);
        self.sync_tab_title(cx);
        if self.editor.is_some() {
            let _ = self.reload_editor_doc(false, window, cx);
        }
        if self.editor.is_none() || self.mode == NoteTabMode::Source {
            self.fill_source(cx);
        }
        cx.notify();
    }

    /// Show the stored note in the source box.
    fn fill_source(&mut self, cx: &mut Context<Self>) {
        let (source, is_html) = note_editable_source(&self.loaded_html);
        self.source_is_html = is_html;
        self.source_input.update(cx, |inp, cx| {
            inp.set_text(source, cx);
        });
    }

    fn init_editor_from_loaded_html(
        &mut self,
        is_readonly_lib: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match parse_note(&self.loaded_html) {
            Ok((doc, meta)) => {
                let newer = meta.is_newer_than_editor();
                let labels = citation_labels(&doc, &meta);
                let image_resolver = self.attachment_image_resolver(&doc, cx);
                let read_only = newer || is_readonly_lib;

                let editor = cx.new(|cx| {
                    let mut ed = RichTextEditor::new(doc, window, cx);
                    ed.set_placeholder(
                        if read_only {
                            "This note is empty."
                        } else {
                            "Start writing…"
                        },
                        cx,
                    );
                    ed.set_citation_labels(labels, cx);
                    ed.set_image_resolver(image_resolver, cx);
                    ed.set_read_only(read_only, cx);
                    ed
                });
                let sub = cx.subscribe_in(
                    &editor,
                    window,
                    |this, editor, event: &RichTextEvent, window, cx| {
                        hot_call(|| this.on_editor_event(editor, event, window, cx))
                    },
                );
                self.sel = editor.read(cx).selection_state();
                self.meta = Some(meta);
                self.newer_schema = newer;
                self.parse_failed = false;
                self.editor_sub = Some(sub);
                let fh = editor.focus_handle(cx);
                self.editor = Some(editor);
                if !read_only {
                    window.focus(&fh, cx);
                }
            }
            Err(_) => {
                // Fall back cleanly to plain Markdown/HTML source editing.
                self.parse_failed = true;
                self.editor = None;
                self.editor_sub = None;
                self.meta = None;
                self.newer_schema = false;
                self.mode = NoteTabMode::Source;
                self.fill_source(cx);
                let fh = self.source_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
        }
    }

    fn reload_editor_doc(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_readonly_lib = self.state.read(cx).is_active_library_readonly();
        match parse_note(&self.loaded_html) {
            Ok((doc, meta)) => {
                let newer = meta.is_newer_than_editor();
                let labels = citation_labels(&doc, &meta);
                let image_resolver = self.attachment_image_resolver(&doc, cx);
                let read_only = newer || is_readonly_lib;
                self.meta = Some(meta);
                self.newer_schema = newer;
                self.parse_failed = false;

                if let Some(editor) = self.editor.clone() {
                    editor.update(cx, |ed, cx| {
                        ed.set_document(doc, cx);
                        ed.set_citation_labels(labels, cx);
                        ed.set_image_resolver(image_resolver, cx);
                        ed.set_read_only(read_only, cx);
                        ed.set_placeholder(
                            if read_only {
                                "This note is empty."
                            } else {
                                "Start writing…"
                            },
                            cx,
                        );
                    });
                    self.sel = editor.read(cx).selection_state();
                    if focus && !read_only {
                        let fh = editor.focus_handle(cx);
                        window.focus(&fh, cx);
                    }
                } else {
                    self.init_editor_from_loaded_html(is_readonly_lib, window, cx);
                }
                true
            }
            Err(_) => {
                self.parse_failed = true;
                false
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn attachment_image_resolver(&self, doc: &Document, cx: &Context<Self>) -> Option<ImageResolver> {
        let st = self.state.read(cx);
        let files: HashMap<String, PathBuf> = image_attachment_keys(doc)
            .into_iter()
            .filter_map(|key| {
                let (path, _url) = st.resolve_attachment_path_and_url(&key);
                path.filter(|p| !p.is_empty()).map(|p| (key, PathBuf::from(p)))
            })
            .collect();
        (!files.is_empty()).then(|| files_resolver(files, MAX_NOTE_IMAGE_BYTES))
    }

    #[cfg(target_arch = "wasm32")]
    fn attachment_image_resolver(&self, _doc: &Document, _cx: &Context<Self>) -> Option<ImageResolver> {
        None
    }

    fn is_read_only(&self, cx: &Context<Self>) -> bool {
        self.newer_schema || self.state.read(cx).is_active_library_readonly()
    }

    fn on_editor_event(
        &mut self,
        _editor: &Entity<RichTextEditor>,
        event: &RichTextEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RichTextEvent::Changed => {
                self.dirty = true;
                self.dirty_from_source = false;
                self.save_error = None;
                self.save_gen = self.save_gen.wrapping_add(1);
                self.refresh_metrics_from_editor(cx);
                self.schedule_save(cx);
                cx.notify();
            }
            RichTextEvent::SelectionChanged(v) => {
                self.sel = v.clone();
                cx.notify();
            }
            RichTextEvent::LinkRequested => {
                self.pending_link_open = true;
                cx.notify();
            }
            RichTextEvent::LinkClicked(url) => self.open_note_link(url, cx),
            RichTextEvent::CitationClicked(attrs) => self.open_cited_item(attrs, cx),
        }
    }

    fn on_source_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Changed(text) => {
                self.dirty = true;
                self.dirty_from_source = true;
                self.save_error = None;
                self.save_gen = self.save_gen.wrapping_add(1);
                self.refresh_metrics_from_source(text, cx);
                self.schedule_save(cx);
                cx.notify();
            }
            TextInputEvent::Submit(_) => {
                let _ = self.flush_internal(false, cx);
                cx.notify();
            }
            TextInputEvent::Cancel => {
                self.panel = NotePanel::None;
                cx.notify();
            }
        }
    }

    fn on_link_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.pending_link = Some(true),
            TextInputEvent::Cancel => self.pending_link = Some(false),
            TextInputEvent::Changed(_) => return,
        }
        cx.notify();
    }

    fn refresh_metrics_from_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let plain = editor.read(cx).document().plain_text();
        self.word_count = count_plain_words(&plain);
        let new_title = title_from_plain_text(&plain);
        if new_title != self.title {
            self.title = new_title;
            self.sync_tab_title(cx);
        }
    }

    fn refresh_metrics_from_source(&mut self, source: &str, cx: &mut Context<Self>) {
        let (plain, extracted_title) = if self.source_is_html {
            zn_notes::note_plain_text_and_title(source)
        } else {
            let html = serialize_zotero_note_html(&parse_note_source(source));
            zn_notes::note_plain_text_and_title(&html)
        };
        self.word_count = count_plain_words(&plain);
        let new_title = if extracted_title.is_empty() {
            "Untitled note".to_owned()
        } else {
            extracted_title
        };
        if new_title != self.title {
            self.title = new_title;
            self.sync_tab_title(cx);
        }
    }

    fn sync_tab_title(&mut self, cx: &mut Context<Self>) {
        let key = self.note_key.clone();
        let title = self.title.clone();
        self.state.update(cx, |st, cx| {
            st.update_note_tab_title(&key, &title, cx);
        });
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let generation = self.save_gen;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(NOTE_TAB_SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| {
                if view.save_gen == generation {
                    let _ = view.flush_internal(false, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn current_serialized_html(&self, cx: &Context<Self>) -> Option<String> {
        if self.dirty_from_source || self.editor.is_none() {
            let source = self.source_input.read(cx).text();
            Some(note_html_from_source(source, self.source_is_html))
        } else {
            let editor = self.editor.as_ref()?;
            let meta = self.meta.as_ref()?;
            Some(serialize_note(editor.read(cx).document(), meta))
        }
    }

    fn flush_internal(&mut self, closing: bool, cx: &mut Context<Self>) -> NoteSaveOutcome {
        if !self.dirty || self.missing || self.newer_schema {
            return NoteSaveOutcome::Nothing;
        }
        let Some(html) = self.current_serialized_html(cx) else {
            return NoteSaveOutcome::Nothing;
        };

        match write_note(&self.state, &self.note_key, &self.loaded_html, html, closing, cx) {
            NoteWrite::Unchanged(stored) => {
                self.dirty = false;
                self.save_error = None;
                self.loaded_html = stored;
                NoteSaveOutcome::Nothing
            }
            NoteWrite::Saved(stored) => {
                self.loaded_html = stored;
                self.dirty = false;
                self.save_error = None;
                self.title = first_note_title(&self.loaded_html);
                self.word_count = count_note_words(&self.loaded_html);
                self.sync_tab_title(cx);
                cx.notify();
                NoteSaveOutcome::Saved
            }
            NoteWrite::Copied { key, html } => {
                self.loaded_html = html;
                self.dirty = false;
                self.save_error = None;
                self.title = first_note_title(&self.loaded_html);
                self.retarget(key, cx);
                cx.notify();
                NoteSaveOutcome::SavedAsCopy
            }
            NoteWrite::Gone => {
                self.dirty = false;
                self.missing = true;
                NoteSaveOutcome::Nothing
            }
            NoteWrite::Failed(reason) => {
                self.save_error = Some(reason);
                NoteSaveOutcome::Failed
            }
        }
    }

    /// The edits went into the separate note `copy`: point this view and its tab at it, so later
    /// saves go there too and do not make another copy each time.
    fn retarget(&mut self, copy: String, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.note_key, copy);
        let (key, title, parent) = (
            self.note_key.clone(),
            self.title.clone(),
            self.parent_key.clone(),
        );
        self.state.update(cx, |st, cx| {
            // The tab is already gone when the save is the one made while closing it.
            if !st.note_tabs.iter().any(|t| t.id == old) {
                return;
            }
            let active = st.active_tab.clone();
            st.open_note_tab(&key, &title, parent, None, cx);
            st.close_note_tab(&old, cx);
            if active != ActiveTab::Note(old) {
                st.active_tab = active;
            }
        });
    }

    fn switch_mode(&mut self, next: NoteTabMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == next {
            return;
        }
        // Always persist pending edits before moving between modes.
        if self.dirty {
            let outcome = self.flush_internal(false, cx);
            if outcome == NoteSaveOutcome::Failed {
                cx.notify();
                return;
            }
        }
        self.panel = NotePanel::None;

        let prev = self.mode;
        match next {
            NoteTabMode::Edit => {
                if self.newer_schema {
                    self.mode = NoteTabMode::Edit;
                    let _ = self.reload_editor_doc(true, window, cx);
                } else if prev == NoteTabMode::Source || self.editor.is_none() {
                    if self.reload_editor_doc(true, window, cx) {
                        self.mode = NoteTabMode::Edit;
                        self.dirty_from_source = false;
                    } else {
                        self.state.update(cx, |st, cx| {
                            st.toast(
                                "Stayed in source mode",
                                Some(
                                    "This note contains content the rich editor cannot display yet."
                                        .to_owned(),
                                ),
                                ToastKind::Info,
                                cx,
                            );
                        });
                        return;
                    }
                } else {
                    self.mode = NoteTabMode::Edit;
                    self.dirty_from_source = false;
                    if let Some(editor) = self.editor.clone() {
                        let ro = self.is_read_only(cx);
                        editor.update(cx, |ed, cx| ed.set_read_only(ro, cx));
                        if !ro {
                            let fh = editor.focus_handle(cx);
                            window.focus(&fh, cx);
                        }
                    }
                }
            }
            NoteTabMode::Read => {
                self.mode = NoteTabMode::Read;
                self.reader_scroll.set_offset(gpui::point(px(0.), px(0.)));
            }
            NoteTabMode::Source => {
                self.fill_source(cx);
                self.mode = NoteTabMode::Source;
                if !self.is_read_only(cx) {
                    let fh = self.source_input.read(cx).focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
        }
        cx.notify();
    }

    fn run_command(
        &mut self,
        name: &str,
        args: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        editor.update(cx, |ed, cx| {
            ed.run_command(name, &args, window, cx);
        });
        self.sel = editor.read(cx).selection_state();
        let fh = editor.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn toggle_panel(&mut self, panel: NotePanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == panel {
            self.panel = NotePanel::None;
            if let Some(ed) = self.editor.clone() {
                let fh = ed.focus_handle(cx);
                window.focus(&fh, cx);
            }
        } else {
            self.panel = panel;
            if panel == NotePanel::Link {
                let current = self.sel["marks"]["link"]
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

    fn apply_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.link_input.read(cx).text().to_owned();
        self.panel = NotePanel::None;
        if let Some(href) = normalize_link_target(&raw) {
            self.run_command("setLink", json!({ "href": href }), window, cx);
        } else if let Some(ed) = self.editor.clone() {
            let fh = ed.focus_handle(cx);
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    fn open_note_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match open_external_url_in_app(url, cx) {
            Ok(()) => self.state.update(cx, |st, cx| {
                st.toast("Opened link", Some(url.to_owned()), ToastKind::Info, cx);
            }),
            Err(err) => self.state.update(cx, |st, cx| {
                st.toast("Could not open link", Some(err), ToastKind::Error, cx);
            }),
        }
    }

    fn open_cited_item(&mut self, attrs: &Value, cx: &mut Context<Self>) {
        let Some(key) = cited_item_key(attrs) else {
            self.state.update(cx, |st, cx| {
                st.toast("This citation has no linked item", None, ToastKind::Info, cx);
            });
            return;
        };
        self.state.update(cx, |st, cx| {
            let exists = zn_db::db::items::get_item_detail(st.db(), &key)
                .ok()
                .flatten()
                .is_some();
            if !exists {
                st.toast(
                    "Cited item not found in this library",
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            }
            st.active_tab = ActiveTab::Library;
            let index = st.items.iter().position(|i| i.key == key).unwrap_or(0);
            st.select_item(key, index, false, false, cx);
        });
    }

    fn jump_to_parent_item(&mut self, cx: &mut Context<Self>) {
        let Some(pk) = self.parent_key.clone() else {
            return;
        };
        self.flush_pending(cx);
        self.state.update(cx, |st, cx| {
            st.active_tab = ActiveTab::Library;
            let index = st.items.iter().position(|i| i.key == pk).unwrap_or(0);
            st.select_item(pk, index, false, false, cx);
        });
    }

    fn close_tab(&mut self, cx: &mut Context<Self>) {
        self.flush_pending(cx);
        let key = self.note_key.clone();
        self.state.update(cx, |st, cx| {
            st.close_note_tab(&key, cx);
        });
    }

    fn render_header(&self, read_only: bool, theme: &ThemeTokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let note_key = self.note_key.clone();
        let title_rtl = is_rtl(&self.title);
        let title_display = auto_bidi(&self.title);
        let words_label = format!("{} words", self.word_count);

        // Left: icon + note title + optional clickable parent-item pill.
        let mut left = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .child(icon("file-pen", 16., theme.primary_deep))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(13.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .when(title_rtl, |d| d.text_right())
                    .child(title_display),
            );

        if let Some(parent_title) = self.parent_title.as_deref() {
            let hover_bg = with_alpha(theme.foreground, 0.07);
            let display = auto_bidi(parent_title);
            left = left.child(
                div()
                    .id(SharedString::from(format!("note-tab-parent-{note_key}")))
                    .flex()
                    .flex_none()
                    .max_w(px(260.))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .px(px(8.))
                    .py(px(2.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.jump_to_parent_item(cx);
                    }))
                    .child(icon("file-text", 11., theme.muted_foreground))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(display),
                    ),
            );
        }

        // Center/Right: Edit / Read / Source segmented mode toggle.
        let mode_switcher = div()
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .p(px(2.))
            .gap(px(2.))
            .child(self.render_mode_btn(
                "edit",
                "note-tab-mode-edit",
                "Edit",
                "pencil",
                NoteTabMode::Edit,
                theme,
                cx,
            ))
            .child(self.render_mode_btn(
                "read",
                "note-tab-mode-read",
                "Read",
                "eye",
                NoteTabMode::Read,
                theme,
                cx,
            ))
            .child(self.render_mode_btn(
                "source",
                "note-tab-mode-source",
                "Source",
                "code",
                NoteTabMode::Source,
                theme,
                cx,
            ));

        // Right: word count, save status (+ Save button when dirty), and Close button.
        let status_el = if self.missing {
            None
        } else if read_only {
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .bg(theme.muted)
                    .px(px(8.))
                    .py(px(2.))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child("Read-only"),
            )
        } else if self.dirty {
            let fg = if self.save_error.is_some() {
                theme.error
            } else {
                theme.amber
            };
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_size(px(11. * theme.scale))
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(div().size(px(6.)).rounded_full().bg(fg))
                            .child("Unsaved"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("note-tab-save-{note_key}")))
                            .flex()
                            .flex_none()
                            .h(px(theme.fixed_height(24.)))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(5.))
                            .bg(theme.primary)
                            .px(px(9.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                let _ = this.flush_internal(false, cx);
                                cx.notify();
                            }))
                            .child(icon("save", 12., theme.primary_foreground))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_foreground)
                                    .whitespace_nowrap()
                                    .child("Save"),
                            ),
                    ),
            )
        } else {
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(icon("check", 12., theme.success))
                    .child("Saved"),
            )
        };

        let close_hover = with_alpha(theme.foreground, 0.07);
        let right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .when(!self.missing, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(words_label),
                )
            })
            .when_some(status_el, |d, el| d.child(el))
            .child(
                div()
                    .id(SharedString::from(format!("note-tab-close-{note_key}")))
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(24.)))
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(close_hover))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.close_tab(cx);
                    }))
                    .child(icon("x", 12., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child("Close"),
                    ),
            );

        div()
            .id(SharedString::from(format!("note-tab-header-{}", self.note_key)))
            .debug_selector(|| "note-tab-header".into())
            .flex()
            .flex_none()
            .h(px(44.))
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(16.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .child(left)
            .child(mode_switcher)
            .child(right)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mode_btn(
        &self,
        slug: &'static str,
        selector: &'static str,
        label: &'static str,
        ic: &'static str,
        target: NoteTabMode,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.mode == target;
        let hover_bg = with_alpha(theme.foreground, 0.05);
        div()
            .id(SharedString::from(format!("note-tab-mode-{slug}-{}", self.note_key)))
            .debug_selector(move || selector.into())
            .flex()
            .h(px(theme.fixed_height(24.)))
            .items_center()
            .gap(px(5.))
            .rounded(px(5.))
            .px(px(9.))
            .cursor_pointer()
            .when(active, |d| d.bg(theme.background))
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |this, _ev, window, cx| {
                this.switch_mode(target, window, cx);
            }))
            .child(icon(
                ic,
                12.,
                if active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                },
            ))
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .child(label),
            )
    }

    fn render_formatting_toolbar(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let note_key = &self.note_key;
        let st = ToolbarState::from_json(&self.sel);
        let panel = self.panel;

        macro_rules! cmd_btn {
            ($slug:literal, $icon:literal, $pressed:expr, $cmd:literal) => {
                tb_icon_btn(format!("nt-{}-{}", $slug, note_key), $icon, $pressed, true, theme)
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.run_command($cmd, json!({}), window, cx);
                    }))
            };
        }

        let undo = tb_icon_btn(format!("nt-undo-{note_key}"), "undo", false, st.can_undo, theme)
            .when(st.can_undo, |b| {
                b.on_click(cx.listener(|this, _ev, window, cx| {
                    this.run_command("undo", json!({}), window, cx);
                }))
            });
        let redo = tb_icon_btn(format!("nt-redo-{note_key}"), "redo", false, st.can_redo, theme)
            .when(st.can_redo, |b| {
                b.on_click(cx.listener(|this, _ev, window, cx| {
                    this.run_command("redo", json!({}), window, cx);
                }))
            });

        let h1 = tb_text_btn(
            format!("nt-h1-{note_key}"),
            "H1",
            st.block == "heading1",
            theme,
        )
        .on_click(cx.listener(|this, _ev, window, cx| {
            let target = if ToolbarState::from_json(&this.sel).block == "heading1" {
                "paragraph"
            } else {
                "heading1"
            };
            this.run_command("setBlock", json!({ "type": target }), window, cx);
        }));
        let h2 = tb_text_btn(
            format!("nt-h2-{note_key}"),
            "H2",
            st.block == "heading2",
            theme,
        )
        .on_click(cx.listener(|this, _ev, window, cx| {
            let target = if ToolbarState::from_json(&this.sel).block == "heading2" {
                "paragraph"
            } else {
                "heading2"
            };
            this.run_command("setBlock", json!({ "type": target }), window, cx);
        }));

        let has_link = st.link.is_some();
        let tc_btn = tb_icon_btn(
            format!("nt-tc-{note_key}"),
            "palette",
            panel == NotePanel::Text || st.text_color.is_some(),
            true,
            theme,
        )
        .on_click(cx.listener(|this, _ev, window, cx| {
            this.toggle_panel(NotePanel::Text, window, cx);
        }));
        let hl_btn = tb_icon_btn(
            format!("nt-hl-{note_key}"),
            "highlighter",
            panel == NotePanel::Highlight || st.bg_color.is_some(),
            true,
            theme,
        )
        .on_click(cx.listener(|this, _ev, window, cx| {
            this.toggle_panel(NotePanel::Highlight, window, cx);
        }));
        let link_btn = tb_icon_btn(
            format!("nt-link-{note_key}"),
            "link",
            panel == NotePanel::Link || has_link,
            true,
            theme,
        )
        .on_click(cx.listener(|this, _ev, window, cx| {
            this.toggle_panel(NotePanel::Link, window, cx);
        }));

        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .w_full()
            .max_w(px(860.))
            .gap(px(2.))
            .px(px(12.))
            .py(px(5.))
            .child(undo)
            .child(redo)
            .child(tb_sep(theme))
            .child(h1)
            .child(h2)
            .child(tb_sep(theme))
            .child(cmd_btn!("bold", "bold", st.bold, "toggleBold"))
            .child(cmd_btn!("italic", "italic", st.italic, "toggleItalic"))
            .child(cmd_btn!("underline", "underline", st.underline, "toggleUnderline"))
            .child(cmd_btn!("strike", "strikethrough", st.strike, "toggleStrike"))
            .child(cmd_btn!("code", "code", st.code, "toggleCode"))
            .child(tb_sep(theme))
            .child(cmd_btn!("ul", "list", st.block == "bullet", "toggleBulletList"))
            .child(cmd_btn!("ol", "list-ordered", st.block == "ordered", "toggleOrderedList"))
            .child(cmd_btn!("quote", "quote", st.block == "quote", "toggleQuote"))
            .child(tb_sep(theme))
            .child(tc_btn)
            .child(hl_btn)
            .child(link_btn)
            .child(tb_sep(theme))
            .child(
                tb_icon_btn(format!("nt-clear-{note_key}"), "eraser", false, true, theme)
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.run_command("clearFormatting", json!({}), window, cx);
                    })),
            );

        let mut wrap = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .w_full()
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border_soft)
            .child(row);

        match panel {
            NotePanel::None | NotePanel::Heading => {}
            NotePanel::Highlight | NotePanel::Text => {
                let is_hl = panel == NotePanel::Highlight;
                let (palette, current, cmd, label) = if is_hl {
                    (HIGHLIGHT_PALETTE, &st.bg_color, "setBgColor", "Highlight")
                } else {
                    (TEXT_PALETTE, &st.text_color, "setTextColor", "Text color")
                };
                let mut strip = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .max_w(px(760.))
                    .gap(px(6.))
                    .px(px(12.))
                    .pb(px(7.))
                    .pt(px(2.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(label),
                    );
                for &(name, hex) in palette {
                    let swatch = parse_hex_color(&hex[..7.min(hex.len())]).unwrap_or(theme.primary);
                    let active = current
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(hex));
                    strip = strip.child(
                        div()
                            .id(SharedString::from(format!(
                                "nt-sw-{}-{name}-{note_key}",
                                if is_hl { "hl" } else { "tc" }
                            )))
                            .flex_none()
                            .size(px(18.))
                            .rounded_full()
                            .border_1()
                            .border_color(if active {
                                theme.primary_deep
                            } else {
                                with_alpha(theme.foreground, 0.25)
                            })
                            .bg(swatch)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                this.run_command(cmd, json!({ "color": hex }), window, cx);
                                this.panel = NotePanel::None;
                                cx.notify();
                            })),
                    );
                }
                strip = strip.child(
                    tb_wide_btn(
                        format!("nt-sw-clear-{note_key}"),
                        "x",
                        "No color",
                        false,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        this.run_command(cmd, json!({ "color": null }), window, cx);
                        this.panel = NotePanel::None;
                        cx.notify();
                    })),
                );
                wrap = wrap.child(strip);
            }
            NotePanel::Link => {
                let mut strip = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .max_w(px(620.))
                    .gap(px(6.))
                    .px(px(12.))
                    .pb(px(7.))
                    .pt(px(2.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Link"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(theme.ring)
                            .bg(theme.card)
                            .px(px(8.))
                            .py(px(3.))
                            .child(self.link_input.clone()),
                    )
                    .child(
                        tb_wide_btn(
                            format!("nt-link-apply-{note_key}"),
                            "check",
                            "Apply",
                            false,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.apply_link(window, cx);
                        })),
                    );
                if has_link {
                    strip = strip.child(
                        tb_wide_btn(
                            format!("nt-link-remove-{note_key}"),
                            "x",
                            "Remove",
                            false,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.run_command("setLink", json!({ "href": null }), window, cx);
                            this.panel = NotePanel::None;
                            cx.notify();
                        })),
                    );
                }
                wrap = wrap.child(strip);
            }
        }

        wrap
    }

    fn render_missing_state(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .p(px(32.))
            .child(
                div()
                    .opacity(0.45)
                    .child(icon("sticky-note", 42., theme.muted_foreground)),
            )
            .child(
                div()
                    .text_size(px(16. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("This note is no longer available"),
            )
            .child(
                div()
                    .max_w(px(400.))
                    .text_center()
                    .text_size(px(13. * theme.scale))
                    .line_height(px(20. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("It may have been moved to the trash or deleted from this library."),
            )
            .child(
                button(
                    "note-tab-back-to-library",
                    "Back to Library",
                    Some("arrow-left"),
                    ButtonVariant::Outline,
                    32.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.close_tab(cx);
                })),
            )
    }

    fn render_readonly_banner(&self, theme: &ThemeTokens) -> Div {
        let message = if self.newer_schema {
            "This note was saved by a newer version of Zotero. It is open in read-only mode so nothing in it is lost."
        } else {
            "This library is read-only. You can read this note, but changes can't be saved."
        };
        div()
            .flex()
            .flex_none()
            .w_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .px(px(16.))
            .py(px(7.))
            .bg(theme.primary_soft)
            .border_b_1()
            .border_color(theme.primary_line)
            .child(icon("book-open", 13., theme.primary_deep))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.primary_deep)
                    .child(message),
            )
    }

    fn render_edit_body(
        &self,
        read_only: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(editor) = self.editor.clone() else {
            return self.render_source_body(read_only, theme, cx);
        };

        div()
            .id(SharedString::from(format!("note-tab-edit-{}", self.note_key)))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .bg(theme.background)
            .when(!read_only, |d| d.child(self.render_formatting_toolbar(theme, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(780.))
                    .px(px(32.))
                    .pt(px(28.))
                    .pb(px(16.))
                    .child(editor),
            )
    }

    fn render_read_body(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let blocks = if self.dirty && self.dirty_from_source {
            let source = self.source_input.read(cx).text();
            if self.source_is_html {
                parse_zotero_note_html(source)
            } else {
                parse_note_source(source)
            }
        } else if let (true, Some(editor), Some(meta)) =
            (self.dirty, self.editor.as_ref(), self.meta.as_ref())
        {
            let html = serialize_note(editor.read(cx).document(), meta);
            parse_zotero_note_html(&html)
        } else {
            parse_zotero_note_html(&self.loaded_html)
        };
        let parent_key = self
            .parent_key
            .as_deref()
            .unwrap_or(&self.note_key)
            .to_owned();

        div()
            .id(SharedString::from(format!("note-tab-read-{}", self.note_key)))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.reader_scroll)
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .items_center()
                    .px(px(32.))
                    .py(px(40.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .max_w(px(760.))
                            .gap(px(14.))
                            .child(self.render_reader_blocks(&blocks, &parent_key, theme, cx)),
                    ),
            )
    }

    fn render_source_body(
        &self,
        read_only: bool,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let hint = if self.parse_failed {
            "This note uses content the rich editor cannot display yet, so it is open as plain source."
        } else if read_only {
            "Read-only source preview."
        } else {
            "Markdown & Zotero HTML · Shift+Enter for a new line · Auto-saves as you type"
        };

        div()
            .id(SharedString::from(format!("note-tab-source-{}", self.note_key)))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.source_scroll)
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .items_center()
                    .px(px(32.))
                    .py(px(28.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .max_w(px(780.))
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(hint),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_h(px(420.))
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.card)
                                    .px(px(16.))
                                    .py(px(14.))
                                    .font_family(theme.font_mono.clone())
                                    .when(read_only, |d| {
                                        d.child(
                                            div()
                                                .text_size(px(13.5 * theme.scale))
                                                .line_height(px(21. * theme.scale))
                                                .text_color(theme.foreground)
                                                .child(self.source_input.read(cx).text().to_owned()),
                                        )
                                    })
                                    .when(!read_only, |d| d.child(self.source_input.clone())),
                            ),
                    ),
            )
    }

    /// Renders `NoteBlock`s in a comfortable editorial reading column wired directly to
    /// `NoteTabView`'s `AppState` (since `rich_note::render_rich_note_blocks` is currently typed
    /// against `Context<ItemPaneView>`).
    fn render_reader_blocks(
        &self,
        blocks: &[NoteBlock],
        parent_item_key: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        if blocks.is_empty() {
            return div()
                .text_size(px(15. * theme.scale))
                .italic()
                .text_color(theme.muted_foreground)
                .child("This note is empty.");
        }

        let mut root = div().flex().flex_col().w_full().gap(px(14.));

        for (b_idx, block) in blocks.iter().enumerate() {
            match block {
                NoteBlock::Heading {
                    level,
                    runs,
                    dir,
                    align,
                } => {
                    let (sz, lh, top_pad) = match level {
                        1 => (26.0, 34.0, 8.0),
                        2 => (21.0, 29.0, 10.0),
                        _ => (17.5, 25.0, 6.0),
                    };
                    let plain = reader_runs_plain_text(runs);
                    let resolved_dir = block_dir(dir.as_deref(), &plain);
                    let resolved_align = block_align(align.as_deref(), resolved_dir);
                    root = root.child(
                        div()
                            .w_full()
                            .pt(px(top_pad))
                            .when(*level == 1, |d| d.font_family(theme.font_title.clone()))
                            .text_size(px(sz * theme.scale))
                            .line_height(px(lh * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                            .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                            .child(self.render_reader_inlines(
                                runs,
                                parent_item_key,
                                b_idx,
                                sz,
                                resolved_dir,
                                resolved_align,
                                theme,
                                cx,
                            )),
                    );
                }
                NoteBlock::Paragraph { runs, dir, align } => {
                    let plain = reader_runs_plain_text(runs);
                    let resolved_dir = block_dir(dir.as_deref(), &plain);
                    let resolved_align = block_align(align.as_deref(), resolved_dir);
                    root = root.child(
                        div()
                            .w_full()
                            .text_size(px(15.5 * theme.scale))
                            .line_height(px(26. * theme.scale))
                            .text_color(theme.foreground)
                            .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                            .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                            .child(self.render_reader_inlines(
                                runs,
                                parent_item_key,
                                b_idx,
                                15.5,
                                resolved_dir,
                                resolved_align,
                                theme,
                                cx,
                            )),
                    );
                }
                NoteBlock::BulletList { items } => {
                    let mut list = div().flex().flex_col().w_full().gap(px(6.)).pl(px(6.));
                    for (i_idx, item) in items.iter().enumerate() {
                        let plain = reader_runs_plain_text(&item.runs);
                        let resolved_dir = block_dir(item.dir.as_deref(), &plain);
                        let resolved_align = block_align(item.align.as_deref(), resolved_dir);
                        let is_rtl_item = resolved_dir == Dir::Rtl;
                        list = list.child(
                            div()
                                .flex()
                                .items_start()
                                .w_full()
                                .gap(px(10.))
                                .when(is_rtl_item, |d| d.flex_row_reverse())
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(14.))
                                        .text_size(px(15.5 * theme.scale))
                                        .line_height(px(25. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .when(is_rtl_item, |d| d.text_right())
                                        .child("•"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(15.5 * theme.scale))
                                        .line_height(px(25. * theme.scale))
                                        .text_color(theme.foreground)
                                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                                        .child(self.render_reader_inlines(
                                            &item.runs,
                                            parent_item_key,
                                            b_idx * 100 + i_idx,
                                            15.5,
                                            resolved_dir,
                                            resolved_align,
                                            theme,
                                            cx,
                                        )),
                                ),
                        );
                    }
                    root = root.child(list);
                }
                NoteBlock::OrderedList { items } => {
                    let mut list = div().flex().flex_col().w_full().gap(px(6.)).pl(px(6.));
                    for (i_idx, item) in items.iter().enumerate() {
                        let plain = reader_runs_plain_text(&item.runs);
                        let resolved_dir = block_dir(item.dir.as_deref(), &plain);
                        let resolved_align = block_align(item.align.as_deref(), resolved_dir);
                        let is_rtl_item = resolved_dir == Dir::Rtl;
                        list = list.child(
                            div()
                                .flex()
                                .items_start()
                                .w_full()
                                .gap(px(10.))
                                .when(is_rtl_item, |d| d.flex_row_reverse())
                                .child(
                                    div()
                                        .flex_none()
                                        .min_w(px(22.))
                                        .text_size(px(14.5 * theme.scale))
                                        .line_height(px(25. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .when(is_rtl_item, |d| d.text_right())
                                        .child(format!("{}.", i_idx + 1)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(15.5 * theme.scale))
                                        .line_height(px(25. * theme.scale))
                                        .text_color(theme.foreground)
                                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                                        .child(self.render_reader_inlines(
                                            &item.runs,
                                            parent_item_key,
                                            b_idx * 100 + i_idx,
                                            15.5,
                                            resolved_dir,
                                            resolved_align,
                                            theme,
                                            cx,
                                        )),
                                ),
                        );
                    }
                    root = root.child(list);
                }
                NoteBlock::Blockquote { runs, dir, align } => {
                    let plain = reader_runs_plain_text(runs);
                    let resolved_dir = block_dir(dir.as_deref(), &plain);
                    let resolved_align = block_align(align.as_deref(), resolved_dir);
                    let is_rtl_quote = resolved_dir == Dir::Rtl;
                    root = root.child(
                        div()
                            .w_full()
                            .bg(with_alpha(theme.primary_soft, 0.55))
                            .border_color(theme.primary_line)
                            .when(is_rtl_quote, |d| {
                                d.rounded_l(px(8.))
                                    .border_r_2()
                                    .pr(px(16.))
                                    .pl(px(14.))
                            })
                            .when(!is_rtl_quote, |d| {
                                d.rounded_r(px(8.))
                                    .border_l_2()
                                    .pl(px(16.))
                                    .pr(px(14.))
                            })
                            .py(px(10.))
                            .text_size(px(15. * theme.scale))
                            .line_height(px(24. * theme.scale))
                            .italic()
                            .text_color(theme.secondary_foreground)
                            .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                            .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                            .child(self.render_reader_inlines(
                                runs,
                                parent_item_key,
                                b_idx,
                                15.0,
                                resolved_dir,
                                resolved_align,
                                theme,
                                cx,
                            )),
                    );
                }
                NoteBlock::CodeBlock { lang, code } => {
                    let mut card = div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .rounded(px(8.))
                        .bg(theme.muted)
                        .border_1()
                        .border_color(theme.border_soft)
                        .overflow_hidden();
                    if let Some(l) = lang.as_deref().filter(|s| !s.is_empty()) {
                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .px(px(14.))
                                .py(px(5.))
                                .border_b_1()
                                .border_color(theme.border_soft)
                                .bg(with_alpha(theme.foreground, 0.03))
                                .child(
                                    div()
                                        .font_family(theme.font_mono.clone())
                                        .text_size(px(11. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(l.to_owned()),
                                ),
                        );
                    }
                    card = card.child(
                        div()
                            .px(px(14.))
                            .py(px(12.))
                            .font_family(theme.font_mono.clone())
                            .text_size(px(13. * theme.scale))
                            .line_height(px(20. * theme.scale))
                            .text_color(theme.foreground)
                            .child(code.clone()),
                    );
                    root = root.child(card);
                }
                NoteBlock::Table { headers, rows } => {
                    let mut table = div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .overflow_hidden();
                    if !headers.is_empty() {
                        let mut hrow = div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .bg(theme.muted)
                            .border_b_1()
                            .border_color(theme.border);
                        for (ci, h) in headers.iter().enumerate() {
                            hrow = hrow.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(ci > 0, |d| d.border_l_1().border_color(theme.border))
                                    .px(px(12.))
                                    .py(px(8.))
                                    .text_size(px(13. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(h.clone()),
                            );
                        }
                        table = table.child(hrow);
                    }
                    for (ri, row) in rows.iter().enumerate() {
                        let row_bg = if ri % 2 == 1 {
                            with_alpha(theme.muted, 0.4)
                        } else {
                            theme.background
                        };
                        let mut rdiv = div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .bg(row_bg)
                            .when(ri > 0, |d| d.border_t_1().border_color(theme.border_soft));
                        for (ci, cell) in row.iter().enumerate() {
                            rdiv = rdiv.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(ci > 0, |d| d.border_l_1().border_color(theme.border_soft))
                                    .px(px(12.))
                                    .py(px(8.))
                                    .text_size(px(13.5 * theme.scale))
                                    .line_height(px(20. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(cell.clone()),
                            );
                        }
                        table = table.child(rdiv);
                    }
                    root = root.child(table);
                }
                NoteBlock::MathBlock { tex } => {
                    root = root.child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap(px(5.))
                            .rounded(px(8.))
                            .bg(theme.primary_soft)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(16.))
                            .py(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(icon("sigma", 12., theme.primary_deep))
                                    .child(
                                        div()
                                            .text_size(px(10.5 * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.primary_deep)
                                            .child("MATH"),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(14. * theme.scale))
                                    .line_height(px(21. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(tex.clone()),
                            ),
                    );
                }
                NoteBlock::Image { src, alt } => {
                    let local_path = PathBuf::from(src);
                    let caption = if !alt.trim().is_empty() {
                        alt.clone()
                    } else {
                        "Embedded image".to_owned()
                    };
                    #[cfg(not(target_arch = "wasm32"))]
                    let has_local_file = !src.is_empty() && local_path.is_file();
                    #[cfg(target_arch = "wasm32")]
                    let has_local_file = false;
                    if has_local_file {
                        root = root.child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(px(6.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme.border_soft)
                                .bg(theme.card)
                                .p(px(10.))
                                .child(
                                    img(local_path)
                                        .w_full()
                                        .max_h(px(420.))
                                        .rounded(px(6.))
                                        .object_fit(ObjectFit::Contain),
                                )
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(caption),
                                ),
                        );
                    } else {
                        root = root.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .w_full()
                                .rounded(px(8.))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border_soft)
                                .px(px(14.))
                                .py(px(12.))
                                .child(icon("image", 16., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(13. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(caption),
                                        )
                                        .when(!src.is_empty() && !src.starts_with("data:"), |d| {
                                            d.child(
                                                div()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_size(px(11. * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child(src.clone()),
                                            )
                                        }),
                                ),
                        );
                    }
                }
                NoteBlock::HorizontalRule => {
                    root = root.child(div().my(px(8.)).h(px(1.)).w_full().bg(theme.border));
                }
            }
        }

        root
    }

    #[allow(clippy::too_many_arguments)]
    fn render_reader_inlines(
        &self,
        runs: &[NoteInline],
        parent_item_key: &str,
        block_idx: usize,
        base_size: f32,
        resolved_dir: Dir,
        resolved_align: BlockAlign,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_rich_widgets = runs.iter().any(|r| {
            matches!(
                r,
                NoteInline::Citation { .. }
                    | NoteInline::AnnotationBackLink { .. }
                    | NoteInline::Link { .. }
                    | NoteInline::MathInline { .. }
            )
        });
        if !has_rich_widgets {
            return build_reader_styled_text(runs, resolved_dir, theme).into_any_element();
        }

        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .gap_x(px(4.))
            .gap_y(px(4.))
            .when(resolved_dir == Dir::Rtl, |d| d.flex_row_reverse())
            .when(resolved_align == BlockAlign::Right, |d| d.justify_end())
            .when(resolved_align == BlockAlign::Center, |d| d.justify_center());

        let mut text_buf: Vec<NoteInline> = Vec::new();
        let flush_text = |buf: &mut Vec<NoteInline>, row: Div, theme: &ThemeTokens| -> Div {
            if buf.is_empty() {
                return row;
            }
            let st = build_reader_styled_text(buf, resolved_dir, theme);
            buf.clear();
            row.child(div().child(st))
        };

        for (r_idx, run) in runs.iter().enumerate() {
            match run {
                NoteInline::Text { .. } => text_buf.push(run.clone()),
                NoteInline::Link { text, href } => {
                    row = flush_text(&mut text_buf, row, theme);
                    let href_click = href.clone();
                    let link_fg = theme.primary;
                    let link_hover = theme.primary_deep;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("nt-rn-link-{block_idx}-{r_idx}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .cursor_pointer()
                            .underline()
                            .text_size(px(base_size * theme.scale))
                            .text_color(link_fg)
                            .hover(move |s| s.text_color(link_hover))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.open_note_link(&href_click, cx);
                            }))
                            .child(text.clone()),
                    );
                }
                NoteInline::MathInline { tex } => {
                    row = flush_text(&mut text_buf, row, theme);
                    row = row.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .rounded(px(4.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(6.))
                            .py(px(1.))
                            .font_family(theme.font_mono.clone())
                            .text_size(px((base_size - 1.5).max(12.0) * theme.scale))
                            .text_color(theme.primary_deep)
                            .child(tex.clone()),
                    );
                }
                NoteInline::Citation {
                    text,
                    data_citation,
                } => {
                    row = flush_text(&mut text_buf, row, theme);
                    let cite_text = text.clone();
                    let data_cite = data_citation.clone();
                    let pill_hover = theme.primary_tint;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("nt-rn-cite-{block_idx}-{r_idx}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .rounded_full()
                            .bg(theme.primary_soft)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(9.))
                            .py(px(1.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pill_hover))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                let linked_key = data_cite
                                    .as_deref()
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .and_then(|v| cited_item_key(&v));
                                if let Some(item_key) = linked_key {
                                    let exists = {
                                        let st = this.state.read(cx);
                                        zn_db::db::items::get_item_detail(st.db(), &item_key)
                                            .ok()
                                            .flatten()
                                            .is_some()
                                    };
                                    if exists {
                                        this.state.update(cx, |st, cx| {
                                            st.active_tab = ActiveTab::Library;
                                            let index = st
                                                .items
                                                .iter()
                                                .position(|i| i.key == item_key)
                                                .unwrap_or(0);
                                            st.select_item(item_key, index, false, false, cx);
                                        });
                                        return;
                                    }
                                }
                                cx.write_to_clipboard(ClipboardItem::new_string(cite_text.clone()));
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Copied citation",
                                        Some(cite_text.clone()),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            }))
                            .child(icon("quote", 10., theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(text.clone()),
                            ),
                    );
                }
                NoteInline::AnnotationBackLink {
                    text,
                    color,
                    page_label,
                    attachment_key,
                    page_index,
                } => {
                    row = flush_text(&mut text_buf, row, theme);
                    let accent = color
                        .as_deref()
                        .and_then(parse_css_color)
                        .unwrap_or(theme.amber);
                    let pill = theme.tinted_pill(accent);
                    let pill_hover = pill.hover_bg;

                    let att_key_opt = attachment_key.clone();
                    let parent_key = parent_item_key.to_owned();
                    let page_lbl = page_label.clone();
                    let page_idx = *page_index;

                    let page_badge = page_lbl
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|p| format!("p. {p}"))
                        .or_else(|| page_idx.map(|i| format!("p. {}", i + 1)));

                    row = row.child(
                        div()
                            .id(SharedString::from(format!("nt-rn-annot-{block_idx}-{r_idx}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(6.))
                            .bg(pill.bg)
                            .border_1()
                            .border_color(pill.border)
                            .px(px(8.))
                            .py(px(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pill_hover))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |st, cx| {
                                    let resolved_att = att_key_opt.clone().or_else(|| {
                                        zn_db::db::items::get_item_detail(st.db(), &parent_key)
                                            .ok()
                                            .flatten()
                                            .and_then(|d| {
                                                d.children
                                                    .iter()
                                                    .find(|c| {
                                                        c.item_type == "attachment"
                                                            && c.link_mode.as_deref()
                                                                != Some("linked_url")
                                                    })
                                                    .map(|c| c.key.clone())
                                            })
                                    });
                                    let tab_title = zn_db::db::items::get_item_detail(
                                        st.db(),
                                        &parent_key,
                                    )
                                    .ok()
                                    .flatten()
                                    .and_then(|d| {
                                        d.data
                                            .get("title")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|t| !t.is_empty())
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_else(|| "PDF Reader".to_owned());

                                    if let Some(ak) = resolved_att {
                                        st.open_attachment_tab(&ak, &tab_title, &parent_key, cx);
                                        if let Some(lbl) = page_lbl
                                            .clone()
                                            .or_else(|| page_idx.map(|i| (i + 1).to_string()))
                                        {
                                            st.toast(
                                                format!("Opened PDF at page {lbl}"),
                                                Some(tab_title),
                                                ToastKind::Info,
                                                cx,
                                            );
                                        }
                                    } else {
                                        st.toast(
                                            "No linked PDF attachment found",
                                            None,
                                            ToastKind::Info,
                                            cx,
                                        );
                                    }
                                });
                            }))
                            .child(div().size(px(7.)).flex_none().rounded_full().bg(accent))
                            .child(
                                div()
                                    .text_size(px(14. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(text.clone()),
                            )
                            .when_some(page_badge, |d, badge| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .rounded(px(4.))
                                        .bg(with_alpha(theme.background, 0.72))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .text_size(px(10.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .child(badge),
                                )
                            }),
                    );
                }
            }
        }

        row = flush_text(&mut text_buf, row, theme);
        row.into_any_element()
    }
}

impl Focusable for NoteTabView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NoteTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.pending_link_open)
            && self.editor.is_some()
            && self.panel != NotePanel::Link
        {
            self.toggle_panel(NotePanel::Link, window, cx);
        }
        if let Some(apply) = self.pending_link.take() {
            if apply {
                self.apply_link(window, cx);
            } else {
                self.panel = NotePanel::None;
                if let Some(ed) = self.editor.clone() {
                    let fh = ed.focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
        }

        let theme = cx.try_global::<ThemeTokens>().cloned().unwrap_or_default();
        let read_only = self.is_read_only(cx);

        let body = if self.missing {
            self.render_missing_state(&theme, cx).into_any_element()
        } else {
            match self.mode {
                NoteTabMode::Edit => self.render_edit_body(read_only, &theme, cx).into_any_element(),
                NoteTabMode::Read => self.render_read_body(&theme, cx).into_any_element(),
                NoteTabMode::Source => self
                    .render_source_body(read_only, &theme, cx)
                    .into_any_element(),
            }
        };

        div()
            .id(SharedString::from(format!("note-tab-view-{}", self.note_key)))
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .child(self.render_header(read_only, &theme, cx))
            .when(!self.missing && read_only, |d| {
                d.child(self.render_readonly_banner(&theme))
            })
            .child(body)
    }
}

// ---------------------------------------------------------------------------
// Toolbar button helpers
// ---------------------------------------------------------------------------

fn tb_icon_btn(
    id: impl Into<SharedString>,
    ic: &'static str,
    pressed: bool,
    enabled: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.08);
    let fg = if !enabled {
        with_alpha(theme.muted_foreground, 0.45)
    } else if pressed {
        theme.primary_deep
    } else {
        theme.foreground
    };
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .size(px(26.))
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(if pressed {
            theme.primary_line
        } else {
            gpui::transparent_black()
        })
        .bg(if pressed {
            theme.primary_soft
        } else {
            gpui::transparent_black()
        })
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
        .child(icon(ic, 14., fg))
}

fn tb_text_btn(
    id: impl Into<SharedString>,
    label: &'static str,
    pressed: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.08);
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(26.)))
        .min_w(px(28.))
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(if pressed {
            theme.primary_line
        } else {
            gpui::transparent_black()
        })
        .bg(if pressed {
            theme.primary_soft
        } else {
            gpui::transparent_black()
        })
        .px(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if pressed {
                    theme.primary_deep
                } else {
                    theme.foreground
                })
                .whitespace_nowrap()
                .child(label),
        )
}

fn tb_wide_btn(
    id: impl Into<SharedString>,
    ic: &'static str,
    label: &'static str,
    pressed: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.08);
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .rounded(px(4.))
        .border_1()
        .border_color(if pressed {
            theme.primary_line
        } else {
            theme.border_soft
        })
        .bg(if pressed {
            theme.primary_soft
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(ic, 12., theme.muted_foreground))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label),
        )
}

fn tb_sep(theme: &ThemeTokens) -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(16.))
        .mx(px(4.))
        .bg(theme.border_soft)
}

// ---------------------------------------------------------------------------
// Note text / HTML helpers
// ---------------------------------------------------------------------------

/// What can change the stored note behind an open tab: a library reload, or a visit to another
/// tab (the item pane edits notes too).
fn change_stamp(state: &AppState, note_key: &str) -> (u64, bool) {
    (
        state.items_revision,
        matches!(&state.active_tab, ActiveTab::Note(id) if id == note_key),
    )
}

fn count_plain_words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn count_note_words(html: &str) -> usize {
    let (plain, _) = zn_notes::note_plain_text_and_title(html);
    count_plain_words(&plain)
}

fn title_from_plain_text(plain: &str) -> String {
    plain
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| {
            let mut chars = line.chars();
            let head: String = chars.by_ref().take(80).collect();
            if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            }
        })
        .unwrap_or_else(|| "Untitled note".to_owned())
}

fn reader_runs_plain_text(runs: &[NoteInline]) -> String {
    let mut out = String::new();
    for run in runs {
        match run {
            NoteInline::Text { text, .. }
            | NoteInline::Link { text, .. }
            | NoteInline::Citation { text, .. }
            | NoteInline::AnnotationBackLink { text, .. } => out.push_str(text),
            NoteInline::MathInline { tex } => out.push_str(tex),
        }
    }
    out
}

fn build_reader_styled_text(
    runs: &[NoteInline],
    resolved_dir: Dir,
    theme: &ThemeTokens,
) -> StyledText {
    let mut plain = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();

    for run in runs {
        if let NoteInline::Text {
            text,
            bold,
            italic,
            underline,
            strike,
            code,
            sup,
            sub,
            color,
            highlight,
        } = run
        {
            if text.is_empty() {
                continue;
            }
            let start = plain.len();
            if *sup {
                plain.push('^');
            } else if *sub {
                plain.push('_');
            }
            plain.push_str(text);
            let end = plain.len();

            let parsed_fg: Option<Hsla> = color.as_deref().and_then(parse_css_color);
            let parsed_bg: Option<Hsla> = highlight
                .as_deref()
                .and_then(parse_css_color)
                .map(|c| with_alpha(c, if theme.dark { 0.35 } else { 0.45 }));

            let mut hs = HighlightStyle::default();
            let mut any = false;

            if *bold {
                hs.font_weight = Some(FontWeight::BOLD);
                any = true;
            }
            if *italic {
                hs.font_style = Some(FontStyle::Italic);
                any = true;
            }
            if *underline {
                hs.underline = Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: parsed_fg.or(Some(theme.foreground)),
                    wavy: false,
                });
                any = true;
            }
            if *strike {
                hs.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: parsed_fg.or(Some(theme.muted_foreground)),
                });
                any = true;
            }
            if *code {
                hs.background_color = Some(theme.muted);
                hs.color = Some(theme.primary_deep);
                any = true;
            }
            if let Some(fg) = parsed_fg {
                hs.color = Some(fg);
                any = true;
            }
            if let Some(bg) = parsed_bg {
                hs.background_color = Some(bg);
                any = true;
            }

            if any {
                highlights.push((start..end, hs));
            }
        }
    }

    let (final_text, final_highlights) = if resolved_dir == Dir::Rtl && !plain.is_empty() {
        let isolated = bidi_isolate(&plain, Dir::Rtl);
        let shift = '\u{2067}'.len_utf8();
        let shifted = highlights
            .into_iter()
            .map(|(r, st)| ((r.start + shift)..(r.end + shift), st))
            .collect();
        (isolated, shifted)
    } else {
        (plain, highlights)
    };

    if final_highlights.is_empty() {
        StyledText::new(final_text)
    } else {
        StyledText::new(final_text).with_highlights(final_highlights)
    }
}

// ---------------------------------------------------------------------------
// Attachment image resolver (native only; wasm32 has no local filesystem)
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
fn image_attachment_keys(doc: &Document) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    doc.for_each_block(|b| {
        for (_, marks) in b.text.spans() {
            let Some(InlineKind::Image(attrs)) = &marks.inline else {
                continue;
            };
            if attrs
                .get("src")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("data:"))
            {
                continue;
            }
            if let Some(key) = attrs
                .get("attachmentKey")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
            {
                if seen.insert(key.to_owned()) {
                    keys.push(key.to_owned());
                }
            }
        }
    });
    keys
}

#[cfg(not(target_arch = "wasm32"))]
fn files_resolver(files: HashMap<String, PathBuf>, cap: u64) -> ImageResolver {
    Rc::new(move |key| read_capped(files.get(key)?, cap))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > cap {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use serde_json::json;
    use zn_db::db::items::{CreateItemOptions, create_item, patch_item};

    use super::*;

    #[gpui::test]
    fn after_an_edit_conflict_the_tab_keeps_saving_into_the_one_copy(cx: &mut TestAppContext) {
        let wrap = |text: &str| format!("<div data-schema-version=\"9\"><p>{text}</p></div>");
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let original = state.update(cx, |st, cx| {
            let data = json!({"itemType": "note", "note": wrap("opened")});
            let key = create_item(
                st.db(),
                data.as_object().expect("note data"),
                Some(st.library_id),
                CreateItemOptions::default(),
            )
            .expect("create note")
            .data["key"]
                .as_str()
                .expect("key")
                .to_owned();
            st.open_note_tab(&key, "opened", None, None, cx);
            key
        });
        let (st, key) = (state.clone(), original.clone());
        let (view, cx) =
            cx.add_window_view(move |window, cx| NoteTabView::new(key, st, window, cx));
        // Changed behind the tab's back.
        state.update(cx, |st, _| {
            let mut patch = serde_json::Map::new();
            patch.insert("note".to_owned(), json!(wrap("changed elsewhere")));
            patch_item(st.db(), &original, &patch).expect("change note");
        });
        let mut type_and_save = |text: &str| {
            view.update(cx, |v, cx| {
                v.source_is_html = false;
                v.source_input
                    .update(cx, |inp, cx| inp.set_text(text.to_owned(), cx));
                v.dirty = true;
                v.dirty_from_source = true;
                v.flush_pending(cx);
                v.note_key().to_owned()
            })
        };

        let first = type_and_save("first edit");
        let second = type_and_save("second edit");

        assert_ne!(first, original);
        assert_eq!(second, first, "the second save made another copy");
        cx.read(|cx| {
            let st = state.read(cx);
            let stored = |key: &str| stored_note_html(st, key).expect("note");
            assert!(stored(&first).contains("second edit"));
            assert!(stored(&original).contains("changed elsewhere"));
            let tabs: Vec<&str> = st.note_tabs.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(tabs, [first.as_str()]);
        });
    }
}
