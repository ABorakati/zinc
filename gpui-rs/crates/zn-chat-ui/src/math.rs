//! LaTeX formulas in an answer.

use gpui::{AnyElement, App, Hsla, Pixels, SharedString};

/// A formula on its own line (`$$...$$`). `None` when it cannot be drawn: the caller then shows
/// the source.
pub fn display(id: SharedString, tex: &str, color: Hsla, cx: &App) -> Option<AnyElement> {
    let _ = (id, tex, color, cx);
    None
}

/// A formula inside a sentence (`$...$`), to place in a row of words of `text_size` whose lines
/// are `line_height` high, so that both stand on the same baseline.
pub fn inline(
    id: SharedString,
    tex: &str,
    text_size: Pixels,
    line_height: Pixels,
    color: Hsla,
    cx: &App,
) -> Option<AnyElement> {
    let _ = (id, tex, text_size, line_height, color, cx);
    None
}
