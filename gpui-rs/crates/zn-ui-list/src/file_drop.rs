//! Files dropped from the desktop on an expanded paper or on one of the attachments below it.

use std::{cell::RefCell, rc::Rc};

use gpui::{AnyElement, App, Bounds, DragMoveEvent, Entity, ExternalPaths, Pixels, Window, div, prelude::*, px};
use zn_ui_state::AppState;
use zn_ui_theme::{ThemeTokens, with_alpha};

/// The expanded paper under the files that are being dragged, by its key.
pub(crate) type FileDropPaper = Rc<RefCell<Option<String>>>;

/// Makes the row `row` of the expanded paper `paper_key` take files. The row of the paper and those below it are
/// highlighted together.
#[expect(clippy::too_many_arguments, reason = "the two views of the list differ in the row, its width and the viewport")]
pub(crate) fn paper_drop_row(
    row: impl IntoElement,
    paper_key: &str,
    min_width: Option<f32>,
    state: &Entity<AppState>,
    drop_paper: &FileDropPaper,
    viewport: impl Fn() -> Bounds<Pixels> + 'static,
    theme: &ThemeTokens,
    cx: &App,
) -> AnyElement {
    let highlighted = cx.has_active_drag() && drop_paper.borrow().as_deref() == Some(paper_key);
    let (key_move, key_drop) = (paper_key.to_owned(), paper_key.to_owned());
    let (paper_move, paper_drop) = (drop_paper.clone(), drop_paper.clone());
    let state = state.clone();
    div()
        .relative()
        .flex_none()
        .map(|d| match min_width {
            Some(width) => d.w(px(width)).min_w(gpui::relative(1.)),
            None => d.w_full(),
        })
        .on_drag_move::<ExternalPaths>(move |ev: &DragMoveEvent<ExternalPaths>, _: &mut Window, _: &mut App| {
            // A row at the edge of the list goes on behind the table header.
            let at = ev.event.position;
            if ev.bounds.contains(&at) && viewport().contains(&at) {
                *paper_move.borrow_mut() = Some(key_move.clone());
            }
        })
        .on_drop::<ExternalPaths>(move |paths: &ExternalPaths, _: &mut Window, cx: &mut App| {
            paper_drop.borrow_mut().take();
            let files = paths.paths().to_vec();
            state.update(cx, |st, cx| st.attach_dropped_files(key_drop.clone(), files, cx));
        })
        .child(row)
        .when(highlighted, |d| {
            d.child(
                div()
                    .debug_selector(|| "file-drop-paper".into())
                    .absolute()
                    .inset_0()
                    .bg(with_alpha(theme.primary, 0.14)),
            )
        })
        .into_any_element()
}
