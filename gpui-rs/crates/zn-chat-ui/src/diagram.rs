//! Mermaid diagrams in an answer.

use gpui::{AnyElement, App, SharedString};

/// Draws a finished ```mermaid block. `None` when it cannot be drawn: the caller then shows the
/// source as a code block.
pub fn diagram(id: SharedString, source: &str, cx: &App) -> Option<AnyElement> {
    let _ = (id, source, cx);
    None
}
