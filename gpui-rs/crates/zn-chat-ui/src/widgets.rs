//! Interactive parts of an answer: paper cards, sortable tables, charts and choices.
//!
//! The assistant describes one as JSON in a ```zinc-ui block. Zinc draws it with its own controls.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{AnyElement, App, SharedString};

use crate::contract::{ChatSidebarEvent, CitationPreview, TrustedCitations};

/// What a widget may use of the chat around it.
#[derive(Clone)]
pub struct WidgetHost {
    /// The papers and notes a widget may name or open.
    pub trusted: Arc<TrustedCitations>,
    /// Zinc's own details of cited papers, by citation address. Never the assistant's words.
    pub previews: Arc<BTreeMap<String, CitationPreview>>,
    /// Tells the chat what the user did.
    pub emit: Arc<dyn Fn(ChatSidebarEvent, &mut App)>,
    /// Puts text in the message box for the user to send.
    pub reply: Arc<dyn Fn(String, &mut App)>,
}

/// Draws a finished ```zinc-ui block. `None` when it is not valid: the caller then shows the
/// source as a code block.
pub fn widget(
    id: SharedString,
    source: &str,
    host: &WidgetHost,
    cx: &App,
) -> Option<AnyElement> {
    let _ = (id, source, host, cx);
    None
}

/// What the widget reads as when it is copied.
pub fn plain_text(source: &str) -> Option<String> {
    let _ = source;
    None
}

/// The citation addresses a widget names, so that Zinc can look them up.
pub fn citations(source: &str) -> Vec<String> {
    let _ = source;
    Vec::new()
}

/// Tells the assistant how and when to write one. Goes into its first message.
pub const INSTRUCTIONS: &str = "";
