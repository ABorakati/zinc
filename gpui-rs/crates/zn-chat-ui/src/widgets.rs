//! Interactive parts of an answer: paper cards, sortable tables, charts and choices.
//!
//! The assistant describes one as JSON in a ```zinc-ui block. Zinc draws it with its own controls.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{AnyElement, App, IntoElement as _, SharedString};

use crate::contract::{ChatSidebarEvent, CitationPreview, TrustedCitations};

mod render;
mod schema;
mod state;
#[cfg(test)]
mod tests;

/// Maximum number of interactive widgets rendered in a single assistant message.
pub const MAX_WIDGETS_PER_MESSAGE: usize = 6;

/// What a widget may use of the chat around it.
#[derive(Clone)]
#[expect(
    clippy::type_complexity,
    reason = "outline signature for WidgetHost callbacks"
)]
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
pub fn widget(id: SharedString, source: &str, host: &WidgetHost, cx: &App) -> Option<AnyElement> {
    let _ = cx;
    let spec = schema::parse_widget(source)?;
    if let schema::WidgetSpec::Papers(ref papers) = spec
        && !render::has_any_trusted_paper(papers, host)
    {
        return None;
    }
    Some(render::WidgetView::new(id, spec, host.clone()).into_any_element())
}

/// What the widget reads as when it is copied.
pub fn plain_text(source: &str) -> Option<String> {
    let spec = schema::parse_widget(source)?;
    Some(schema::to_plain_text(&spec))
}

/// The citation addresses a widget names, so that Zinc can look them up.
pub fn citations(source: &str) -> Vec<String> {
    let Some(spec) = schema::parse_widget(source) else {
        return Vec::new();
    };
    schema::collect_citations(&spec)
}

/// Tells the assistant how and when to write one. Goes into its first message.
pub const INSTRUCTIONS: &str = r#"Write plain Markdown by default. Only add a diagram, formula, or interactive view when it is clearly better than prose or a simple list.
- Diagrams: fenced ```mermaid blocks are drawn automatically.
- Math: inline $...$ and display $$...$$ LaTeX are typeset automatically.
- Interactive views: fenced ```zinc-ui blocks of JSON with one of four types (no extra fields, URLs, or images):

1. Paper cards (Zinc fills title, authors and year from the key):
```zinc-ui
{"type":"papers","title":"Key papers","items":[{"key":"ABCD1234","note":"Main cohort"},{"cite":"cite:EFGH5678#p=3","note":"Follow-up"}]}
```
2. Sortable table (cells may include [label](cite:KEY#loc)):
```zinc-ui
{"type":"table","title":"Results","columns":["Model","Score","Source"],"rows":[["Base",27.3,"[Table 1](cite:ABCD1234#tbl=1)"],["Large",28.4,"[p. 4](cite:EFGH5678#p=4)"]]}
```
3. Chart (kind: bar, line, pie, or scatter):
```zinc-ui
{"type":"chart","kind":"bar","title":"Score by model","unit":"BLEU","labels":["Base","Large"],"series":[{"name":"EN-DE","values":[27.3,28.4]}]}
```
4. Choices (2 to 6 options; multiple true or false):
```zinc-ui
{"type":"choices","question":"What should we check next?","multiple":false,"options":[{"label":"Sample sizes","detail":"Compare cohorts"},"Limitations"]}
```"#;
