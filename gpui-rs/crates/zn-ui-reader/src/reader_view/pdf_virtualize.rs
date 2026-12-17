//! Pure layout-window, overlay-indexing, and raster-queue pruning helpers for virtualizing
//! the PDF canvas in [`super::ReaderView`].
//!
//! Off-screen PDF pages are rendered as lightweight dimensionally identical placeholder sheets,
//! while visible rows (plus a small overscan margin and any pinned interaction pages) mount
//! full bitmaps, hitboxes, annotations, and search overlays.

use std::collections::{HashMap, HashSet};

use crate::pdf_engine::{ReaderAnnotation, SearchMatch};

/// Row range currently mounted in full detail on the PDF canvas, plus any off-screen raw pages
/// pinned by active user interactions (selection drag, ink/area draft, open popover, selected
/// annotation popup, or brief jump highlight).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MountedRowWindow {
    pub first_row: usize,
    pub last_row_excl: usize,
    pub pinned_pages: HashSet<usize>,
}

impl MountedRowWindow {
    /// Returns `true` if the page at `row_idx` / `raw_page` should mount its full subtree
    /// instead of a lightweight placeholder sheet.
    pub(super) fn is_page_mounted(&self, row_idx: usize, raw_page: usize) -> bool {
        (self.first_row..self.last_row_excl).contains(&row_idx)
            || self.pinned_pages.contains(&raw_page)
    }
}

/// Compute the `[first_row, last_row_excl)` row slice intersecting `[scroll_main, scroll_main +
/// viewport_main]`, expanded by `overscan_rows` on each side and clamped to `0..row_count`.
///
/// Uses binary search over monotonically increasing `row_tops` and row bottoms (`row_tops[i] +
/// row_heights[i]`), with a safe fallback to row `0` when the viewport is unmeasured or above
/// the first row (and to the last row if scrolled past the document end).
pub(super) fn compute_mounted_rows(
    row_tops: &[f32],
    row_heights: &[f32],
    scroll_main: f32,
    viewport_main: f32,
    overscan_rows: usize,
    pinned_pages: HashSet<usize>,
) -> MountedRowWindow {
    let row_count = row_tops.len().min(row_heights.len());
    if row_count == 0 {
        return MountedRowWindow {
            first_row: 0,
            last_row_excl: 0,
            pinned_pages,
        };
    }

    let scroll_lo = if scroll_main.is_finite() {
        scroll_main.max(0.0)
    } else {
        0.0
    };
    let view_span = if viewport_main.is_finite() {
        viewport_main.max(0.0)
    } else {
        0.0
    };
    let scroll_hi = scroll_lo + view_span;

    // First row whose bottom edge reaches or crosses `scroll_lo`.
    let mut lo = 0usize;
    let mut hi = row_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let bottom = row_tops[mid] + row_heights[mid].max(0.0);
        if bottom < scroll_lo {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let first_vis = lo;

    // First row whose top edge starts strictly past `scroll_hi`.
    let last_vis_excl = row_tops[..row_count].partition_point(|&top| top <= scroll_hi);

    let (vis_start, vis_end_excl) = if view_span <= 0.0 || last_vis_excl == 0 {
        // Unmeasured viewport or scrolled above row 0: safely keep row 0 mounted.
        (0, 1)
    } else if first_vis >= row_count {
        // Overscrolled past the final row: keep the final row mounted.
        (row_count - 1, row_count)
    } else if first_vis < last_vis_excl {
        (first_vis, last_vis_excl)
    } else {
        // Narrow viewport falling strictly inside the inter-row gap between `first_vis - 1`
        // and `first_vis`: mount both bordering rows.
        (first_vis.saturating_sub(1), (first_vis + 1).min(row_count))
    };

    let first_row = vis_start.saturating_sub(overscan_rows);
    let last_row_excl = vis_end_excl.saturating_add(overscan_rows).min(row_count);

    MountedRowWindow {
        first_row,
        last_row_excl,
        pinned_pages,
    }
}

/// Pre-indexed per-page overlay lists built once per PDF canvas render in `O(annotations +
/// matches)` instead of scanning all annotations and search matches for every page.
#[derive(Debug, Default)]
pub(super) struct PageOverlayIndex {
    pub annotations_by_page: HashMap<usize, Vec<usize>>,
    pub matches_by_page: HashMap<usize, Vec<usize>>,
}

impl PageOverlayIndex {
    pub fn build(annotations: &[ReaderAnnotation], find_matches: &[SearchMatch]) -> Self {
        let mut annotations_by_page: HashMap<usize, Vec<usize>> = HashMap::new();
        for (idx, ann) in annotations.iter().enumerate() {
            annotations_by_page
                .entry(ann.page_index)
                .or_default()
                .push(idx);
        }

        let mut matches_by_page: HashMap<usize, Vec<usize>> = HashMap::new();
        for (idx, m) in find_matches.iter().enumerate() {
            matches_by_page.entry(m.page).or_default().push(idx);
        }

        Self {
            annotations_by_page,
            matches_by_page,
        }
    }
}

/// Retain only queued raster requests for which `is_desired` returns `true`, dropping obsolete
/// off-screen pages that the user has already scrolled past.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "render_queue is native-only")
)]
pub(super) fn prune_obsolete_render_queue<K, F>(queue: &mut Vec<K>, is_desired: F)
where
    F: FnMut(&K) -> bool,
{
    queue.retain(is_desired);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_engine::NormalizedRect;

    fn uniform_rows(count: usize, pad: f32, height: f32, gap: f32) -> (Vec<f32>, Vec<f32>) {
        let mut tops = Vec::with_capacity(count);
        let mut heights = Vec::with_capacity(count);
        let mut y = pad;
        for _ in 0..count {
            tops.push(y);
            heights.push(height);
            y += height + gap;
        }
        (tops, heights)
    }

    fn dummy_annotation(id: &str, page_index: usize) -> ReaderAnnotation {
        ReaderAnnotation {
            id: id.into(),
            annotation_type: "highlight".into(),
            text: None,
            comment: String::new(),
            color: "#FFD400".into(),
            page_index,
            rects: vec![NormalizedRect {
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.05,
            }],
            author_name: "Tester".into(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        }
    }

    fn dummy_match(page: usize, snippet: &str) -> SearchMatch {
        SearchMatch {
            page,
            rects: vec![NormalizedRect {
                x: 0.2,
                y: 0.3,
                w: 0.1,
                h: 0.02,
            }],
            snippet: snippet.into(),
            snippet_match: 0..0,
            word_range: None,
        }
    }

    #[test]
    fn compute_mounted_rows_handles_empty_and_unmeasured_viewports() {
        let empty = compute_mounted_rows(&[], &[], 0.0, 800.0, 1, HashSet::new());
        assert_eq!(empty.first_row, 0);
        assert_eq!(empty.last_row_excl, 0);
        assert!(!empty.is_page_mounted(0, 0));

        let (tops, heights) = uniform_rows(10, 16.0, 800.0, 12.0);
        let unmeasured = compute_mounted_rows(&tops, &heights, 0.0, 0.0, 1, HashSet::new());
        assert_eq!(unmeasured.first_row, 0);
        assert_eq!(unmeasured.last_row_excl, 2);
        assert!(unmeasured.is_page_mounted(0, 0));
        assert!(unmeasured.is_page_mounted(1, 1));
        assert!(!unmeasured.is_page_mounted(2, 2));

        let nan_viewport =
            compute_mounted_rows(&tops, &heights, f32::NAN, f32::NAN, 0, HashSet::new());
        assert_eq!(nan_viewport.first_row, 0);
        assert_eq!(nan_viewport.last_row_excl, 1);
    }

    #[test]
    fn compute_mounted_rows_single_row_and_overscan_clamping() {
        let (tops, heights) = uniform_rows(1, 16.0, 800.0, 12.0);
        let win = compute_mounted_rows(&tops, &heights, 0.0, 900.0, 5, HashSet::new());
        assert_eq!(win.first_row, 0);
        assert_eq!(win.last_row_excl, 1);
        assert!(win.is_page_mounted(0, 0));
        assert!(!win.is_page_mounted(1, 1));
    }

    #[test]
    fn compute_mounted_rows_top_middle_bottom_and_overscroll() {
        // Row i spans [16 + i*812, 816 + i*812].
        let (tops, heights) = uniform_rows(20, 16.0, 800.0, 12.0);

        // Top: viewport [0, 700] intersects row 0 only; overscan 1 -> rows [0, 2).
        let top = compute_mounted_rows(&tops, &heights, 0.0, 700.0, 1, HashSet::new());
        assert_eq!((top.first_row, top.last_row_excl), (0, 2));

        // Middle: viewport [3200, 4100] intersects rows 3 (bottom 3252), 4 (3264..4064),
        // and 5 (top 4076 <= 4100); overscan 1 -> rows [2, 7).
        let mid = compute_mounted_rows(&tops, &heights, 3200.0, 900.0, 1, HashSet::new());
        assert_eq!((mid.first_row, mid.last_row_excl), (2, 7));

        // Bottom: row 19 starts at 16 + 19*812 = 15444, ends at 16244.
        let bot = compute_mounted_rows(&tops, &heights, 15500.0, 800.0, 2, HashSet::new());
        assert_eq!((bot.first_row, bot.last_row_excl), (17, 20));

        // Overscrolled past the final row keeps the final row + overscan mounted.
        let past = compute_mounted_rows(&tops, &heights, 50_000.0, 800.0, 1, HashSet::new());
        assert_eq!((past.first_row, past.last_row_excl), (18, 20));
    }

    #[test]
    fn pinned_pages_stay_mounted_when_scrolled_far_away() {
        let (tops, heights) = uniform_rows(50, 16.0, 800.0, 12.0);
        let pinned: HashSet<usize> = [2, 41].into_iter().collect();

        // Scrolled to middle around row 20.
        let win = compute_mounted_rows(&tops, &heights, 16_300.0, 700.0, 1, pinned);
        assert!(win.first_row > 10 && win.last_row_excl < 30);

        // Pinned drag/popover pages stay mounted even though their rows are outside the window.
        assert!(win.is_page_mounted(2, 2));
        assert!(win.is_page_mounted(41, 41));
        // Unpinned off-screen neighbors stay virtualized.
        assert!(!win.is_page_mounted(1, 1));
        assert!(!win.is_page_mounted(3, 3));
        assert!(!win.is_page_mounted(40, 40));
    }

    #[test]
    fn page_overlay_index_groups_annotations_and_matches_by_page() {
        let annotations = vec![
            dummy_annotation("a0", 3),
            dummy_annotation("a1", 0),
            dummy_annotation("a2", 3),
            dummy_annotation("a3", 7),
        ];
        let matches = vec![
            dummy_match(1, "first"),
            dummy_match(3, "second"),
            dummy_match(1, "third"),
        ];

        let index = PageOverlayIndex::build(&annotations, &matches);

        assert_eq!(index.annotations_by_page.get(&0), Some(&vec![1]));
        assert_eq!(index.annotations_by_page.get(&3), Some(&vec![0, 2]));
        assert_eq!(index.annotations_by_page.get(&7), Some(&vec![3]));
        assert_eq!(index.annotations_by_page.get(&2), None);

        assert_eq!(index.matches_by_page.get(&1), Some(&vec![0, 2]));
        assert_eq!(index.matches_by_page.get(&3), Some(&vec![1]));
        assert_eq!(index.matches_by_page.get(&0), None);
    }

    #[test]
    fn prune_obsolete_render_queue_keeps_desired_and_drops_stale_pages() {
        // Simulate queued `(raw_page, scale)` jobs during a fast fling from pages 0..4 to 20..23,
        // while an open internal link card also requires page 42.
        let mut queue: Vec<(usize, f32)> = vec![
            (20, 1.5),
            (21, 1.5),
            (0, 1.5),
            (1, 1.5),
            (42, 1.5),
            (2, 1.5),
            (22, 1.5),
        ];
        let desired: HashSet<usize> = [20, 21, 22, 23, 42].into_iter().collect();

        prune_obsolete_render_queue(&mut queue, |(page, _)| desired.contains(page));

        assert_eq!(queue, vec![(20, 1.5), (21, 1.5), (42, 1.5), (22, 1.5)]);
    }
}
