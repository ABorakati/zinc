//! What screen readers and automation tools get from the rows of the list.
//!
//! Only drawn rows are in the accessibility tree, and their names are built only while something
//! reads the tree (`Window::is_a11y_active`).

use gpui::{AccessibleAction, App, ClickEvent, StatefulInteractiveElement, Window};
use zn_ui_state::ItemSummary;

use crate::groups::authors_text;

/// A paper's row by name: title, creators and year. `title` is the title as the row shows it.
pub(crate) fn row_name(item: &ItemSummary, title: &str) -> String {
    let mut name = title.to_owned();
    let authors = authors_text(item);
    let year = item.year.map(|year| year.to_string()).unwrap_or_default();
    for part in [authors.trim(), &year] {
        if !part.is_empty() {
            name.push_str(", ");
            name.push_str(part);
        }
    }
    name
}

pub(crate) trait RowClick: StatefulInteractiveElement {
    /// `on_click`, also run by the accessibility "click" action. Without this, GPUI answers that
    /// action with a mouse click at the row's centre, which misses a row that is partly scrolled
    /// out of the list.
    fn on_row_click(
        mut self,
        a11y: bool,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + Clone + 'static,
    ) -> Self {
        if a11y {
            let click = listener.clone();
            self = self.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                click(&ClickEvent::default(), window, cx);
            });
        }
        self.on_click(listener)
    }
}

impl<E: StatefulInteractiveElement> RowClick for E {}
