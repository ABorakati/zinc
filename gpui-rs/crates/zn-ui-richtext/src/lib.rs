//! `zn-ui-richtext`: the WYSIWYG note editor view for Zinc.
//!
//! A plain GPUI view, [`RichTextEditor`], over the `zn_richtext` document model:
//! formatting shows while typing, a toolbar drives it through
//! [`RichTextEditor::run_command`], and the host listens to [`RichTextEvent`]s.
//! It scrolls itself (caret reveal needs the scroll position), so give it a box
//! to fill and do not wrap it in a scroller.
//!
//! Ported from Quiet.md's editor view (MIT, (c) 2026 s1dashu) via the GPUIX
//! fork's `<richtext>` element. Stock GPUI lacks the fork's text patches, so:
//! rows of different heights are painted per row, sub/superscript is an overlay
//! line, and a forced paragraph direction is a mark in the shaped string (see
//! `text.rs`). Right-to-left decisions live in `bidi.rs`.

mod bidi;
mod color;
mod editor;
mod images;
mod keymap;
mod render;
mod table_ui;
mod text;
#[cfg(test)]
mod test_shaping;
#[cfg(test)]
mod tests;

use serde_json::Value;

pub use color::parse as parse_css_color;
pub use editor::{RichTextEditor, command_allowed};
pub use images::ImageResolver;
pub use keymap::{
    KEY_CONTEXT, bindings, ensure_bound as bind_richtext_keys, rebind as rebind_richtext_keys,
};
pub use zn_richtext;

/// Events the editor emits to its host.
#[derive(Clone, Debug, PartialEq)]
pub enum RichTextEvent {
    /// The document changed. The host debounces saving and reads `document()`.
    Changed,
    /// The selection or its formatting changed; the payload is `selection_state()`.
    SelectionChanged(Value),
    /// A link was opened (ctrl/cmd-click, or any click when read-only).
    LinkClicked(String),
    /// A citation chip was clicked; the payload is the citation node's attrs.
    CitationClicked(Value),
    /// Ctrl/Cmd-K: the host should show its link field.
    LinkRequested,
}
