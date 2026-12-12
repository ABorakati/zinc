//! O(log N) prefix-sum visible-slice index for virtualized Reading View blocks.
//!
//! Replaces linear per-frame height scans and full `child_tops` rebuilds with a prefix-sum
//! table supporting O(1) total height / block offset lookups, O(log N) viewport slicing via
//! binary search (`partition_point`), and incremental suffix updates when measured block
//! heights settle after layout.

/// Visible range and virtualizer spacer geometry for a Reading View scroll frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisibleBlockSlice {
    /// First mounted block index (inclusive).
    pub start: usize,
    /// Last mounted block index (exclusive).
    pub end: usize,
    /// Height in CSS px of the spacer above mounted block `start`.
    pub top_spacer: f32,
    /// Height in CSS px of the spacer below mounted block `end - 1`.
    pub bottom_spacer: f32,
    /// Total height in CSS px of all blocks (including inter-block gaps, excluding `pad_top`).
    pub total_height: f32,
}

/// Prefix-sum index of Reading View block heights for O(log N) visible-slice queries and
/// incremental measured-height updates.
///
/// `prefix_tops` always has length `heights.len() + 1`:
/// - `prefix_tops[i]` (for `0 <= i < n`) is the content-relative y-offset of block `i`
///   (so its container y-offset is `pad_top + prefix_tops[i]`).
/// - `prefix_tops[n]` is the total content height across all `n` blocks (including inter-block
///   gaps between adjacent blocks, with no trailing gap after block `n - 1` and excluding
///   `pad_top`).
#[derive(Debug, Clone)]
pub struct BlockHeightIndex {
    heights: Vec<f32>,
    gap: f32,
    pad_top: f32,
    prefix_tops: Vec<f32>,
}

impl Default for BlockHeightIndex {
    fn default() -> Self {
        Self::from_heights(Vec::new(), 0.0, 0.0)
    }
}

#[inline]
fn sanitize_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

impl BlockHeightIndex {
    /// Build a prefix-sum height index from per-block heights, inter-block `gap`, and top
    /// container padding `pad_top`.
    ///
    /// Non-finite or negative heights, `gap`, and `pad_top` are clamped to `0.0` so
    /// `prefix_tops` is guaranteed monotonically non-decreasing.
    pub fn from_heights(mut heights: Vec<f32>, gap: f32, pad_top: f32) -> Self {
        let gap = sanitize_non_neg(gap);
        let pad_top = sanitize_non_neg(pad_top);
        for h in &mut heights {
            *h = sanitize_non_neg(*h);
        }
        let n = heights.len();
        let prefix_tops = vec![0.0f32; n + 1];
        let mut index = Self {
            heights,
            gap,
            pad_top,
            prefix_tops,
        };
        index.rebuild_prefix_from(0);
        index
    }

    /// Number of indexed blocks.
    #[inline]
    pub fn len(&self) -> usize {
        self.heights.len()
    }

    /// Whether the index contains no blocks.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.heights.is_empty()
    }

    /// Inter-block gap in CSS px.
    #[inline]
    pub fn gap(&self) -> f32 {
        self.gap
    }

    /// Top container padding in CSS px (e.g. `ARTICLE_PAD_TOP`).
    #[inline]
    pub fn pad_top(&self) -> f32 {
        self.pad_top
    }

    /// Current per-block heights slice.
    #[inline]
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// Content-relative prefix offsets of length `len() + 1`.
    #[inline]
    pub fn prefix_tops(&self) -> &[f32] {
        &self.prefix_tops
    }

    /// Total content height in CSS px (all blocks + inter-block gaps, no trailing gap,
    /// excluding `pad_top`), in O(1).
    #[inline]
    pub fn total_height(&self) -> f32 {
        self.prefix_tops.last().copied().unwrap_or(0.0)
    }

    /// Container y-offset (`pad_top + prefix_tops[idx]`) of block `idx`, in O(1).
    #[inline]
    pub fn block_top(&self, idx: usize) -> Option<f32> {
        if idx < self.heights.len() {
            self.prefix_tops.get(idx).map(|&rel| self.pad_top + rel)
        } else {
            None
        }
    }

    /// Container bottom y-offset (`block_top(idx) + block_height(idx)`) of block `idx`, in O(1).
    #[inline]
    pub fn block_bottom(&self, idx: usize) -> Option<f32> {
        let top = self.block_top(idx)?;
        let h = self.heights.get(idx).copied()?;
        Some(top + h)
    }

    /// Stored height of block `idx`, in O(1).
    #[inline]
    pub fn block_height(&self, idx: usize) -> Option<f32> {
        self.heights.get(idx).copied()
    }

    /// Materialize container y-offsets for every block (equivalent to `compute_child_tops`).
    pub fn child_tops(&self) -> Vec<f32> {
        let n = self.heights.len();
        self.prefix_tops
            .iter()
            .take(n)
            .map(|&rel| self.pad_top + rel)
            .collect()
    }

    /// Recompute `prefix_tops` starting at `start_idx` (leaving `0..start_idx` untouched).
    fn rebuild_prefix_from(&mut self, start_idx: usize) {
        let n = self.heights.len();
        if self.prefix_tops.len() != n + 1 {
            self.prefix_tops.resize(n + 1, 0.0);
        }
        if n == 0 {
            self.prefix_tops[0] = 0.0;
            return;
        }
        let start = start_idx.min(n);
        let mut acc = if start == 0 {
            0.0
        } else {
            self.prefix_tops[start]
        };
        let count = n - start;
        for (offset, (slot, &h)) in self.prefix_tops[start..n]
            .iter_mut()
            .zip(self.heights[start..n].iter())
            .enumerate()
        {
            *slot = acc;
            acc += h;
            if offset + 1 < count {
                acc += self.gap;
            }
        }
        self.prefix_tops[n] = acc;
    }

    /// Apply measured block-height updates where `(new_h - old_h).abs() > tolerance`,
    /// recomputing `prefix_tops` only from the earliest modified index onward.
    ///
    /// Out-of-bounds indices and non-finite or negative heights are ignored.
    /// Returns `true` iff at least one block height changed.
    pub fn update_measured_heights(&mut self, updates: &[(usize, f32)], tolerance: f32) -> bool {
        self.update_measured_heights_with_scroll_delta(updates, tolerance, 0.0)
            .0
    }

    /// Apply measured block-height updates while simultaneously computing the cumulative height
    /// delta of updated blocks whose previous bottom edge was at or above `scroll_y + 1.0`.
    ///
    /// Matches `reading_view.rs`'s scroll-anchor compensation without requiring callers to clone
    /// the entire heights vector before updating.
    pub fn update_measured_heights_with_scroll_delta(
        &mut self,
        updates: &[(usize, f32)],
        tolerance: f32,
        scroll_y: f32,
    ) -> (bool, f32) {
        let tol = sanitize_non_neg(tolerance);
        let track_scroll = scroll_y.is_finite() && scroll_y > 1.0;
        let mut min_changed: Option<usize> = None;
        let mut above_delta = 0.0f32;

        for &(idx, raw_h) in updates {
            if !raw_h.is_finite() || raw_h < 0.0 {
                continue;
            }
            let Some(&old_h) = self.heights.get(idx) else {
                continue;
            };
            let delta = raw_h - old_h;
            if delta.abs() > tol {
                if track_scroll {
                    let old_bottom =
                        self.pad_top + self.prefix_tops.get(idx).copied().unwrap_or(0.0) + old_h;
                    if old_bottom <= scroll_y + 1.0 {
                        above_delta += delta;
                    }
                }
                self.heights[idx] = raw_h;
                min_changed = Some(match min_changed {
                    Some(prev) => prev.min(idx),
                    None => idx,
                });
            }
        }

        if let Some(first_changed) = min_changed {
            self.rebuild_prefix_from(first_changed);
            (true, above_delta)
        } else {
            (false, 0.0)
        }
    }

    /// Compute the visible block range `[start, end)` and top/bottom spacer heights in O(log N)
    /// using binary search (`partition_point`) over `prefix_tops`.
    ///
    /// - Empty index returns an empty slice (`0..0`) with zero spacers.
    /// - Unmeasured viewport (`viewport_h <= 1.0` or non-finite) falls back to `fallback_window`.
    /// - Scrolling past the end clamps to the final block `(n - 1)..n`.
    /// - Always preserves `top_spacer + sum(mounted heights + internal gaps) + bottom_spacer == total_height`.
    pub fn visible_slice(
        &self,
        scroll_y: f32,
        viewport_h: f32,
        overscan_above: f32,
        overscan_below: f32,
        fallback_window: f32,
    ) -> VisibleBlockSlice {
        let n = self.heights.len();
        if n == 0 {
            return VisibleBlockSlice {
                start: 0,
                end: 0,
                top_spacer: 0.0,
                bottom_spacer: 0.0,
                total_height: 0.0,
            };
        }

        let total_height = self.total_height();
        let clamped_scroll = sanitize_non_neg(scroll_y);
        let effective_vp_h = if !viewport_h.is_finite() || viewport_h <= 1.0 {
            sanitize_non_neg(fallback_window)
        } else {
            viewport_h
        };
        let above = sanitize_non_neg(overscan_above);
        let below = sanitize_non_neg(overscan_below);

        let win_top = (clamped_scroll - above).max(0.0);
        let win_bot = clamped_scroll + effective_vp_h + below;

        // Find the first block `i` whose bottom edge (`pad_top + prefix_tops[i] + heights[i]`)
        // extends past `win_top`. For `i < n - 1`, `prefix_tops[i + 1] = prefix_tops[i] + heights[i] + gap`,
        // so `block_bottom(i) <= win_top` iff `pad_top + prefix_tops[i + 1] <= win_top + gap`.
        // Searching `prefix_tops[1..n]` returns an index in `0..=n - 1`, automatically clamping
        // scrolled-past-end queries to the last block `n - 1`.
        let start = self.prefix_tops[1..n]
            .partition_point(|&next_top| self.pad_top + next_top <= win_top + self.gap);
        let top_spacer = self.prefix_tops[start];

        // Always mount at least block `start`, then extend `end` while the next block starts
        // strictly above `win_bot`.
        let extra =
            self.prefix_tops[(start + 1)..n].partition_point(|&top| self.pad_top + top < win_bot);
        let end = start + 1 + extra;

        let bottom_spacer = if end >= n {
            0.0
        } else {
            let mounted_end = self.prefix_tops[end - 1] + self.heights[end - 1];
            (total_height - mounted_end).max(0.0)
        };

        VisibleBlockSlice {
            start,
            end,
            top_spacer,
            bottom_spacer,
            total_height,
        }
    }

    /// Compute the net height delta of all blocks that ended at or above `scroll_y + 1.0`
    /// under `old_heights`, for scroll-anchor compensation after height measurements change.
    ///
    /// Returns `0.0` when `scroll_y <= 1.0` or non-finite.
    pub fn delta_above_scroll(&self, old_heights: &[f32], scroll_y: f32) -> f32 {
        if !scroll_y.is_finite() || scroll_y <= 1.0 {
            return 0.0;
        }
        let n = self.heights.len().min(old_heights.len());
        let mut old_top = self.pad_top;
        let mut delta = 0.0f32;
        for (i, (&new_h, &raw_old_h)) in self.heights.iter().zip(old_heights.iter()).enumerate() {
            let old_h = sanitize_non_neg(raw_old_h);
            let old_bottom = old_top + old_h;
            if old_bottom <= scroll_y + 1.0 {
                delta += new_h - old_h;
            } else {
                break;
            }
            old_top = old_bottom + if i + 1 < n { self.gap } else { 0.0 };
        }
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference O(N) linear scan matching `reading_view.rs::compute_visible_slice` (extended to
    /// support inter-block `gap` cleanly).
    fn naive_visible_slice(
        heights: &[f32],
        gap: f32,
        pad_top: f32,
        scroll_y: f32,
        viewport_h: f32,
        overscan_above: f32,
        overscan_below: f32,
        fallback_window: f32,
    ) -> VisibleBlockSlice {
        let n = heights.len();
        if n == 0 {
            return VisibleBlockSlice {
                start: 0,
                end: 0,
                top_spacer: 0.0,
                bottom_spacer: 0.0,
                total_height: 0.0,
            };
        }

        let total_height =
            heights.iter().copied().sum::<f32>() + gap * (n.saturating_sub(1) as f32);
        let clamped_scroll = if scroll_y.is_finite() {
            scroll_y.max(0.0)
        } else {
            0.0
        };
        let effective_vp_h = if !viewport_h.is_finite() || viewport_h <= 1.0 {
            fallback_window.max(0.0)
        } else {
            viewport_h
        };
        let win_top = (clamped_scroll - overscan_above.max(0.0)).max(0.0);
        let win_bot = clamped_scroll + effective_vp_h + overscan_below.max(0.0);

        let mut y = pad_top;
        let mut start = n - 1;
        let mut top_spacer = 0.0f32;
        let mut found_start = false;
        for (i, &h) in heights.iter().enumerate() {
            let block_bot = y + h;
            if block_bot > win_top {
                start = i;
                top_spacer = (y - pad_top).max(0.0);
                found_start = true;
                break;
            }
            y = block_bot + if i + 1 < n { gap } else { 0.0 };
        }
        if !found_start {
            let mut acc = 0.0f32;
            for &h in &heights[..start] {
                acc += h + gap;
            }
            top_spacer = acc;
        }

        let mut end = start + 1;
        let mut cur_y = pad_top + top_spacer + heights[start];
        while end < n {
            let next_block_top = cur_y + gap;
            if next_block_top < win_bot {
                cur_y = next_block_top + heights[end];
                end += 1;
            } else {
                break;
            }
        }

        let bottom_spacer = if end >= n {
            0.0
        } else {
            let mut rem = gap;
            let tail = &heights[end..];
            for (offset, &h) in tail.iter().enumerate() {
                rem += h;
                if offset + 1 < tail.len() {
                    rem += gap;
                }
            }
            rem
        };

        VisibleBlockSlice {
            start,
            end,
            top_spacer,
            bottom_spacer,
            total_height,
        }
    }

    fn mounted_span(heights: &[f32], gap: f32, start: usize, end: usize) -> f32 {
        if start >= end {
            return 0.0;
        }
        let sum: f32 = heights[start..end].iter().copied().sum();
        let internal_gaps = gap * ((end - start - 1) as f32);
        sum + internal_gaps
    }

    fn sample_heights(count: usize) -> Vec<f32> {
        (0..count).map(|i| 28.0 + ((i * 37) % 140) as f32).collect()
    }

    #[test]
    fn visible_slice_matches_naive_linear_scan_across_sizes_and_offsets() {
        let sizes = [0usize, 1, 5, 50, 500];
        let gaps = [0.0f32, 12.0];
        let pad_top = 32.0f32;
        let viewport_h = 720.0f32;
        let overscan_above = 600.0f32;
        let overscan_below = 800.0f32;
        let fallback_window = 2400.0f32;

        for &gap in &gaps {
            for &count in &sizes {
                let heights = sample_heights(count);
                let index = BlockHeightIndex::from_heights(heights.clone(), gap, pad_top);
                let total = index.total_height();

                let offsets = [
                    0.0,
                    16.0,
                    pad_top,
                    total * 0.25,
                    total * 0.5,
                    total * 0.75,
                    (total - viewport_h).max(0.0),
                    total,
                    total + 5000.0,
                ];

                for &scroll_y in &offsets {
                    let fast = index.visible_slice(
                        scroll_y,
                        viewport_h,
                        overscan_above,
                        overscan_below,
                        fallback_window,
                    );
                    let expected = naive_visible_slice(
                        &heights,
                        gap,
                        pad_top,
                        scroll_y,
                        viewport_h,
                        overscan_above,
                        overscan_below,
                        fallback_window,
                    );

                    assert_eq!(
                        fast.start, expected.start,
                        "start mismatch: count={count} gap={gap} scroll_y={scroll_y}"
                    );
                    assert_eq!(
                        fast.end, expected.end,
                        "end mismatch: count={count} gap={gap} scroll_y={scroll_y}"
                    );
                    assert!(
                        (fast.top_spacer - expected.top_spacer).abs() < 0.05,
                        "top_spacer mismatch: fast={} expected={} count={count} gap={gap} scroll_y={scroll_y}",
                        fast.top_spacer,
                        expected.top_spacer
                    );
                    assert!(
                        (fast.bottom_spacer - expected.bottom_spacer).abs() < 0.05,
                        "bottom_spacer mismatch: fast={} expected={} count={count} gap={gap} scroll_y={scroll_y}",
                        fast.bottom_spacer,
                        expected.bottom_spacer
                    );
                    assert!(
                        (fast.total_height - expected.total_height).abs() < 0.05,
                        "total_height mismatch: fast={} expected={}",
                        fast.total_height,
                        expected.total_height
                    );

                    // Exact scroll height invariance: top_spacer + mounted + bottom_spacer == total_height.
                    let mounted = mounted_span(&heights, gap, fast.start, fast.end);
                    let reconstructed = fast.top_spacer + mounted + fast.bottom_spacer;
                    assert!(
                        (reconstructed - fast.total_height).abs() < 0.05,
                        "height invariance broken: {reconstructed} != {} (count={count}, gap={gap}, scroll={scroll_y})",
                        fast.total_height
                    );
                }
            }
        }
    }

    #[test]
    fn unmeasured_viewport_uses_fallback_window_and_handles_edge_inputs() {
        let heights = sample_heights(120);
        let index = BlockHeightIndex::from_heights(heights.clone(), 0.0, 32.0);

        let unmeasured = index.visible_slice(0.0, 0.0, 600.0, 800.0, 2400.0);
        let explicit = index.visible_slice(0.0, 2400.0, 600.0, 800.0, 2400.0);
        assert_eq!(unmeasured, explicit);

        let nan_inputs = index.visible_slice(f32::NAN, f32::NAN, -10.0, f32::INFINITY, 2400.0);
        assert_eq!(nan_inputs.start, 0);
        assert!(nan_inputs.end >= 1);
        assert_eq!(nan_inputs.top_spacer, 0.0);

        let empty = BlockHeightIndex::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.total_height(), 0.0);
        assert_eq!(empty.block_top(0), None);
        assert_eq!(empty.block_height(0), None);
        assert_eq!(
            empty.visible_slice(100.0, 800.0, 600.0, 800.0, 2400.0),
            VisibleBlockSlice {
                start: 0,
                end: 0,
                top_spacer: 0.0,
                bottom_spacer: 0.0,
                total_height: 0.0,
            }
        );
    }

    #[test]
    fn partial_update_measured_heights_matches_full_rebuild() {
        let mut heights = sample_heights(200);
        let gap = 14.0;
        let pad_top = 32.0;
        let mut index = BlockHeightIndex::from_heights(heights.clone(), gap, pad_top);

        // Below-tolerance and out-of-bounds updates must be no-ops.
        assert!(!index.update_measured_heights(
            &[
                (10, heights[10] + 0.4),
                (999, 50.0),
                (5, f32::NAN),
                (6, -5.0)
            ],
            0.5,
        ));

        // Update only late blocks first (tests suffix-only prefix recomputation).
        let late_updates = [(150usize, 310.0f32), (175, 42.5), (199, 180.0)];
        assert!(index.update_measured_heights(&late_updates, 0.5));
        for &(i, h) in &late_updates {
            heights[i] = h;
        }
        let rebuilt_late = BlockHeightIndex::from_heights(heights.clone(), gap, pad_top);
        assert_eq!(index.prefix_tops().len(), rebuilt_late.prefix_tops().len());
        for (a, b) in index
            .prefix_tops()
            .iter()
            .zip(rebuilt_late.prefix_tops().iter())
        {
            assert!(
                (a - b).abs() < 1e-3,
                "prefix mismatch after late update: {a} vs {b}"
            );
        }

        // Now update an early block and verify full parity again.
        let early_updates = [(3usize, 500.0f32), (42, 18.0)];
        assert!(index.update_measured_heights(&early_updates, 0.5));
        for &(i, h) in &early_updates {
            heights[i] = h;
        }
        let rebuilt_early = BlockHeightIndex::from_heights(heights.clone(), gap, pad_top);
        for (i, &expected_h) in heights.iter().enumerate() {
            let t_inc = index.block_top(i).expect("in-bounds block_top");
            let t_full = rebuilt_early.block_top(i).expect("in-bounds block_top");
            assert!(
                (t_inc - t_full).abs() < 1e-3,
                "block_top({i}): {t_inc} vs {t_full}"
            );
            assert_eq!(index.block_height(i), Some(expected_h));
        }
        assert!((index.total_height() - rebuilt_early.total_height()).abs() < 1e-3);
        assert_eq!(
            index.visible_slice(4200.0, 800.0, 600.0, 800.0, 2400.0),
            rebuilt_early.visible_slice(4200.0, 800.0, 600.0, 800.0, 2400.0)
        );
    }

    #[test]
    fn delta_above_scroll_compensates_only_blocks_above_viewport() {
        let old_heights = vec![100.0, 100.0, 100.0, 100.0, 100.0];
        let pad_top = 32.0;
        let mut index = BlockHeightIndex::from_heights(old_heights.clone(), 0.0, pad_top);
        // Old block bottoms: [132, 232, 332, 432, 532].
        // With scroll_y = 250.0, blocks 0 (bot 132) and 1 (bot 232) are above viewport;
        // block 2 (bot 332) straddles scroll_y and must NOT be counted.
        let updates = [(0usize, 140.0f32), (1, 80.0), (2, 250.0), (4, 300.0)];
        let (changed, inline_delta) =
            index.update_measured_heights_with_scroll_delta(&updates, 0.5, 250.0);
        assert!(changed);
        // Expected delta above scroll_y=250: (140 - 100) + (80 - 100) = +20.0.
        assert!((inline_delta - 20.0).abs() < 1e-3);

        let helper_delta = index.delta_above_scroll(&old_heights, 250.0);
        assert!((helper_delta - 20.0).abs() < 1e-3);

        // At scroll_y <= 1.0 (top of document), no compensation is applied.
        assert_eq!(index.delta_above_scroll(&old_heights, 0.0), 0.0);
        assert_eq!(index.delta_above_scroll(&old_heights, 1.0), 0.0);
    }

    #[test]
    fn spacer_invariance_holds_at_every_block_boundary() {
        let heights = vec![45.0, 120.0, 80.0, 210.0, 60.0, 95.0, 150.0];
        for gap in [0.0f32, 18.0] {
            let index = BlockHeightIndex::from_heights(heights.clone(), gap, 32.0);
            for i in 0..heights.len() {
                let top = index.block_top(i).expect("block top");
                let bot = index.block_bottom(i).expect("block bottom");
                for &scroll_y in &[top - 1.0, top, top + 0.5, bot - 0.5, bot, bot + 1.0] {
                    let s = index.visible_slice(scroll_y, 180.0, 0.0, 0.0, 180.0);
                    let mounted = mounted_span(&heights, gap, s.start, s.end);
                    assert!(
                        ((s.top_spacer + mounted + s.bottom_spacer) - s.total_height).abs() < 1e-3,
                        "invariance failed at scroll_y={scroll_y}, gap={gap}: {s:?}"
                    );
                }
            }
        }
    }
}
