//! The pages of a PDF as the item pane shows them: in the preview at the top, and in each preview under Files.

use std::ops::Range;

use gpui::{Context, Div, ImageSource, ObjectFit, SharedString, div, img, prelude::*, px};
use zn_ui_theme::{ThemeTokens, with_alpha};

use crate::ItemPaneView;
use crate::header::is_double_click;

/// Space above the first page, between two pages, and below the last page of a preview under Files.
pub(crate) const PAGE_GAP: f32 = 10.0;
/// Space below the last page at the top of the pane, for the page number and arrows.
const BOTTOM_PAD_WITH_PAGER: f32 = 38.0;
/// Space left and right of the pages; on the right there is a scrollbar.
const PADS: (f32, f32) = (12.0, 16.0);
/// The same in a preview narrower than `COMPACT_W`.
const COMPACT_PADS: (f32, f32) = (8.0, 12.0);
const COMPACT_W: f32 = 180.0;
const MIN_PAGE_W: f32 = 80.0;
/// Lowest and highest a preview under Files gets. A higher page is scrolled.
const STRIP_H: (f32, f32) = (80.0, 720.0);

/// The line around a page.
const BORDER: f32 = 1.0;

/// How many pixels of the screen a page fills that is shown `page_w` wide. It is drawn with that many.
#[cfg_attr(target_arch = "wasm32", allow(dead_code, reason = "the web edition draws no pages"))]
pub(crate) fn page_px(page_w: f32, scale_factor: f32) -> u32 {
    ((page_w - 2.0 * BORDER) * scale_factor).round().max(1.0) as u32
}

/// Where the pages are in a preview that scrolls.
#[derive(Clone, Debug)]
pub(crate) struct PdfPages {
    pub(crate) page_w: f32,
    pad_left: f32,
    pad_right: f32,
    /// Height of the preview.
    pub(crate) view_h: f32,
    /// Pages in one row: 1, or 2 side by side.
    pub(crate) columns: usize,
    page_heights: Vec<f32>,
    /// The height of each row, which is that of its highest page.
    pub(crate) heights: Vec<f32>,
    /// The top of each row, and the end of the last one with a gap.
    offsets: Vec<f32>,
    bottom_pad: f32,
}

impl PdfPages {
    /// For the preview at the top of the pane.
    pub(crate) fn new(sizes: &[(f32, f32)], columns: usize, width: f32, view_h: f32) -> Self {
        let mut lay = Self::in_width(sizes, columns, width);
        lay.view_h = view_h.max(1.0);
        if lay.heights.len() > 1 {
            lay.bottom_pad = BOTTOM_PAD_WITH_PAGER;
        }
        lay
    }

    /// For a preview under Files, which is as high as its first row, within `STRIP_H`.
    pub(crate) fn strip(sizes: &[(f32, f32)], columns: usize, width: f32) -> Self {
        let mut lay = Self::in_width(sizes, columns, width);
        let first_h = lay.heights.first().copied().unwrap_or(lay.page_w * 1.294);
        lay.view_h = (first_h + 2.0 * PAGE_GAP).clamp(STRIP_H.0, STRIP_H.1).round();
        lay
    }

    /// How wide the pages of a PDF are in a preview.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code, reason = "the web edition draws no pages"))]
    pub(crate) fn page_width(pages: usize, columns: usize, width: f32) -> f32 {
        Self::in_width(&vec![(1.0, 1.0); pages.min(columns)], columns, width).page_w
    }

    fn in_width(sizes: &[(f32, f32)], columns: usize, width: f32) -> Self {
        // A PDF with one page has nothing to put beside it.
        let columns = columns.min(sizes.len()).max(1);
        let (pad_left, pad_right) = if width < COMPACT_W { COMPACT_PADS } else { PADS };
        let gaps = PAGE_GAP * (columns - 1) as f32;
        let page_w = ((width - pad_left - pad_right - gaps) / columns as f32).floor().max(MIN_PAGE_W);
        let page_heights: Vec<f32> =
            sizes.iter().map(|(w, h)| (page_w * h / w.max(1.0)).round().max(1.0)).collect();
        let heights: Vec<f32> =
            page_heights.chunks(columns).map(|row| row.iter().copied().fold(1.0, f32::max)).collect();
        let mut offsets = Vec::with_capacity(heights.len() + 1);
        offsets.push(0.0);
        for h in &heights {
            let last = *offsets.last().unwrap_or(&0.0);
            offsets.push(last + h + PAGE_GAP);
        }
        Self {
            page_w,
            pad_left,
            pad_right,
            view_h: 1.0,
            columns,
            page_heights,
            heights,
            offsets,
            bottom_pad: PAGE_GAP,
        }
    }

    pub(crate) fn row_count(&self) -> usize {
        self.heights.len()
    }

    /// The pages of the rows `first..last`.
    pub(crate) fn pages_of(&self, (first, last): (usize, usize)) -> Range<usize> {
        let pages = self.page_heights.len();
        (first * self.columns).min(pages)..(last * self.columns).min(pages)
    }

    /// Height of all rows and the gaps between them.
    fn span(&self) -> f32 {
        (self.offsets.last().unwrap_or(&0.0) - PAGE_GAP).max(0.0)
    }

    /// The furthest that the preview scrolls.
    pub(crate) fn max_top(&self) -> f32 {
        (PAGE_GAP + self.span() + self.bottom_pad - self.view_h).max(0.0)
    }

    /// Where the preview is when `row` is at its top.
    pub(crate) fn row_top(&self, row: usize) -> f32 {
        self.offsets[row.min(self.row_count().saturating_sub(1))].min(self.max_top())
    }

    /// `row`, or the nearest one before it that starts above `top`. Several short rows at the end share one position.
    pub(crate) fn row_above(&self, row: usize, top: f32) -> usize {
        (0..=row).rev().find(|row| self.row_top(*row) < top - 0.5).unwrap_or(0)
    }

    fn row_at(&self, y: f32) -> usize {
        self.offsets.partition_point(|top| *top <= y).saturating_sub(1).min(self.row_count().saturating_sub(1))
    }

    /// The row at the top of the preview, or the next one once little of that row is left. At the end, the last one.
    pub(crate) fn current_row(&self, top: f32) -> usize {
        let last = self.row_count().saturating_sub(1);
        if top <= 0.5 {
            return 0;
        }
        if top >= self.max_top() - 0.5 {
            return last;
        }
        let row = self.row_at(top + 0.5);
        let left = self.offsets[row] + self.heights[row] - top;
        if left < (self.view_h * 0.35).min(self.heights[row] * 0.5) { (row + 1).min(last) } else { row }
    }

    /// Where the page arrows move a preview under Files, and where it stays while scrolling is locked: the top of each
    /// row, and further down a row that is higher than the preview. Several short rows at the end can share one
    /// position.
    fn stops(&self) -> Vec<f32> {
        let mut stops = Vec::with_capacity(self.row_count());
        for row in 0..self.row_count() {
            let mut stop = self.row_top(row);
            stops.push(stop);
            // The gap below the row may stay out of view.
            let end = (self.offsets[row + 1] + PAGE_GAP - self.view_h).min(self.max_top());
            while end - stop > PAGE_GAP {
                stop = (stop + self.view_h - 2.0 * PAGE_GAP).min(end);
                stops.push(stop);
            }
        }
        stops
    }

    /// The stops before and after `top`.
    pub(crate) fn arrow_tops(&self, top: f32) -> [f32; 2] {
        let stops = self.stops();
        [
            stops.iter().copied().filter(|t| *t < top - 0.5).next_back().unwrap_or(0.0),
            stops.iter().copied().find(|t| *t > top + 0.5).unwrap_or(self.max_top()),
        ]
    }

    /// The stop that is closest to `top`.
    pub(crate) fn nearest_stop(&self, top: f32) -> f32 {
        self.stops().into_iter().min_by(|a, b| (a - top).abs().total_cmp(&(b - top).abs())).unwrap_or(0.0)
    }

    /// The rows `first..last` in view.
    pub(crate) fn visible(&self, top: f32) -> (usize, usize) {
        self.rows_between(top, top + self.view_h)
    }

    /// The rows in view and near it.
    pub(crate) fn nearly_visible(&self, top: f32) -> (usize, usize) {
        let more = self.view_h.max(160.0);
        self.rows_between(top - more, top + self.view_h + more)
    }

    fn rows_between(&self, from: f32, to: f32) -> (usize, usize) {
        if self.heights.is_empty() { (0, 0) } else { (self.row_at(from), self.row_at(to) + 1) }
    }

    /// Height of the rows from `last` on.
    fn height_after(&self, last: usize) -> f32 {
        (self.span() - self.offsets[last]).max(0.0)
    }
}

/// The pages of `rows`, with empty space for the others. `id`: the start of the name of each page. `compact`: in the
/// small preview. `open` runs on a double-click on a page.
#[allow(clippy::too_many_arguments, reason = "used in two places")]
pub(crate) fn render_pages(
    view: &ItemPaneView,
    att_key: &str,
    lay: &PdfPages,
    (first, last): (usize, usize),
    id: &str,
    compact: bool,
    open: impl Fn(&mut ItemPaneView, &mut Context<ItemPaneView>) + Clone + 'static,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let mut column = div()
        .flex()
        .flex_col()
        .w_full()
        .flex_none()
        .pl(px(lay.pad_left))
        .pr(px(lay.pad_right))
        .pt(px(PAGE_GAP))
        .pb(px(lay.bottom_pad))
        .child(div().w_full().h(px(lay.offsets[first])).flex_none());
    for row in first..last {
        let mut pages = div().flex().flex_none().items_start().w_full().gap(px(PAGE_GAP));
        for i in lay.pages_of((row, row + 1)) {
            let page_h = lay.page_heights[i];
            let page = match view.attachment_previews.page_image(att_key, i) {
                Some(image) => img(ImageSource::Render(image))
                    .w(px((lay.page_w - 2.0 * BORDER).max(1.0)))
                    .h(px((page_h - 2.0 * BORDER).max(1.0)))
                    .object_fit(ObjectFit::Fill)
                    .into_any_element(),
                None => page_placeholder(compact, theme).into_any_element(),
            };
            let name = format!("{id}-{i}");
            let open = open.clone();
            pages = pages.child(
                div()
                    .id(SharedString::from(name.clone()))
                    .debug_selector(move || name)
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(lay.page_w))
                    .h(px(page_h))
                    .overflow_hidden()
                    .rounded(px(if compact { theme.radius_sm } else { theme.radius_md }))
                    .border_1()
                    .border_color(with_alpha(theme.border, 0.85))
                    .bg(gpui::white())
                    .shadow(theme.sm_shadow())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _window, cx| {
                        cx.stop_propagation();
                        if is_double_click(ev) {
                            open(this, cx);
                        }
                    }))
                    .child(page),
            );
        }
        column = column.child(pages.when(row + 1 < lay.row_count(), |d| d.pb(px(PAGE_GAP))));
    }
    column.child(div().w_full().flex_none().h(px(lay.height_after(last))))
}

/// Grey lines on a page that is not drawn yet.
fn page_placeholder(compact: bool, theme: &ThemeTokens) -> Div {
    let line = |h: f32, color| div().h(px(h)).rounded(px(theme.radius_sm)).bg(color);
    let size = |small: f32, large: f32| if compact { small } else { large };
    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(size(8., 14.)))
        .gap(px(size(5., 8.)))
        .child(line(size(7., 10.), theme.border_soft).w(px(size(64., 120.))))
        .child(line(size(10., 14.), theme.muted).w_full())
        .child(line(6., theme.border_soft).w_full())
        .child(line(6., theme.border_soft).w(px(size(72., 180.))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arrows_reach_every_page_of_a_pdf_with_short_pages() {
        // A page in portrait format, then slides.
        let mut sizes = vec![(612.0, 792.0)];
        sizes.resize(9, (960.0, 540.0));
        let lay = PdfPages::strip(&sizes, 1, 420.0);
        for page in 0..sizes.len() {
            let top = lay.row_top(page);
            if top < lay.max_top() - 0.5 {
                assert_eq!(lay.current_row(top), page);
            }
        }
        let mut top = 0.0;
        let mut stops = vec![top];
        while top < lay.max_top() - 0.5 {
            top = lay.arrow_tops(top)[1];
            assert!(top > stops[stops.len() - 1], "{stops:?}");
            stops.push(top);
        }
        assert_eq!(lay.current_row(top), sizes.len() - 1);
        while let Some(stop) = stops.pop() {
            assert_eq!(top, stop);
            top = lay.arrow_tops(top)[0];
        }
    }

    #[test]
    fn the_arrows_show_all_of_a_page_that_is_higher_than_the_strip() {
        // A slide, then pages in portrait format.
        let mut sizes = vec![(960.0, 540.0)];
        sizes.resize(4, (612.0, 792.0));
        let lay = PdfPages::strip(&sizes, 1, 360.0);
        assert!(lay.heights[1] > lay.view_h);
        let stops = lay.stops();
        let mut seen = 0.0;
        let mut last = 0;
        for stop in &stops {
            // Nothing between two stops is left out, and the page number is the page in view.
            assert!(*stop <= seen, "{stops:?}");
            seen = stop + lay.view_h;
            let page = lay.current_row(*stop);
            assert!(page == last || page == last + 1, "page {page} after {last}");
            assert!(lay.offsets[page] < seen && lay.offsets[page] + lay.heights[page] > *stop);
            assert_eq!(lay.nearest_stop(stop + 3.0), *stop);
            last = page;
        }
        assert_eq!(stops.last(), Some(&lay.max_top()));
        assert_eq!(last, 3);
        // Pages that differ by a few pixels get one stop each.
        let lay = PdfPages::strip(&[(595.0, 842.0), (595.0, 850.0), (612.0, 792.0)], 1, 360.0);
        assert_eq!(lay.stops().len(), 3);
    }

    #[test]
    fn the_layout_positions_pages_and_tracks_current_row() {
        let sizes = vec![(612.0, 792.0); 5];
        let lay = PdfPages::new(&sizes, 1, 350.0, 154.0);
        assert_eq!(lay.row_count(), 5);
        assert_eq!(lay.page_w, 322.0);
        assert_eq!(lay.row_top(0), 0.0);

        // Every page_top aligns cleanly and maps back to its exact page index.
        let max_offset = lay.max_top();
        assert!(max_offset > lay.row_top(4));
        for p in 0..5 {
            let y = lay.row_top(p);
            if p > 0 {
                assert_eq!(y, lay.row_top(p - 1) + lay.heights[p - 1] + PAGE_GAP);
            }
            assert_eq!(lay.current_row(y), p);
        }

        // Staying in the upper/middle portion of page 0 reports page 0; scrolling near the
        // transition into page 1 switches cleanly to page 1.
        assert_eq!(lay.current_row(0.0), 0);
        assert_eq!(lay.current_row(120.0), 0);
        assert_eq!(lay.current_row(lay.heights[0] - 20.0), 1);

        // Virtualized height is invariant across every (first, last) window.
        for first in 0..5 {
            for last in (first + 1)..=5 {
                let mut rendered = 0.0_f32;
                for i in first..last {
                    rendered += lay.heights[i];
                    if i + 1 < 5 {
                        rendered += PAGE_GAP;
                    }
                }
                let total = lay.offsets[first] + rendered + lay.height_after(last);
                assert!(
                    (total - lay.span()).abs() < 0.01,
                    "window {first}..{last}: {total} != {}",
                    lay.span()
                );
            }
        }

        // Compact docked portrait thumbnail uses compact horizontal pads (8px / 12px).
        let compact_lay = PdfPages::new(&sizes, 1, 136.0, 154.0);
        assert_eq!((compact_lay.pad_left, compact_lay.pad_right), COMPACT_PADS);
        assert_eq!(compact_lay.page_w, 116.0);
        assert_eq!(compact_lay.heights[0], 150.0);
        assert_eq!(compact_lay.current_row(compact_lay.row_top(1) + 90.0), 1);
        assert_eq!(compact_lay.visible(0.0), (0, 1));
        assert!(compact_lay.nearly_visible(0.0).1 > 1);

        // Short landscape slides in an expanded viewport report each slide at its exact page_top
        // and transition cleanly to the final slide near the bottom.
        let slides = vec![(800.0, 500.0); 3];
        let slide_lay = PdfPages::new(&slides, 1, 350.0, 300.0);
        let slide_max = slide_lay.max_top();
        assert_eq!(slide_lay.current_row(0.0), 0);
        assert_eq!(slide_lay.current_row(slide_lay.row_top(1)), 1);
        assert_eq!(slide_lay.current_row(slide_max), 2);
    }

    #[test]
    fn a_strip_with_two_pages_in_a_row_is_lower() {
        let sizes = [(600.0, 800.0); 5];
        let (one, two) = (PdfPages::strip(&sizes, 1, 370.0), PdfPages::strip(&sizes, 2, 370.0));
        assert_eq!((one.page_w, two.page_w), (342.0, 166.0));
        assert_eq!((one.view_h, two.view_h), (476.0, 241.0));
        assert_eq!(two.stops().len(), 3);
        assert_eq!(two.pages_of((1, 3)), 2..5);
        // The first page decides the height of one page, and the higher page that of a row.
        assert_eq!(PdfPages::strip(&[(600.0, 600.0), (600.0, 800.0)], 2, 370.0).view_h, 241.0);
    }

    #[test]
    fn two_pages_share_a_row_with_the_height_of_the_higher_one() {
        let sizes = [(600.0, 800.0), (600.0, 600.0), (600.0, 800.0), (600.0, 800.0), (600.0, 800.0)];
        let lay = PdfPages::new(&sizes, 2, 350.0, 300.0);
        assert_eq!((lay.page_w, lay.row_count()), (156.0, 3));
        assert_eq!(lay.page_heights, [208.0, 156.0, 208.0, 208.0, 208.0]);
        assert_eq!(lay.heights, [208.0; 3]);
        assert_eq!(lay.row_top(1), 208.0 + PAGE_GAP);
        assert_eq!(lay.pages_of((0, 1)), 0..2);
        assert_eq!(lay.pages_of((1, 3)), 2..5, "the last row has one page");
        // One page alone keeps the whole width.
        assert_eq!(PdfPages::new(&sizes[..1], 2, 350.0, 300.0).page_w, 322.0);
    }

    #[test]
    fn going_back_from_the_end_moves_short_pages() {
        let slides = PdfPages::new(&[(960.0, 540.0); 5], 1, 468.0, 600.0);
        let end = slides.max_top();
        assert_eq!(slides.current_row(end), 4);
        assert_eq!(slides.row_top(3), end);
        assert_eq!(slides.row_above(3, end), 2);
        assert_eq!(slides.row_above(0, 0.0), 0);
    }

    #[test]
    fn the_pages_are_as_wide_at_the_top_as_under_files() {
        let sizes = [(612.0, 792.0); 3];
        for width in [200.0, 330.0, 900.0] {
            for columns in [1, 2] {
                let (top, files) = (PdfPages::new(&sizes, columns, width, 300.0), PdfPages::strip(&sizes, columns, width));
                assert_eq!((top.page_w, top.pad_left), (files.page_w, files.pad_left), "{width}, {columns}");
            }
        }
        // A page that is higher than the highest preview is scrolled: the arrow first goes to its end.
        let wide = PdfPages::strip(&sizes, 1, 900.0);
        assert!(wide.view_h == STRIP_H.1 && wide.heights[0] > wide.view_h);
        assert_eq!(wide.arrow_tops(0.0)[1] + wide.view_h, wide.heights[0] + 2.0 * PAGE_GAP);
    }
}
