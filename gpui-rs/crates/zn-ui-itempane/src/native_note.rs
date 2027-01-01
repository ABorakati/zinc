//! Item-pane wiring for the unified [`NoteSession`].
//!
//! When "Edit notes natively" is on, `ItemPaneView` shows the shared `RichTextEditor` plus its
//! formatting toolbar in both View (read-only) and Edit (writable) modes. When the setting is off
//! or a note cannot be parsed, the same [`NoteSession`] manages the pane's source text box so
//! load, dirty tracking, debounce, flush, trash checks, and conflict copies share one code path
//! with full-screen note tabs.

use gpui::{Context, Entity, Focusable, Window};
use serde_json::{Value, json};
use zn_ui_richtext::{RichTextEditor, RichTextEvent};
use zn_ui_state::{ItemFieldSnapshot, ToastKind, UndoAction};
use zn_ui_theme::TextInputEvent;

use crate::ItemPaneView;
use crate::note_session::{
    NoteFlush, NoteSaveOutcome, open_cited_item, open_note_link,
};
use crate::note_toolbar::{NotePanel, normalize_link_target};
use crate::sections::resolve_attachment_path_in_cache;

impl ItemPaneView {
    pub(crate) fn native_setting_on(&self, cx: &Context<Self>) -> bool {
        self.state.read(cx).native_note_editor
    }

    /// True when the open note is currently held by the rich editor (so the toolbar and editor show).
    pub(crate) fn native_editing(&self, note_key: &str) -> bool {
        self.note_session.has_rich_editor_for(note_key)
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
            .filter(|k| !self.note_session.is_parse_failed_for(k))
    }

    /// Create, update, or drop the rich editor so it matches the open note. Runs at the top of
    /// every render.
    pub(crate) fn ensure_native_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.note_session.pending_link_open)
            && self.note_session.editor.is_some()
            && self.native_panel != NotePanel::Link
        {
            self.toggle_native_panel(NotePanel::Link, window, cx);
        }
        if let Some(apply) = self.note_session.pending_link.take() {
            if apply {
                self.apply_native_link(window, cx);
            } else {
                self.native_panel = NotePanel::None;
                if let Some(ed) = self.note_session.editor.clone() {
                    let fh = ed.focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
        }

        let want = self.native_wanted_key(cx);
        let editing = self.is_note_editing();
        self.note_session
            .flush_edit_notices(&self.state, editing, want.as_deref(), cx);

        if want == self.note_session.note_key
            && (want.is_none() || self.note_session.editor.is_some())
        {
            if let Some(key) = want.as_deref() {
                let read_only = !editing || self.note_session.newer_schema;
                let date_modified = self.note_date_modified_for(key, cx);
                if read_only
                    && !self.note_session.dirty
                    && self.load_note_html_cached(key, &date_modified, cx)
                        != self.note_session.loaded_html
                {
                    // Changed elsewhere (sync, plugin, or note tab) while only being viewed: reload.
                } else {
                    if self.note_session.set_read_only(!editing, true, window, cx) {
                        if read_only {
                            self.native_panel = NotePanel::None;
                        }
                        cx.notify();
                    }
                    return;
                }
            } else {
                // `want` is None and no rich editor is active; leave any source-mode session intact.
                return;
            }
        }

        if want.is_none() {
            // Only drop if a rich editor was active (keep source-mode sessions when native is off).
            if self.note_session.editor.is_some() {
                self.drop_note_session(cx);
                if editing {
                    if let Some(key) = self.native_target_key(cx) {
                        let date_modified = self.note_date_modified_for(&key, cx);
                        let html = self.load_note_html_cached(&key, &date_modified, cx);
                        self.fill_note_input(&key, &html, cx);
                    }
                }
            }
            return;
        }

        self.drop_note_session(cx);
        let Some(key) = want else {
            return;
        };

        let date_modified = self.note_date_modified_for(&key, cx);
        let html = self.load_note_html_cached(&key, &date_modified, cx);
        let stamp = (
            self.last_observe_snapshot.items_revision,
            self.last_observe_snapshot.selected_detail_hash,
        );
        let targets = &self.attachment_targets;
        let state_ref = &self.state;

        let ok = self.note_session.load_rich(
            key.clone(),
            html.clone(),
            !editing,
            true,
            false,
            |att_key, cx| resolve_attachment_path_in_cache(targets, stamp, state_ref, att_key, cx).0,
            |this: &mut Self, editor, event, window, cx| {
                this.on_native_event(editor, event, window, cx)
            },
            window,
            cx,
        );

        if ok {
            if self.note_session.newer_schema && editing {
                // Edit was asked for: say why the note stays read-only on the next render.
                cx.notify();
            }
        } else if editing {
            self.fill_note_input(&key, &html, cx);
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteToastOpenedAsText),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::NoteToastRichCannotShow).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
        } else {
            self.note_session.failed_notice_due = true;
        }
    }

    /// Save pending edits, then release the active note session.
    pub(crate) fn drop_note_session(&mut self, cx: &mut Context<Self>) {
        self.flush_note_session(true, cx);
        self.note_session.clear();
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
                self.note_session.mark_editor_dirty();
                self.note_session
                    .schedule_autosave(cx, Self::on_autosave_timer);
                cx.notify();
            }
            RichTextEvent::SelectionChanged(v) => {
                self.note_session.sel = v.clone();
                cx.notify();
            }
            RichTextEvent::LinkRequested => {
                self.note_session.pending_link_open = true;
                cx.notify();
            }
            RichTextEvent::LinkClicked(url) => open_note_link(&self.state, url, cx),
            RichTextEvent::CitationClicked(attrs) => {
                open_cited_item(&self.state, attrs, None, false, cx)
            }
        }
    }

    fn on_autosave_timer(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.note_session.save_gen == generation {
            self.flush_note_session(false, cx);
        }
    }

    /// Write pending edits from the unified [`NoteSession`] (either rich editor or source box).
    pub(crate) fn flush_note_session(
        &mut self,
        closing: bool,
        cx: &mut Context<Self>,
    ) -> NoteSaveOutcome {
        let flush = self
            .note_session
            .flush(&self.state, Some(&self.note_input), closing, cx);
        let outcome = flush.outcome();
        match flush {
            NoteFlush::Saved {
                key,
                before_html,
                after_html,
                from_source,
            } => {
                self.invalidate_note_cache(&key);
                if from_source {
                    let change = ItemFieldSnapshot {
                        item_key: key,
                        field: "note".to_owned(),
                        before: Some(Value::String(before_html)),
                        after: Some(Value::String(after_html)),
                    };
                    self.state.update(cx, |s, _| {
                        s.undo_stack.push(
                            zn_ui_theme::tr(zn_i18n::MsgId::NoteBtnEditNote).to_string(),
                            UndoAction::ItemFieldEdits {
                                changes: vec![change],
                            },
                        );
                    });
                } else {
                    // The editor has its own Undo while it is open.
                    self.state.update(cx, |s, _| s.record_cannot_undo(zn_i18n::MsgId::NoteBtnEditNote, &[key]));
                }
            }
            NoteFlush::SavedAsCopy {
                original_key,
                copy_key,
                ..
            } => {
                self.invalidate_note_cache(&original_key);
                self.invalidate_note_cache(&copy_key);
                // In source mode, point the open child note at the copy so later edits stay on it;
                // in rich mode, `ensure_native_editor` sees the key mismatch on next render and
                // reloads the original note as stored.
                if self.note_session.editor.is_none()
                    && self.open_note_key.as_deref() == Some(original_key.as_str())
                {
                    self.open_note_key = Some(copy_key);
                }
                cx.notify();
            }
            NoteFlush::Nothing | NoteFlush::Gone | NoteFlush::Failed(_) => {}
        }
        outcome
    }

    /// Save pending edits when `window` is about to close. This sets the window's one
    /// "should close" handler, so call it once, where the window is opened.
    pub fn save_note_edits_before_window_closes(
        pane: gpui::WeakEntity<Self>,
        window: &Window,
        cx: &gpui::App,
    ) {
        Self::save_note_edits_before_window_closes_then(pane, window, cx, |_, _| {});
    }

    /// Like `save_note_edits_before_window_closes`, and then runs `then`, for other work the
    /// window's single "should close" handler has to do (saving the window's position).
    pub fn save_note_edits_before_window_closes_then(
        pane: gpui::WeakEntity<Self>,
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
        self.note_session.run_command(name, &args, window, cx);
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
            if let Some(ed) = self.note_session.editor.clone() {
                let fh = ed.focus_handle(cx);
                window.focus(&fh, cx);
            }
        } else {
            self.native_panel = panel;
            if panel == NotePanel::Link {
                let current = self.note_session.sel["marks"]["link"]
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
        } else if let Some(ed) = self.note_session.editor.clone() {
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
            TextInputEvent::Submit(_) => self.note_session.pending_link = Some(true),
            TextInputEvent::Cancel => self.note_session.pending_link = Some(false),
            TextInputEvent::Changed(_) => return,
        }
        cx.notify();
    }
}
