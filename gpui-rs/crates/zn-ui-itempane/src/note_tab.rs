//! Full-screen distraction-free Note Editor & Reader tab view for `ActiveTab::Note(note_key)`.
//!
//! Supports three modes switched from the top header bar:
//! - **Edit** (default): built-in WYSIWYG [`RichTextEditor`] with a clean formatting toolbar and
//!   full Zotero HTML metadata round-tripping via `zn_richtext::html::{parse_note, serialize_note}`.
//! - **Read**: distraction-free editorial reader in a centered `760px` column rendered directly
//!   from `zn_richtext::model::Document` with clickable citations, links, and PDF annotation
//!   back-links.
//! - **Source**: the note's text in a multiline [`ZnTextInput`], as Markdown when that can hold
//!   everything in it, else as its HTML ([`note_editable_source`]).
//!
//! Load, dirty tracking, debounce, flush, trash checks, conflict copies, and image resolution
//! are shared with the item pane through [`NoteSession`].

use gpui::{
    Context, Div, Entity, FocusHandle, Focusable, FontWeight, Render, ScrollHandle, SharedString,
    Stateful, Subscription, Window, div, prelude::*, px,
};
use serde_json::{Value, json};
use zn_ui_richtext::{RichTextEditor, RichTextEvent};
use zn_ui_state::{ActiveTab, AppState, ToastKind};
use zn_ui_theme::bidi::{auto_bidi, is_rtl};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, hot_call, icon,
    parse_hex_color, with_alpha,
};

use crate::note_session::{
    NoteFlush, NoteSaveOutcome, NoteSession, is_detail_deleted, note_html_from_source,
    open_cited_item, open_note_link, stored_note_html,
};
use crate::note_toolbar::{
    HIGHLIGHT_PALETTE, NotePanel, TEXT_PALETTE, ToolbarState, normalize_link_target,
};
use crate::rich_note::{NoteRenderStyle, render_note_document, render_note_html};
use crate::util::first_note_title;

/// Active view mode inside a full-screen Note tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteTabMode {
    Edit,
    Read,
    Source,
}

/// Full-screen distraction-free Note Editor & Reader tab view.
pub struct NoteTabView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    mode: NoteTabMode,
    session: NoteSession,
    source_input: Entity<ZnTextInput>,
    /// What [`change_stamp`] returned when the stored note was last looked at.
    seen: (u64, bool),
    link_input: Entity<ZnTextInput>,
    title: String,
    parent_key: Option<String>,
    parent_title: Option<String>,
    word_count: usize,
    panel: NotePanel,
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
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderNoteTab), cx)
                .with_multiline()
                .with_transparent_bg()
                .with_font_size(14.5)
        });
        let link_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderWebAddress), cx)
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
        let (missing, loaded_html, parent_key, parent_title) = {
            let st = state.read(cx);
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
                    (false, html, pkey, ptitle)
                }
                _ => (true, String::new(), None, None),
            }
        };

        let title = if missing {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteMissing).to_string()
        } else {
            first_note_title(&loaded_html)
        };
        let word_count = if missing {
            0
        } else {
            count_note_words(&loaded_html)
        };

        let mut session = NoteSession {
            note_key: Some(note_key),
            loaded_html,
            missing,
            ..NoteSession::default()
        };
        if missing {
            session.loaded_html.clear();
        }

        let mut view = Self {
            state,
            focus_handle,
            mode: NoteTabMode::Edit,
            session,
            source_input,
            seen,
            link_input,
            title,
            parent_key,
            parent_title,
            word_count,
            panel: NotePanel::None,
            reader_scroll: ScrollHandle::new(),
            source_scroll: ScrollHandle::new(),
            _subs: vec![sub_source, sub_link, sub_quit, sub_state],
        };

        if !view.session.missing {
            if !view.load_rich_editor(false, true, window, cx) {
                view.mode = NoteTabMode::Source;
                view.session.sync_source_input(&view.source_input, cx);
                let fh = view.source_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            view.sync_tab_title(cx);
        }

        view
    }

    pub fn note_key(&self) -> &str {
        self.session.note_key.as_deref().unwrap_or("")
    }

    /// Save unsaved edits now. Called when the window closes, when Zinc quits and before this
    /// view goes away.
    pub fn flush_pending(&mut self, cx: &mut Context<Self>) {
        let _ = self.flush_internal(true, cx);
    }

    /// Show what the note holds now after it was changed elsewhere (sync, the item pane) while
    /// this tab had no unsaved edits.
    fn on_state_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seen = change_stamp(self.state.read(cx), self.note_key());
        if seen == self.seen {
            return;
        }
        self.seen = seen;
        if self.session.dirty || self.session.missing {
            return;
        }
        let Some(stored) = stored_note_html(self.state.read(cx), self.note_key()) else {
            return;
        };
        if stored == self.session.loaded_html {
            return;
        }
        self.session.loaded_html = stored;
        self.title = first_note_title(&self.session.loaded_html);
        self.word_count = count_note_words(&self.session.loaded_html);
        self.sync_tab_title(cx);
        if self.session.editor.is_some() {
            let _ = self.load_rich_editor(true, false, window, cx);
        }
        if self.session.editor.is_none() || self.mode == NoteTabMode::Source {
            self.session.sync_source_input(&self.source_input, cx);
        }
        cx.notify();
    }

    fn load_rich_editor(
        &mut self,
        reuse_editor: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_readonly_lib = self.state.read(cx).is_active_library_readonly();
        let key = self.note_key().to_owned();
        let html = self.session.loaded_html.clone();
        let state_ref = &self.state;
        self.session.load_rich(
            key,
            html,
            is_readonly_lib,
            focus,
            reuse_editor,
            |att_key, cx| state_ref.read(cx).resolve_attachment_path_and_url(att_key).0,
            |this: &mut Self, editor, event, window, cx| {
                this.on_editor_event(editor, event, window, cx)
            },
            window,
            cx,
        )
    }

    fn is_read_only(&self, cx: &Context<Self>) -> bool {
        self.session.newer_schema || self.state.read(cx).is_active_library_readonly()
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
                self.session.mark_editor_dirty();
                self.refresh_metrics_from_editor(cx);
                self.session.schedule_autosave(cx, Self::on_autosave_timer);
                cx.notify();
            }
            RichTextEvent::SelectionChanged(v) => {
                self.session.sel = v.clone();
                cx.notify();
            }
            RichTextEvent::LinkRequested => {
                self.session.pending_link_open = true;
                cx.notify();
            }
            RichTextEvent::LinkClicked(url) => open_note_link(&self.state, url, cx),
            RichTextEvent::CitationClicked(attrs) => {
                open_cited_item(&self.state, attrs, None, true, cx)
            }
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
                self.session.mark_source_dirty();
                self.refresh_metrics_from_source(text, cx);
                self.session.schedule_autosave(cx, Self::on_autosave_timer);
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
            TextInputEvent::Submit(_) => self.session.pending_link = Some(true),
            TextInputEvent::Cancel => self.session.pending_link = Some(false),
            TextInputEvent::Changed(_) => return,
        }
        cx.notify();
    }

    fn on_autosave_timer(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.session.save_gen == generation {
            let _ = self.flush_internal(false, cx);
            cx.notify();
        }
    }

    fn refresh_metrics_from_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.session.editor.as_ref() else {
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
        let html = note_html_from_source(source, self.session.source_is_html);
        let (plain, extracted_title) = zn_notes::note_plain_text_and_title(&html);
        self.word_count = count_plain_words(&plain);
        let new_title = if extracted_title.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ListUntitledNote).to_string()
        } else {
            extracted_title
        };
        if new_title != self.title {
            self.title = new_title;
            self.sync_tab_title(cx);
        }
    }

    fn sync_tab_title(&mut self, cx: &mut Context<Self>) {
        let key = self.note_key().to_owned();
        let title = self.title.clone();
        self.state.update(cx, |st, cx| {
            st.update_note_tab_title(&key, &title, cx);
        });
    }

    fn flush_internal(&mut self, closing: bool, cx: &mut Context<Self>) -> NoteSaveOutcome {
        let flush = self
            .session
            .flush(&self.state, Some(&self.source_input), closing, cx);
        let outcome = flush.outcome();
        match flush {
            NoteFlush::Saved { key, after_html, .. } => {
                self.state.update(cx, |s, _| s.record_cannot_undo(zn_i18n::MsgId::NoteBtnEditNote, &[key]));
                self.title = first_note_title(&after_html);
                self.word_count = count_note_words(&after_html);
                self.sync_tab_title(cx);
                cx.notify();
            }
            NoteFlush::SavedAsCopy {
                original_key,
                copy_key,
                html,
            } => {
                self.title = first_note_title(&html);
                self.word_count = count_note_words(&html);
                self.retarget(original_key, copy_key, cx);
                cx.notify();
            }
            NoteFlush::Nothing | NoteFlush::Gone | NoteFlush::Failed(_) => {}
        }
        outcome
    }

    /// The edits went into the separate note `copy`: point this view's tab at it, so later saves
    /// go there too and do not make another copy each time.
    fn retarget(&mut self, old: String, copy: String, cx: &mut Context<Self>) {
        let (title, parent) = (self.title.clone(), self.parent_key.clone());
        self.state.update(cx, |st, cx| {
            // The tab is already gone when the save is the one made while closing it.
            if !st.note_tabs.iter().any(|t| t.id == old) {
                return;
            }
            let active = st.active_tab.clone();
            st.open_note_tab(&copy, &title, parent, None, cx);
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
        if self.session.dirty {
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
                if self.session.newer_schema {
                    self.mode = NoteTabMode::Edit;
                    let _ = self.load_rich_editor(true, true, window, cx);
                } else if prev == NoteTabMode::Source || self.session.editor.is_none() {
                    if self.load_rich_editor(true, true, window, cx) {
                        self.mode = NoteTabMode::Edit;
                    } else {
                        self.state.update(cx, |st, cx| {
                            st.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::NoteStayedSource),
                                Some(
                                    zn_ui_theme::tr(zn_i18n::MsgId::NoteStayedSourceDesc)
                                        .to_string(),
                                ),
                                ToastKind::Info,
                                cx,
                            );
                        });
                        return;
                    }
                } else {
                    self.mode = NoteTabMode::Edit;
                    self.session.dirty_from_source = false;
                    let ro = self.is_read_only(cx);
                    self.session.set_read_only(ro, true, window, cx);
                    if !ro {
                        if let Some(editor) = self.session.editor.clone() {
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
                self.session.sync_source_input(&self.source_input, cx);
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
        self.session.run_command(name, &args, window, cx);
        cx.notify();
    }

    fn toggle_panel(&mut self, panel: NotePanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == panel {
            self.panel = NotePanel::None;
            if let Some(ed) = self.session.editor.clone() {
                let fh = ed.focus_handle(cx);
                window.focus(&fh, cx);
            }
        } else {
            self.panel = panel;
            if panel == NotePanel::Link {
                let current = self.session.sel["marks"]["link"]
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
        } else if let Some(ed) = self.session.editor.clone() {
            let fh = ed.focus_handle(cx);
            window.focus(&fh, cx);
        }
        cx.notify();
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
        let key = self.note_key().to_owned();
        self.state.update(cx, |st, cx| {
            st.close_note_tab(&key, cx);
        });
    }

    fn render_header(
        &self,
        read_only: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let note_key = self.note_key().to_owned();
        let title_rtl = is_rtl(&self.title);
        let title_display = auto_bidi(&self.title);
        let words_label = zn_ui_theme::tf(
            zn_i18n::MsgId::NoteWordCount,
            &[("count", zn_i18n::Arg::Int(self.word_count as i64))],
        );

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
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .p(px(2.))
            .gap(px(2.))
            .child(self.render_mode_btn(
                "edit",
                "note-tab-mode-edit",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonEdit),
                "pencil",
                NoteTabMode::Edit,
                theme,
                cx,
            ))
            .child(self.render_mode_btn(
                "read",
                "note-tab-mode-read",
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderRead),
                "eye",
                NoteTabMode::Read,
                theme,
                cx,
            ))
            .child(self.render_mode_btn(
                "source",
                "note-tab-mode-source",
                zn_ui_theme::tr(zn_i18n::MsgId::NoteModeSource),
                "code",
                NoteTabMode::Source,
                theme,
                cx,
            ));

        // Right: word count, save status (+ Save button when dirty), and Close button.
        let status_el = if self.session.missing {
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
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteReadOnly)),
            )
        } else if self.session.dirty {
            let fg = if self.session.save_error.is_some() {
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteUnsaved)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("note-tab-save-{note_key}")))
                            .flex()
                            .flex_none()
                            .h(px(theme.fixed_height(24.)))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(theme.radius_sm))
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
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonSave)),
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
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteSaved)),
            )
        };

        let close_hover = with_alpha(theme.foreground, 0.07);
        let right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .when(!self.session.missing, |d| {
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
                    .rounded(px(theme.radius_sm))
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonClose)),
                    ),
            );

        div()
            .id(SharedString::from(format!("note-tab-header-{note_key}")))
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
        label: impl Into<SharedString>,
        ic: &'static str,
        target: NoteTabMode,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.mode == target;
        let hover_bg = with_alpha(theme.foreground, 0.05);
        div()
            .id(SharedString::from(format!(
                "note-tab-mode-{slug}-{}",
                self.note_key()
            )))
            .debug_selector(move || selector.into())
            .flex()
            .h(px(theme.fixed_height(24.)))
            .items_center()
            .gap(px(5.))
            .rounded(px(theme.radius_sm))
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
                    .child(label.into()),
            )
    }

    fn render_formatting_toolbar(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let note_key = self.note_key();
        let st = ToolbarState::from_json(&self.session.sel);
        let panel = self.panel;

        macro_rules! cmd_btn {
            ($slug:literal, $icon:literal, $pressed:expr, $cmd:literal) => {
                tb_icon_btn(
                    format!("nt-{}-{}", $slug, note_key),
                    $icon,
                    $pressed,
                    true,
                    theme,
                )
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
            let target = if ToolbarState::from_json(&this.session.sel).block == "heading1" {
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
            let target = if ToolbarState::from_json(&this.session.sel).block == "heading2" {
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
            .child(cmd_btn!(
                "underline",
                "underline",
                st.underline,
                "toggleUnderline"
            ))
            .child(cmd_btn!("strike", "strikethrough", st.strike, "toggleStrike"))
            .child(cmd_btn!("code", "code", st.code, "toggleCode"))
            .child(tb_sep(theme))
            .child(cmd_btn!("ul", "list", st.block == "bullet", "toggleBulletList"))
            .child(cmd_btn!(
                "ol",
                "list-ordered",
                st.block == "ordered",
                "toggleOrderedList"
            ))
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
                    (
                        HIGHLIGHT_PALETTE,
                        &st.bg_color,
                        "setBgColor",
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteHighlight),
                    )
                } else {
                    (
                        TEXT_PALETTE,
                        &st.text_color,
                        "setTextColor",
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteTextColorLabel),
                    )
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
                for &(name_id, hex) in palette {
                    let name = name_id.key();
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
                            zn_ui_theme::tr(zn_i18n::MsgId::NoteNoColor),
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteLink)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .rounded(px(theme.radius_sm))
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
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonApply),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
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
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteUnavailableTitle)),
            )
            .child(
                div()
                    .max_w(px(400.))
                    .text_center()
                    .text_size(px(13. * theme.scale))
                    .line_height(px(20. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteUnavailableBody)),
            )
            .child(
                button(
                    "note-tab-back-to-library",
                    zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBackToLibrary),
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
        let message = if self.session.newer_schema {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteNewerZoteroBanner)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteReadOnlyLibBanner)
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
        let Some(editor) = self.session.editor.clone() else {
            return self.render_source_body(read_only, theme, cx);
        };

        div()
            .id(SharedString::from(format!(
                "note-tab-edit-{}",
                self.note_key()
            )))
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

    fn render_read_body(&self, theme: &ThemeTokens, cx: &Context<Self>) -> Stateful<Div> {
        let parent_key = self
            .parent_key
            .as_deref()
            .unwrap_or(self.note_key())
            .to_owned();

        let rendered = if self.session.dirty && self.session.dirty_from_source {
            let html = note_html_from_source(
                self.source_input.read(cx).text(),
                self.session.source_is_html,
            );
            render_note_html(
                &html,
                &parent_key,
                &self.state,
                NoteRenderStyle::Editorial,
                true,
                "nt-rn",
                theme,
            )
        } else if let (Some(editor), Some(meta)) =
            (self.session.editor.as_ref(), self.session.meta.as_ref())
        {
            render_note_document(
                editor.read(cx).document(),
                meta,
                &parent_key,
                &self.state,
                NoteRenderStyle::Editorial,
                true,
                "nt-rn",
                theme,
            )
        } else {
            render_note_html(
                &self.session.loaded_html,
                &parent_key,
                &self.state,
                NoteRenderStyle::Editorial,
                true,
                "nt-rn",
                theme,
            )
        };

        div()
            .id(SharedString::from(format!(
                "note-tab-read-{}",
                self.note_key()
            )))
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
                            .child(rendered),
                    ),
            )
    }

    fn render_source_body(
        &self,
        read_only: bool,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let hint = if self.session.parse_failed.is_some() {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteSourceFallbackHint)
        } else if read_only {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteSourceReadOnlyHint)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteSourceEditHint)
        };

        div()
            .id(SharedString::from(format!(
                "note-tab-source-{}",
                self.note_key()
            )))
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
                                    .rounded(px(theme.radius_md))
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
}

impl Focusable for NoteTabView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NoteTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.session.pending_link_open)
            && self.session.editor.is_some()
            && self.panel != NotePanel::Link
        {
            self.toggle_panel(NotePanel::Link, window, cx);
        }
        if let Some(apply) = self.session.pending_link.take() {
            if apply {
                self.apply_link(window, cx);
            } else {
                self.panel = NotePanel::None;
                if let Some(ed) = self.session.editor.clone() {
                    let fh = ed.focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
        }

        let theme = cx.try_global::<ThemeTokens>().cloned().unwrap_or_default();
        let read_only = self.is_read_only(cx);

        let body = if self.session.missing {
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
            .id(SharedString::from(format!(
                "note-tab-view-{}",
                self.note_key()
            )))
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .child(self.render_header(read_only, &theme, cx))
            .when(!self.session.missing && read_only, |d| {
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
        .rounded(px(theme.radius_sm))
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
        .rounded(px(theme.radius_sm))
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
    label: impl Into<SharedString>,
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
        .rounded(px(theme.radius_sm))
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
                .child(label.into()),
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
// Note text / metrics helpers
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
        .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ListUntitledNote).to_string())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::TestAppContext;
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
                v.session.source_is_html = false;
                v.source_input
                    .update(cx, |inp, cx| inp.set_text(text.to_owned(), cx));
                v.session.mark_source_dirty();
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
            assert!(st.undo_stack.last_cannot_be_undone(), "Undo does not take back an older change");
        });
    }

    #[gpui::test]
    fn clean_note_tab_reloads_when_stored_note_changes_elsewhere(cx: &mut TestAppContext) {
        let wrap = |text: &str| format!("<div data-schema-version=\"9\"><p>{text}</p></div>");
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let key = state.update(cx, |st, cx| {
            let data = json!({"itemType": "note", "note": wrap("initial text")});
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
            st.open_note_tab(&key, "initial text", None, None, cx);
            key
        });
        let (st, k) = (state.clone(), key.clone());
        let (view, cx) = cx.add_window_view(move |window, cx| NoteTabView::new(k, st, window, cx));

        state.update(cx, |st, cx| {
            st.save_note_html(&key, wrap("updated from item pane"), cx)
                .expect("save externally");
            st.reload_items_sync();
            cx.notify();
        });
        cx.run_until_parked();

        let plain = cx.read(|cx| {
            let ed = view
                .read(cx)
                .session
                .editor
                .as_ref()
                .expect("editor")
                .clone();
            ed.read(cx).document().plain_text()
        });
        assert_eq!(plain, "updated from item pane");
    }
}
