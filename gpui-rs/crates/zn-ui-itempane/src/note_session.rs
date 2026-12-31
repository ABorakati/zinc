//! Unified note editing session shared by the item pane and full-screen note tabs.
//!
//! One session type ([`NoteSession`]) owns loading, dirty tracking, debounced autosave,
//! flushing, trash checks, conflict-copy creation, external-change reloading, image
//! attachment resolution, and source-mode HTML/Markdown conversion — strictly on
//! `zn_richtext` (plus `zn_notes` for Markdown <-> HTML).
//!
//! Two cases are never written over:
//! - a note saved by a newer Zotero (`data-schema-version` above the editor's own) opens
//!   read-only so unknown content is never overwritten;
//! - a note changed elsewhere (sync, a plugin, or the other view) since it was opened: the
//!   edits are saved as a separate copy next to it and the session retargets to that copy,
//!   so both versions are kept and later autosaves write to the one copy instead of creating
//!   duplicates.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, AppContext, AsyncApp, ClipboardItem, Context, Entity, Focusable, Subscription,
    WeakEntity, Window,
};
use serde_json::{Map, Value};
use zn_richtext::html::{NoteMeta, citation_label, parse_note, serialize_note};
use zn_richtext::model::{Block, BlockKind, Document, InlineKind};
use zn_ui_richtext::{ImageResolver, RichTextEditor, RichTextEvent};
use zn_ui_state::{ActiveTab, AppState, ToastKind};
use zn_ui_theme::{ZnTextInput, hot_call};

use crate::note_toolbar::cited_item_key;
use crate::util::open_external_url_in_app;

/// How long after the last edit a note is auto-saved (shared by the item pane and note tabs).
pub(crate) const NOTE_SAVE_DEBOUNCE: Duration = Duration::from_millis(800);

/// Largest attachment file the rich editor loads as an inline image.
#[cfg(not(target_arch = "wasm32"))]
const MAX_NOTE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// What happened when the session's pending edits were written.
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

/// Detailed outcome of [`NoteSession::flush`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoteFlush {
    Nothing,
    Saved {
        key: String,
        before_html: String,
        after_html: String,
        from_source: bool,
    },
    SavedAsCopy {
        original_key: String,
        copy_key: String,
        html: String,
    },
    Gone,
    Failed(String),
}

impl NoteFlush {
    pub(crate) fn outcome(&self) -> NoteSaveOutcome {
        match self {
            Self::Nothing | Self::Gone => NoteSaveOutcome::Nothing,
            Self::Saved { .. } => NoteSaveOutcome::Saved,
            Self::SavedAsCopy { .. } => NoteSaveOutcome::SavedAsCopy,
            Self::Failed(_) => NoteSaveOutcome::Failed,
        }
    }
}

/// Parsed fields of a Zotero PDF annotation highlight/underline in a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedAnnotation {
    pub text: String,
    pub color: Option<String>,
    pub page_label: Option<String>,
    pub attachment_key: Option<String>,
    pub page_index: Option<usize>,
}

/// The result of writing serialized HTML to the library.
enum NoteWrite {
    Unchanged(String),
    Saved(String),
    Copied { key: String, html: String },
    Gone,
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

/// The note as `zn_richtext` saves it, or `None` when it cannot parse it.
pub(crate) fn normalized_note(html: &str) -> Option<String> {
    let (doc, meta) = parse_note(html).ok()?;
    Some(serialize_note(&doc, &meta))
}

/// True for a note written by a newer Zotero note editor, which saving here could cut down.
pub(crate) fn is_newer_note(html: &str) -> bool {
    parse_note(html).is_ok_and(|(_, meta)| meta.is_newer_than_editor())
}

fn looks_like_block_html(source: &str) -> bool {
    [
        "<div",
        "<p>",
        "<p ",
        "<h1",
        "<h2",
        "<h3",
        "<h4",
        "<h5",
        "<h6",
        "<ul",
        "<ol",
        "<table",
        "<blockquote",
        "<pre",
        "<hr",
    ]
    .iter()
    .any(|tag| {
        source
            .get(..tag.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(tag))
    })
}

/// What a source box shows for a stored note: Markdown when converting that back through
/// `zn_notes::markdown_to_html` and `zn_richtext` gives the exact same normalized note,
/// otherwise the note's own HTML. The boolean flag is `true` when the returned string is HTML.
pub fn note_editable_source(html: &str) -> (String, bool) {
    let markdown = zn_notes::html_to_markdown(html);
    let back = zn_notes::markdown_to_html(&markdown);
    match (normalized_note(html), normalized_note(&back)) {
        (Some(stored), Some(converted)) if stored == converted => (markdown, false),
        _ => (html.trim().to_owned(), true),
    }
}

/// True when Markdown cannot carry everything in the note (images, citations, annotations,
/// colours, RTL attributes, and so on).
pub fn is_rich_zotero_html(html: &str) -> bool {
    note_editable_source(html).1
}

/// The HTML to store for what a source box holds. HTML goes through `zn_richtext`'s reader and
/// writer (preserving images, citations, annotations, and list nesting); Markdown goes through
/// `zn_notes::markdown_to_html` and is normalized by `zn_richtext`.
pub fn note_html_from_source(source: &str, is_html: bool) -> String {
    let source = source.trim();
    if source.is_empty() {
        return String::new();
    }
    if is_html || looks_like_block_html(source) {
        normalized_note(source).unwrap_or_else(|| source.to_owned())
    } else {
        let raw = zn_notes::markdown_to_html(source);
        normalized_note(&raw).unwrap_or(raw)
    }
}

/// Parse annotation metadata (`color`, `pageLabel`, `attachmentKey`/`attachmentURI`,
/// `position.pageIndex`) from a `zn_richtext` annotation's `attrs` JSON.
pub(crate) fn parse_annotation_attrs(attrs: &Value, text: String) -> ParsedAnnotation {
    let ann = attrs.get("annotation").unwrap_or(attrs);
    let color = ann.get("color").and_then(Value::as_str).map(str::to_owned);
    let page_label = ann
        .get("pageLabel")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let attachment_key = ann
        .get("attachmentKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            ann.get("attachmentURI")
                .and_then(Value::as_str)
                .and_then(item_key_from_zotero_uri)
        });
    let page_index = ann
        .get("position")
        .and_then(|p| p.get("pageIndex"))
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    ParsedAnnotation {
        text,
        color,
        page_label,
        attachment_key,
        page_index,
    }
}

fn item_key_from_zotero_uri(uri: &str) -> Option<String> {
    let (_, tail) = uri.rsplit_once("/items/")?;
    let key: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    (!key.is_empty()).then_some(key)
}

/// Collect every PDF annotation highlight/underline backlink in a `zn_richtext` document,
/// coalescing contiguous runs that belong to the same annotation node.
pub(crate) fn extract_annotation_backlinks(doc: &Document) -> Vec<ParsedAnnotation> {
    let mut out = Vec::new();
    doc.for_each_block(|block| {
        let mut current: Option<(u32, Value, String)> = None;
        for (range, marks) in block.text.spans() {
            let chunk = &block.text.text[range];
            if let Some(ann) = &marks.annotation {
                match &mut current {
                    Some((id, _, text)) if *id == ann.id => text.push_str(chunk),
                    _ => {
                        if let Some((_, attrs, text)) = current.take() {
                            out.push(parse_annotation_attrs(&attrs, text));
                        }
                        current = Some((ann.id, (*ann.attrs).clone(), chunk.to_owned()));
                    }
                }
            } else if let Some((_, attrs, text)) = current.take() {
                out.push(parse_annotation_attrs(&attrs, text));
            }
        }
        if let Some((_, attrs, text)) = current.take() {
            out.push(parse_annotation_attrs(&attrs, text));
        }
    });
    out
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

/// Attachment keys of the images that need a file: those with an `attachmentKey` and no `data:`
/// source (a `data:` source is shown as is). Table cells included, each key once.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn image_attachment_keys(doc: &Document) -> Vec<String> {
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

/// An image resolver over known attachment files: a key without a file, an unreadable file and
/// one larger than `cap` bytes all resolve to nothing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn files_resolver(files: HashMap<String, PathBuf>, cap: u64) -> ImageResolver {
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

/// Build an attachment image resolver for `doc` by looking up only the attachment keys it names.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build_image_resolver(
    doc: &Document,
    cx: &App,
    mut lookup_path: impl FnMut(&str, &App) -> Option<String>,
) -> Option<ImageResolver> {
    let files: HashMap<String, PathBuf> = image_attachment_keys(doc)
        .into_iter()
        .filter_map(|key| {
            lookup_path(&key, cx)
                .filter(|p| !p.is_empty())
                .map(|p| (key, PathBuf::from(p)))
        })
        .collect();
    (!files.is_empty()).then(|| files_resolver(files, MAX_NOTE_IMAGE_BYTES))
}

/// The browser has no local files, so attachment-backed images stay unresolved.
#[cfg(target_arch = "wasm32")]
pub(crate) fn build_image_resolver(
    _doc: &Document,
    _cx: &App,
    _lookup_path: impl FnMut(&str, &App) -> Option<String>,
) -> Option<ImageResolver> {
    None
}

/// Open a link from a note: one to an item in this window, any other in the browser.
pub(crate) fn open_note_link(state: &Entity<AppState>, url: &str, cx: &mut App) {
    if let Some(link) = zn_ui_state::backend::zinc_link::as_zinc_link(url) {
        state.update(cx, |s, cx| s.open_zinc_link(&link, cx));
        return;
    }
    match open_external_url_in_app(url, cx) {
        Ok(()) => {}
        Err(err) => state.update(cx, |s, cx| {
            s.toast(
                zn_ui_theme::tr(zn_i18n::MsgId::NoteErrOpenLink),
                Some(err),
                ToastKind::Error,
                cx,
            );
        }),
    }
}

/// Select the cited item in the library when a citation chip is clicked (optionally returning to
/// the Library tab and optionally copying fallback text when no linked item exists).
pub(crate) fn open_cited_item(
    state: &Entity<AppState>,
    attrs: &Value,
    fallback_copy_text: Option<&str>,
    switch_to_library_tab: bool,
    cx: &mut App,
) {
    if let Some(key) = cited_item_key(attrs) {
        let exists = zn_db::db::items::get_item_detail(state.read(cx).db(), &key)
            .ok()
            .flatten()
            .is_some();
        if exists {
            state.update(cx, |s, cx| {
                if switch_to_library_tab {
                    s.active_tab = ActiveTab::Library;
                }
                let index = s.items.iter().position(|i| i.key == key).unwrap_or(0);
                s.select_item(key, index, false, false, cx);
            });
            return;
        }
        if fallback_copy_text.is_none() {
            state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteErrCitedMissing),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
    } else if fallback_copy_text.is_none() {
        state.update(cx, |s, cx| {
            s.toast(
                zn_ui_theme::tr(zn_i18n::MsgId::NoteErrCitationNoItem),
                None,
                ToastKind::Info,
                cx,
            );
        });
        return;
    }

    if let Some(text) = fallback_copy_text {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }
}

/// Open the linked PDF attachment for a note annotation backlink.
pub(crate) fn open_annotation_backlink(
    state: &Entity<AppState>,
    parent_key: &str,
    attachment_key: Option<&str>,
    page_index: Option<usize>,
    cx: &mut App,
) {
    state.update(cx, |st, cx| {
        let resolved_att = attachment_key.map(str::to_owned).or_else(|| {
            zn_db::db::items::get_item_detail(st.db(), parent_key)
                .ok()
                .flatten()
                .and_then(|d| {
                    d.children
                        .iter()
                        .find(|c| {
                            c.item_type == "attachment"
                                && c.link_mode.as_deref() != Some("linked_url")
                        })
                        .map(|c| c.key.clone())
                })
        });
        let tab_title = zn_db::db::items::get_item_detail(st.db(), parent_key)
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
            .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePdfReader).to_string());

        if let Some(ak) = resolved_att {
            if let Some(page) = page_index {
                st.pending_reader_jump = Some((parent_key.to_owned(), page, None));
            }
            st.open_attachment_tab(&ak, &tab_title, parent_key, cx);
        } else {
            st.toast(
                zn_ui_theme::tr(zn_i18n::MsgId::NoteErrNoLinkedPdf),
                None,
                ToastKind::Info,
                cx,
            );
        }
    });
}

pub(crate) fn report_unsaved<T: 'static>(
    state: &Entity<AppState>,
    reason: &str,
    closing: bool,
    cx: &mut Context<T>,
) {
    let detail = if closing {
        zn_ui_theme::tf(
            zn_i18n::MsgId::NoteSaveLostDetail,
            &[("reason", zn_i18n::Arg::Text(reason))],
        )
        .to_string()
    } else {
        zn_ui_theme::tf(
            zn_i18n::MsgId::NoteSaveStillInEditor,
            &[("reason", zn_i18n::Arg::Text(reason))],
        )
        .to_string()
    };
    state.update(cx, |s, cx| {
        s.toast(
            zn_ui_theme::tr(zn_i18n::MsgId::NoteSaveErrTitle),
            Some(detail),
            ToastKind::Error,
            cx,
        );
    });
}

fn write_note<T: 'static>(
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
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteChangedElsewhere),
                        Some(zn_ui_theme::tr(zn_i18n::MsgId::NoteChangedElsewhereDesc).to_string()),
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

/// One note editing session used by both `ItemPaneView` and `NoteTabView`.
#[derive(Default)]
pub(crate) struct NoteSession {
    pub editor: Option<Entity<RichTextEditor>>,
    pub editor_sub: Option<Subscription>,
    /// The note this session currently holds.
    pub note_key: Option<String>,
    /// Zotero's root `<div data-schema-version data-citation-items>` wrapper metadata.
    pub meta: Option<NoteMeta>,
    /// The stored note HTML the session's content came from (or was last saved as).
    pub loaded_html: String,
    /// Last selection state reported by `editor` (drives formatting toolbar pressed states).
    pub sel: Value,
    pub dirty: bool,
    /// `true` when the latest unsaved edits live in the host's source box rather than `editor`.
    pub dirty_from_source: bool,
    /// `true` when the host's source box holds raw Zotero HTML rather than Markdown.
    pub source_is_html: bool,
    /// The source box text as loaded (or last saved), so direct `set_text` edits are detected.
    pub source_loaded_text: String,
    /// Last write error (cleared on the next edit or successful save).
    pub save_error: Option<String>,
    /// Bumped on every edit; a pending debounce timer only saves if no newer edit arrived.
    pub save_gen: u64,
    /// True when the note was deleted or moved to the Trash.
    pub missing: bool,
    /// Note key that `zn_richtext::html::parse_note` could not read (falls back to source).
    pub parse_failed: Option<String>,
    /// The parse failure happened in View, so the "Opened as text" notice is owed in Edit.
    pub failed_notice_due: bool,
    /// The note was saved by a newer Zotero schema and must stay read-only.
    pub newer_schema: bool,
    /// The read-only notice for a newer-schema note is still owed when Edit starts.
    pub newer_notice_due: bool,
    /// Link input finished without a window: `Some(true)` apply, `Some(false)` cancel.
    pub pending_link: Option<bool>,
    /// Ctrl/Cmd+K inside the editor: open the link field on the next render.
    pub pending_link_open: bool,
    /// Tests only: treat the next note as unreadable (`parse_note` accepts every real input).
    #[cfg(any(test, feature = "test-support"))]
    pub force_parse_error: bool,
}

impl NoteSession {
    pub(crate) fn has_rich_editor_for(&self, note_key: &str) -> bool {
        self.editor.is_some() && self.note_key.as_deref() == Some(note_key)
    }

    pub(crate) fn is_parse_failed_for(&self, note_key: &str) -> bool {
        self.parse_failed.as_deref() == Some(note_key)
    }

    /// True when the source box holds text typed for `note_key` that has not yet been written.
    pub(crate) fn has_unsaved_source_for(
        &self,
        note_key: &str,
        source_input: &Entity<ZnTextInput>,
        cx: &App,
    ) -> bool {
        self.editor.is_none()
            && self.note_key.as_deref() == Some(note_key)
            && source_input.read(cx).text() != self.source_loaded_text
    }

    /// Parse `html` via `zn_richtext::html::parse_note` and load it into the rich editor.
    /// When `reuse_editor` is true and an editor already exists, replaces its document in place;
    /// otherwise creates a fresh [`RichTextEditor`] and subscribes `on_event`.
    ///
    /// Returns `true` on success, `false` when `parse_note` failed (the caller should fall back
    /// to source editing).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_rich<V: 'static>(
        &mut self,
        key: String,
        html: String,
        read_only_requested: bool,
        focus_if_writable: bool,
        reuse_editor: bool,
        resolve_attachment: impl FnMut(&str, &App) -> Option<String>,
        on_event: impl Fn(&mut V, &Entity<RichTextEditor>, &RichTextEvent, &mut Window, &mut Context<V>)
            + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> bool {
        let parsed = parse_note(&html);
        #[cfg(any(test, feature = "test-support"))]
        let parsed = if self.force_parse_error {
            Err(zn_richtext::pm::Error("forced for tests".to_owned()))
        } else {
            parsed
        };

        match parsed {
            Ok((doc, meta)) => {
                let newer = meta.is_newer_than_editor();
                let labels = citation_labels(&doc, &meta);
                let image_resolver = build_image_resolver(&doc, cx, resolve_attachment);
                let read_only = read_only_requested || newer;
                let placeholder = if read_only {
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteEmptySentence)
                } else {
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteStartWriting)
                };

                let editor = if reuse_editor {
                    if let Some(existing) = self.editor.clone() {
                        existing.update(cx, |ed, cx| {
                            ed.set_document(doc, cx);
                            ed.set_citation_labels(labels, cx);
                            ed.set_image_resolver(image_resolver, cx);
                            ed.set_read_only(read_only, cx);
                            ed.set_placeholder(placeholder, cx);
                        });
                        existing
                    } else {
                        self.create_editor(
                            doc,
                            labels,
                            image_resolver,
                            read_only,
                            placeholder,
                            on_event,
                            window,
                            cx,
                        )
                    }
                } else {
                    self.create_editor(
                        doc,
                        labels,
                        image_resolver,
                        read_only,
                        placeholder,
                        on_event,
                        window,
                        cx,
                    )
                };

                self.sel = editor.read(cx).selection_state();
                self.meta = Some(meta);
                self.note_key = Some(key);
                self.loaded_html = html;
                self.dirty = false;
                self.dirty_from_source = false;
                self.save_error = None;
                self.missing = false;
                self.newer_schema = newer;
                self.newer_notice_due = newer;
                self.parse_failed = None;
                self.failed_notice_due = false;
                let fh = editor.focus_handle(cx);
                self.editor = Some(editor);
                if focus_if_writable && !read_only {
                    window.focus(&fh, cx);
                }
                true
            }
            Err(_) => {
                self.parse_failed = Some(key.clone());
                self.note_key = Some(key);
                self.loaded_html = html;
                self.editor = None;
                self.editor_sub = None;
                self.meta = None;
                self.sel = Value::Null;
                self.dirty = false;
                self.dirty_from_source = false;
                self.newer_schema = false;
                self.newer_notice_due = false;
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_editor<V: 'static>(
        &mut self,
        doc: Document,
        labels: HashMap<String, String>,
        image_resolver: Option<ImageResolver>,
        read_only: bool,
        placeholder: impl Into<gpui::SharedString>,
        on_event: impl Fn(&mut V, &Entity<RichTextEditor>, &RichTextEvent, &mut Window, &mut Context<V>)
            + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Entity<RichTextEditor> {
        let placeholder = placeholder.into();
        let editor = cx.new(|cx| {
            let mut ed = RichTextEditor::new(doc, window, cx);
            ed.set_placeholder(placeholder, cx);
            ed.set_citation_labels(labels, cx);
            ed.set_image_resolver(image_resolver, cx);
            ed.set_read_only(read_only, cx);
            ed
        });
        let sub = cx.subscribe_in(
            &editor,
            window,
            move |this, editor, event: &RichTextEvent, window, cx| {
                hot_call(|| on_event(this, editor, event, window, cx))
            },
        );
        self.editor_sub = Some(sub);
        editor
    }

    /// Load a note into source editing mode (plain Markdown when lossless, else Zotero HTML).
    pub(crate) fn load_source<V: 'static>(
        &mut self,
        key: String,
        stored_html: String,
        source_input: &Entity<ZnTextInput>,
        cx: &mut Context<V>,
    ) {
        let (text, is_html) = note_editable_source(&stored_html);
        source_input.update(cx, |inp, cx| {
            inp.set_text(text.clone(), cx);
        });
        self.editor = None;
        self.editor_sub = None;
        self.meta = None;
        self.sel = Value::Null;
        self.note_key = Some(key);
        self.newer_schema = is_newer_note(&stored_html);
        self.loaded_html = stored_html;
        self.source_loaded_text = text;
        self.source_is_html = is_html;
        self.dirty = false;
        self.dirty_from_source = false;
        self.save_error = None;
        self.missing = false;
    }

    /// Refill `source_input` from `self.loaded_html` without replacing `editor` or `meta`.
    pub(crate) fn sync_source_input<V: 'static>(
        &mut self,
        source_input: &Entity<ZnTextInput>,
        cx: &mut Context<V>,
    ) {
        let (text, is_html) = note_editable_source(&self.loaded_html);
        self.source_is_html = is_html;
        self.source_loaded_text = text.clone();
        source_input.update(cx, |inp, cx| {
            // A save while somebody types changes nothing here, and keeps the cursor.
            if inp.text() != text {
                inp.set_text(text, cx);
            }
        });
    }

    /// Switch the rich editor's read-only flag (still enforcing `newer_schema`). Returns `true`
    /// when the editor's read-only state actually changed.
    pub(crate) fn set_read_only<V: 'static>(
        &self,
        read_only_requested: bool,
        focus_if_writable: bool,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> bool {
        let Some(editor) = self.editor.clone() else {
            return false;
        };
        let read_only = read_only_requested || self.newer_schema;
        if editor.read(cx).read_only == read_only {
            return false;
        }
        let placeholder = if read_only {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteEmptySentence)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::NoteStartWriting)
        };
        editor.update(cx, |ed, cx| {
            ed.set_read_only(read_only, cx);
            ed.set_placeholder(placeholder, cx);
        });
        if !read_only && focus_if_writable {
            let fh = editor.focus_handle(cx);
            window.focus(&fh, cx);
        }
        true
    }

    /// Show any deferred read-only / parse-fallback toasts once Edit mode begins.
    pub(crate) fn flush_edit_notices<V: 'static>(
        &mut self,
        state: &Entity<AppState>,
        editing: bool,
        want_key: Option<&str>,
        cx: &mut Context<V>,
    ) {
        if !editing {
            return;
        }
        if self.newer_notice_due && self.newer_schema && want_key == self.note_key.as_deref() {
            self.newer_notice_due = false;
            state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteViewOnly),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::NoteViewOnlyNewerDesc).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
        if self.failed_notice_due && self.parse_failed.is_some() {
            self.failed_notice_due = false;
            state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::NoteToastOpenedAsText),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::NoteToastRichCannotShow).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
    }

    pub(crate) fn mark_editor_dirty(&mut self) -> u64 {
        self.dirty = true;
        self.dirty_from_source = false;
        self.save_error = None;
        self.save_gen = self.save_gen.wrapping_add(1);
        self.save_gen
    }

    pub(crate) fn mark_source_dirty(&mut self) -> u64 {
        self.dirty = true;
        self.dirty_from_source = true;
        self.save_error = None;
        self.save_gen = self.save_gen.wrapping_add(1);
        self.save_gen
    }

    /// Schedule a debounced autosave on the shared [`NOTE_SAVE_DEBOUNCE`] delay.
    pub(crate) fn schedule_autosave<V: 'static>(
        &self,
        cx: &mut Context<V>,
        on_fire: fn(&mut V, u64, &mut Context<V>),
    ) {
        let generation = self.save_gen;
        cx.spawn(async move |this: WeakEntity<V>, cx: &mut AsyncApp| {
            cx.background_executor().timer(NOTE_SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| on_fire(view, generation, cx));
        })
        .detach();
    }

    /// Run an editor command from a toolbar and hand focus back to the editor.
    pub(crate) fn run_command<V: 'static>(
        &mut self,
        name: &str,
        args: &Value,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        editor.update(cx, |ed, cx| {
            ed.run_command(name, args, window, cx);
        });
        self.sel = editor.read(cx).selection_state();
        let fh = editor.focus_handle(cx);
        window.focus(&fh, cx);
    }

    /// Write pending edits (from either the rich editor or the source box) to the library.
    /// Handles trash checks, unchanged detection, conflict copies, and error reporting in one place.
    pub(crate) fn flush<V: 'static>(
        &mut self,
        state: &Entity<AppState>,
        source_input: Option<&Entity<ZnTextInput>>,
        closing: bool,
        cx: &mut Context<V>,
    ) -> NoteFlush {
        if self.missing {
            return NoteFlush::Nothing;
        }
        let Some(key) = self.note_key.clone() else {
            return NoteFlush::Nothing;
        };

        let from_source = self.dirty_from_source || self.editor.is_none();
        let (html, source_snapshot) = if from_source {
            let Some(input) = source_input else {
                return NoteFlush::Nothing;
            };
            let text = input.read(cx).text().to_owned();
            if !self.dirty && text == self.source_loaded_text {
                return NoteFlush::Nothing;
            }
            if self.newer_schema {
                let reason = zn_i18n::t(zn_i18n::MsgId::ItemPaneNoteNewerZoteroSchema);
                report_unsaved(state, reason.as_str(), closing, cx);
                self.save_error = Some(reason.to_string());
                return NoteFlush::Failed(reason.to_string());
            }
            let html = note_html_from_source(&text, self.source_is_html);
            (html, Some(text))
        } else {
            if !self.dirty || self.newer_schema {
                return NoteFlush::Nothing;
            }
            let (Some(editor), Some(meta)) = (self.editor.as_ref(), self.meta.as_ref()) else {
                return NoteFlush::Nothing;
            };
            (serialize_note(editor.read(cx).document(), meta), None)
        };

        match write_note(state, &key, &self.loaded_html, html, closing, cx) {
            NoteWrite::Unchanged(stored) => {
                self.dirty = false;
                self.dirty_from_source = false;
                self.save_error = None;
                self.loaded_html = stored;
                if let Some(text) = source_snapshot {
                    self.source_loaded_text = text;
                }
                NoteFlush::Nothing
            }
            NoteWrite::Saved(stored) => {
                let before_html = std::mem::replace(&mut self.loaded_html, stored.clone());
                self.dirty = false;
                self.dirty_from_source = false;
                self.save_error = None;
                if let Some(text) = source_snapshot {
                    self.source_loaded_text = text;
                }
                NoteFlush::Saved {
                    key,
                    before_html,
                    after_html: stored,
                    from_source,
                }
            }
            NoteWrite::Copied { key: copy_key, html } => {
                self.note_key = Some(copy_key.clone());
                self.loaded_html = html.clone();
                self.dirty = false;
                self.dirty_from_source = false;
                self.save_error = None;
                if let Some(text) = source_snapshot {
                    self.source_loaded_text = text;
                }
                NoteFlush::SavedAsCopy {
                    original_key: key,
                    copy_key,
                    html,
                }
            }
            NoteWrite::Gone => {
                self.dirty = false;
                self.dirty_from_source = false;
                self.missing = true;
                NoteFlush::Gone
            }
            NoteWrite::Failed(reason) => {
                self.save_error = Some(reason.clone());
                NoteFlush::Failed(reason)
            }
        }
    }

    /// Release the active note state (keeping `parse_failed` and test-only `force_parse_error`
    /// intact so a failed parse does not retry on every frame).
    pub(crate) fn clear(&mut self) {
        self.editor = None;
        self.editor_sub = None;
        self.note_key = None;
        self.meta = None;
        self.loaded_html.clear();
        self.sel = Value::Null;
        self.dirty = false;
        self.dirty_from_source = false;
        self.source_is_html = false;
        self.source_loaded_text.clear();
        self.save_error = None;
        self.missing = false;
        self.newer_schema = false;
        self.newer_notice_due = false;
        self.pending_link = None;
        self.pending_link_open = false;
    }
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
    fn empty_note_parses_and_converts_cleanly() {
        let (doc, meta) = parse_note("").expect("parse empty");
        assert_eq!(serialize_note(&doc, &meta), "");
        assert_eq!(note_editable_source(""), (String::new(), false));
        assert_eq!(note_html_from_source("", false), "");
    }

    #[test]
    fn editing_note_html_keeps_images_citations_and_list_nesting() {
        let item = "http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Fk%2Fitems%2FAAAA1111";
        let items = format!(
            "%5B%7B%22uris%22%3A%5B%22{item}%22%5D%2C%22itemData%22%3A%7B%22title%22%3A%22Book%22%7D%7D%5D"
        );
        let citation = format!(
            "%7B%22citationItems%22%3A%5B%7B%22uris%22%3A%5B%22{item}%22%5D%7D%5D%2C%22properties%22%3A%7B%7D%7D"
        );
        let html = format!(
            "<div data-citation-items=\"{items}\" data-schema-version=\"9\">\
             <p><img alt=\"Fig\" width=\"300\" height=\"200\" data-attachment-key=\"IMGKEY01\"></p>\
             <p>One <span class=\"citation\" data-citation=\"{citation}\">(Book)</span></p>\
             <ul><li><p>outer</p><ul><li>inner</li></ul></li></ul></div>"
        );
        let (source, is_html) = note_editable_source(&html);
        assert!(is_html, "Markdown cannot hold this note: {source}");

        let saved = note_html_from_source(&source.replace("One", "Two"), is_html);
        for kept in [
            "Two",
            "data-attachment-key=\"IMGKEY01\"",
            "width=\"300\"",
            "height=\"200\"",
            "data-citation-items=",
            "data-citation=",
        ] {
            assert!(saved.contains(kept), "{kept} missing: {saved}");
        }
        assert_eq!(saved.matches("<ul>").count(), 2, "{saved}");
    }

    #[test]
    fn only_notes_markdown_can_hold_are_edited_as_markdown() {
        let plain = "<div data-schema-version=\"9\"><p>Plain <strong>bold</strong></p></div>";
        assert!(!note_editable_source(plain).1);
        assert!(!note_editable_source("").1);
        let image =
            "<div data-schema-version=\"9\"><p><img data-attachment-key=\"IMGKEY01\"></p></div>";
        assert!(note_editable_source(image).1);
        let rtl = "<div data-schema-version=\"9\"><p dir=\"rtl\">مرحبا</p></div>";
        assert!(note_editable_source(rtl).1);
        let colored = "<div data-schema-version=\"9\"><p><span style=\"color: #2b5fa8\">hi</span></p></div>";
        assert!(note_editable_source(colored).1);
    }

    #[test]
    fn markdown_source_round_trips_nested_lists_through_zn_richtext() {
        let nested =
            "<div data-schema-version=\"9\"><ul><li><p>a</p><ul><li>b</li></ul></li></ul></div>";
        let (src, is_html) = note_editable_source(nested);
        let saved = note_html_from_source(&src, is_html);
        assert_eq!(normalized_note(&saved), normalized_note(nested));
        assert_eq!(saved.matches("<ul>").count(), 2, "{saved}");
    }

    #[test]
    fn extract_annotation_backlinks_reads_zn_richtext_document() {
        let html = r#"<div data-schema-version="10"><p><span class="highlight" data-annotation="%7B%22attachmentURI%22%3A%22http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Fsynth001%2Fitems%2FATTA0001%22%2C%22pageLabel%22%3A%224%22%2C%22position%22%3A%7B%22pageIndex%22%3A3%7D%2C%22color%22%3A%22%23ffd400%22%7D">&quot;Key <strong>finding</strong>&quot;</span></p></div>"#;
        let (doc, _) = parse_note(html).expect("parse");
        let links = extract_annotation_backlinks(&doc);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, "\"Key finding\"");
        assert_eq!(links[0].color.as_deref(), Some("#ffd400"));
        assert_eq!(links[0].page_label.as_deref(), Some("4"));
        assert_eq!(links[0].attachment_key.as_deref(), Some("ATTA0001"));
        assert_eq!(links[0].page_index, Some(3));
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
        let dir =
            std::env::temp_dir().join(format!("zn-note-image-resolver-{}", std::process::id()));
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod session_tests {
    use gpui::{Entity, IntoElement, Render, TestAppContext, Window, div};
    use serde_json::json;
    use zn_db::db::items::{CreateItemOptions, create_item, patch_item};
    use zn_ui_state::AppState;
    use zn_ui_theme::ZnTextInput;

    use super::*;

    struct Host {
        state: Entity<AppState>,
        input: Entity<ZnTextInput>,
        session: NoteSession,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn make_note(state: &Entity<AppState>, cx: &mut TestAppContext, html: &str) -> String {
        state.update(cx, |st, _| {
            let data = json!({"itemType": "note", "note": html});
            create_item(
                st.db(),
                data.as_object().expect("note data"),
                Some(st.library_id),
                CreateItemOptions::default(),
            )
            .expect("create note")
            .data["key"]
                .as_str()
                .expect("key")
                .to_owned()
        })
    }

    #[gpui::test]
    fn unified_session_saves_detects_conflict_and_keeps_one_copy(cx: &mut TestAppContext) {
        let wrap = |t: &str| format!("<div data-schema-version=\"9\"><p>{t}</p></div>");
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let key = make_note(&state, cx, &wrap("initial"));

        let st = state.clone();
        let k = key.clone();
        let (host, vcx) = cx.add_window_view(move |_window, cx| {
            let input = cx.new(|cx| ZnTextInput::new("", cx));
            let mut session = NoteSession::default();
            let html = stored_note_html(st.read(cx), &k).expect("stored");
            session.load_source(k, html, &input, cx);
            Host {
                state: st,
                input,
                session,
            }
        });

        // Clean flush writes nothing.
        let clean = host.update(vcx, |h, cx| h.session.flush(&h.state, Some(&h.input), false, cx));
        assert_eq!(clean, NoteFlush::Nothing);

        // External edit triggers one conflict copy, retargets session, and a second edit updates
        // that same copy instead of creating another duplicate.
        state.update(vcx, |st, _| {
            let mut patch = Map::new();
            patch.insert("note".to_owned(), json!(wrap("remote edit")));
            patch_item(st.db(), &key, &patch).expect("patch");
        });

        let first = host.update(vcx, |h, cx| {
            h.input.update(cx, |inp, cx| inp.set_text("local edit 1", cx));
            h.session.mark_source_dirty();
            h.session.flush(&h.state, Some(&h.input), false, cx)
        });
        let copy_key = match first {
            NoteFlush::SavedAsCopy {
                original_key,
                copy_key,
                ..
            } => {
                assert_eq!(original_key, key);
                assert_ne!(copy_key, key);
                copy_key
            }
            other => panic!("expected SavedAsCopy, got {other:?}"),
        };

        let second = host.update(vcx, |h, cx| {
            h.input.update(cx, |inp, cx| inp.set_text("local edit 2", cx));
            h.session.mark_source_dirty();
            h.session.flush(&h.state, Some(&h.input), false, cx)
        });
        match second {
            NoteFlush::Saved { key: saved_key, .. } => assert_eq!(saved_key, copy_key),
            other => panic!("expected Saved into copy, got {other:?}"),
        }

        vcx.read(|cx| {
            let st = state.read(cx);
            assert!(stored_note_html(st, &key).expect("orig").contains("remote edit"));
            assert!(stored_note_html(st, &copy_key).expect("copy").contains("local edit 2"));
        });
    }

    #[gpui::test]
    fn unified_session_skips_save_when_note_was_trashed(cx: &mut TestAppContext) {
        let html = "<div data-schema-version=\"9\"><p>before trash</p></div>";
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let key = make_note(&state, cx, html);

        let st = state.clone();
        let k = key.clone();
        let (host, vcx) = cx.add_window_view(move |_window, cx| {
            let input = cx.new(|cx| ZnTextInput::new("", cx));
            let mut session = NoteSession::default();
            session.load_source(k, html.to_owned(), &input, cx);
            Host {
                state: st,
                input,
                session,
            }
        });

        state.update(vcx, |st, cx| {
            st.set_items_deleted(std::slice::from_ref(&key), true, cx);
        });

        let flush = host.update(vcx, |h, cx| {
            h.input.update(cx, |inp, cx| inp.set_text("after trash", cx));
            h.session.mark_source_dirty();
            h.session.flush(&h.state, Some(&h.input), false, cx)
        });
        assert_eq!(flush, NoteFlush::Gone);
        assert!(vcx.read(|cx| {
            let h = host.read(cx);
            h.session.missing && !h.session.dirty
        }));
    }

    #[gpui::test]
    fn unified_session_blocks_newer_schema_source_edits(cx: &mut TestAppContext) {
        let newer = format!(
            "<div data-schema-version=\"{}\"><p>future</p></div>",
            zn_richtext::html::SCHEMA_VERSION + 1
        );
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let key = make_note(&state, cx, &newer);

        let st = state.clone();
        let k = key.clone();
        let html = newer.clone();
        let (host, vcx) = cx.add_window_view(move |_window, cx| {
            let input = cx.new(|cx| ZnTextInput::new("", cx));
            let mut session = NoteSession::default();
            session.load_source(k, html, &input, cx);
            Host {
                state: st,
                input,
                session,
            }
        });

        let flush = host.update(vcx, |h, cx| {
            h.input.update(cx, |inp, cx| inp.set_text("overwrite attempt", cx));
            h.session.mark_source_dirty();
            h.session.flush(&h.state, Some(&h.input), false, cx)
        });
        assert!(matches!(flush, NoteFlush::Failed(_)));
        assert_eq!(
            vcx.read(|cx| stored_note_html(state.read(cx), &key)).as_deref(),
            Some(newer.as_str())
        );
    }
}
