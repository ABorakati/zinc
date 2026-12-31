//! Reader controls: scroll modes, spreads, fit, zoom/navigation keys, position
//! memory, page operations written into the PDF file, and printing.
//!
//! These are the behaviours of the old reader's View menu and keyboard handling
//! (`gpui-ui/src/reader/core/layout.ts`, `layoutui.tsx`, `pageops.ts`,
//! `Reader.tsx`), kept in pure functions so the reader view only wires them up.
//!
//! ## Scroll modes (View menu; default in Settings › Reader)
//! * vertical: one unit per row, rows stacked downwards (the default).
//! * horizontal: one unit per column, columns side by side, scrolled sideways.
//! * wrapped: as many units per row as fit the viewport width.
//! A unit is one page, or with spreads two facing pages: odd pairs pages 1+2,
//! 3+4, …; even keeps page 1 alone and pairs 2+3, 4+5, ….
//!
//! ## Page operations write the PDF FILE, as Zotero does
//! Rotate and Delete Pages edit the document itself, not just the view. A rotate
//! adds quarter turns clockwise to each page's `/Rotate`; a delete removes the
//! pages from the page tree. Both append an incremental update to the original
//! bytes (the original bytes are preserved verbatim, so fonts and images are
//! untouched), then replace the file atomically through a temporary file in the
//! same folder. The caller asks for confirmation and keeps a backup first.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;

#[cfg(not(target_arch = "wasm32"))]
use std::io::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

use hayro::hayro_syntax::object::{Array, Dict, Name, ObjRef, ObjectIdentifier};
use hayro::hayro_syntax::page::Rotation;
use hayro::hayro_syntax::Pdf;

// ------------------------------------------------------------------------------------------------
// 1. Scroll modes and spreads
// ------------------------------------------------------------------------------------------------

/// Page scroll mode, as in the old reader's View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollMode {
    /// One page (or spread) per row, stacked downwards (the default).
    #[default]
    Vertical,
    /// One page (or spread) per column, columns side by side, scrolled sideways.
    Horizontal,
    /// As many pages (or spreads) per row as fit the viewport width.
    Wrapped,
}

impl ScrollMode {
    /// Parse a stored preference (`"vertical"` | `"horizontal"` | `"wrapped"`).
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Self::Horizontal,
            "wrapped" => Self::Wrapped,
            _ => Self::Vertical,
        }
    }

    /// The preference value stored in `reader_sessions.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::Horizontal => "horizontal",
            Self::Wrapped => "wrapped",
        }
    }

    /// Plain-language menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Vertical => "Vertical",
            Self::Horizontal => "Horizontal",
            Self::Wrapped => "Wrapped",
        }
    }

    /// Whether pages scroll sideways.
    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }
}

/// Page spreads, as in the old reader's View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SpreadMode {
    /// One page per unit.
    #[default]
    None,
    /// Pages 1+2, 3+4, … face each other; page 1 is on the right.
    Odd,
    /// Page 1 stands alone, then 2+3, 4+5, … face each other.
    Even,
}

impl SpreadMode {
    /// Parse a stored preference (`"none"` | `"odd"` | `"even"`).
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "odd" | "spread" => Self::Odd,
            "even" => Self::Even,
            _ => Self::None,
        }
    }

    /// The preference value stored in `reader_sessions.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Odd => "odd",
            Self::Even => "even",
        }
    }

    /// Plain-language menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Odd => "Odd",
            Self::Even => "Even",
        }
    }

    /// Whether two pages face each other.
    pub fn is_two_up(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// First page index (0-based) of every unit: one page, or two facing pages.
pub fn unit_starts(n: usize, spread: SpreadMode) -> Vec<usize> {
    let mut starts = Vec::with_capacity(n.div_ceil(2).max(1));
    match spread {
        SpreadMode::None => starts.extend(0..n),
        SpreadMode::Odd => {
            let mut i = 0;
            while i < n {
                starts.push(i);
                i += 2;
            }
        }
        SpreadMode::Even => {
            if n > 0 {
                starts.push(0);
            }
            let mut i = 1;
            while i < n {
                starts.push(i);
                i += 2;
            }
        }
    }
    starts
}

/// The unit (start, end) that contains page `page` (0-based).
pub fn unit_of(n: usize, spread: SpreadMode, page: usize) -> (usize, usize) {
    let starts = unit_starts(n, spread);
    if starts.is_empty() {
        return (0, 0);
    }
    let page = page.min(n.saturating_sub(1));
    let mut k = 0usize;
    while k + 1 < starts.len() && starts[k + 1] <= page {
        k += 1;
    }
    let end = starts.get(k + 1).copied().unwrap_or(n);
    (starts[k], end)
}

// ------------------------------------------------------------------------------------------------
// 2. Layout (positions of every page along the scroll axis)
// ------------------------------------------------------------------------------------------------

/// Where every page sits in the reader's virtualised page list.
#[derive(Debug, Clone, Default)]
pub struct ReaderLayout {
    pub scroll: ScrollMode,
    pub spread: SpreadMode,
    /// Display page indexes of each row (vertical / wrapped: a row of pages;
    /// horizontal: a column of pages), in reading order.
    pub rows: Vec<Vec<usize>>,
    /// Scroll-axis start of every row's content (the first one sits after the
    /// outer padding), then the layout's total length as a last entry. The scroll
    /// axis is vertical for vertical and wrapped scrolling, sideways for horizontal.
    pub starts: Vec<f32>,
    /// Scroll-axis extent of every row's content; padding and gaps excluded.
    pub extents: Vec<f32>,
    /// Sideways offset of every page inside its row (a spread's second page
    /// follows the first plus the spread gap).
    pub page_main: Vec<f32>,
    /// Vertical offset of every page inside its row, centring shorter pages
    /// against the tallest page (of the row; of the whole layout when scrolling sideways).
    pub page_cross: Vec<f32>,
    /// The layout's scroll-axis length, outer padding included at both ends.
    pub total: f32,
    /// Widest row (vertical / wrapped) or tallest column (horizontal).
    pub max_cross: f32,
}

/// Build the reader's page layout.
///
/// * `page_w` / `page_h` are the displayed page sizes in css px (zoom and page
///   rotation applied), by raw page index.
/// * `view_w` is the viewport width in css px (wrapped mode packs rows to it).
/// * `pad` surrounds the whole layout, `gap` separates rows, `spread_gap`
///   separates the two pages of a spread.
#[allow(clippy::too_many_arguments)]
pub fn build_layout(
    n: usize,
    scroll: ScrollMode,
    spread: SpreadMode,
    view_w: f32,
    pad: f32,
    gap: f32,
    spread_gap: f32,
    raw_page: impl Fn(usize) -> usize,
    page_w: impl Fn(usize) -> f32,
    page_h: impl Fn(usize) -> f32,
) -> ReaderLayout {
    let mut layout = ReaderLayout {
        scroll,
        spread,
        ..ReaderLayout::default()
    };
    if n == 0 {
        return layout;
    }
    let starts_unit = unit_starts(n, spread);
    let mut units: Vec<(usize, usize, f32)> = Vec::with_capacity(starts_unit.len());
    for (k, &a) in starts_unit.iter().enumerate() {
        let b = starts_unit.get(k + 1).copied().unwrap_or(n);
        let mut w = 0.0f32;
        for i in a..b {
            w += page_w(raw_page(i)) + if i > a { spread_gap } else { 0.0 };
        }
        units.push((a, b, w));
    }

    // Rows as runs of units: [first unit, end unit).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if scroll == ScrollMode::Wrapped {
        let avail = (view_w - pad * 2.0).max(1.0);
        let mut a = 0usize;
        let mut cur = 0.0f32;
        for k in 0..units.len() {
            let add = (if k > a { gap } else { 0.0 }) + units[k].2;
            if k > a && cur + add > avail + 0.5 {
                runs.push((a, k));
                a = k;
                cur = units[k].2;
            } else {
                cur += add;
            }
        }
        runs.push((a, units.len()));
    } else {
        for k in 0..units.len() {
            runs.push((k, k + 1));
        }
    }

    let rows = runs.len();
    let horizontal = scroll == ScrollMode::Horizontal;
    layout.page_main = vec![0.0; n];
    layout.page_cross = vec![0.0; n];
    layout.starts = vec![0.0; rows + 1];
    layout.extents = vec![0.0; rows];

    // Pass 1: each row's pages along the row, and its width and tallest page.
    // `x` is the position along the row (always sideways); the scroll axis is
    // the row's height for vertical and wrapped scrolling, its width for
    // horizontal scrolling.
    let mut row_sizes: Vec<(f32, f32)> = Vec::with_capacity(rows);
    for &(ka, kb) in &runs {
        let mut x = 0.0f32;
        let mut tallest = 0.0f32;
        let mut row_pages: Vec<usize> = Vec::new();
        for k in ka..kb {
            let (ua, ub, _) = units[k];
            if k > ka {
                x += gap;
            }
            for i in ua..ub {
                if i > ua {
                    x += spread_gap;
                }
                let raw = raw_page(i);
                let w = page_w(raw).max(1.0);
                let h = page_h(raw).max(1.0);
                layout.page_main[i] = x;
                row_pages.push(i);
                x += w;
                tallest = tallest.max(h);
            }
        }
        row_sizes.push((x, tallest));
        layout.rows.push(row_pages);
    }

    // Cross axis: the widest row (vertical, wrapped) or the tallest column
    // (horizontal).
    layout.max_cross = row_sizes
        .iter()
        .map(|&(w, h)| if horizontal { h } else { w })
        .fold(0.0f32, f32::max);

    // Pass 2: stack the rows along the scroll axis and centre shorter pages
    // against the tallest page (of their row, or of the whole layout when
    // scrolling sideways, where every column shares one baseline).
    let mut main = pad;
    for (r, &(row_w, row_h)) in row_sizes.iter().enumerate() {
        let extent = if horizontal { row_w } else { row_h };
        let reference = if horizontal { layout.max_cross } else { row_h };
        for &i in &layout.rows[r] {
            let h = page_h(raw_page(i)).max(1.0);
            layout.page_cross[i] = ((reference - h) / 2.0).max(0.0);
        }
        layout.starts[r] = main;
        layout.extents[r] = extent;
        main += extent;
        if r + 1 < rows {
            main += gap;
        }
    }
    layout.total = main + pad;
    layout.starts[rows] = layout.total;
    layout
}

impl ReaderLayout {
    /// The row whose main-axis range contains `main` (clamped to the layout), in O(log N).
    pub fn row_at(&self, main: f32) -> usize {
        let upper = self.rows.len().min(self.starts.len());
        if upper <= 1 {
            return 0;
        }
        self.starts[1..upper].partition_point(|&next_start| main >= next_start)
    }

    /// Main-axis distance of the row holding `page` (0 when missing).
    pub fn start_of_page(&self, page: usize) -> f32 {
        for (r, row) in self.rows.iter().enumerate() {
            if row.contains(&page) {
                return self.starts[r];
            }
        }
        0.0
    }
}

// ------------------------------------------------------------------------------------------------
// 2b. Cached PDF canvas geometry
// ------------------------------------------------------------------------------------------------

/// CSS pixels per PDF point (`96 / 72`), matching `ReaderView`.
pub const READER_CSS_PER_PT: f32 = 96.0 / 72.0;
/// Minimum rendered page width in CSS px, matching `ReaderView`.
pub const READER_MIN_PAGE_W: f32 = 120.0;
/// Minimum rendered page height in CSS px, matching `ReaderView`.
pub const READER_MIN_PAGE_H: f32 = 160.0;
/// Default horizontal outer canvas padding in CSS px (`CANVAS_PAD_X`).
pub const READER_CANVAS_PAD_X: f32 = 24.0;
/// Default vertical outer canvas padding in CSS px (`CANVAS_PAD_Y`).
pub const READER_CANVAS_PAD_Y: f32 = 16.0;
/// Default gap between consecutive rows/columns in CSS px (`PAGE_GAP`).
pub const READER_PAGE_GAP: f32 = 12.0;
/// Default gap between facing pages inside a spread in CSS px (`SPREAD_GAP`).
pub const READER_SPREAD_GAP: f32 = 14.0;

/// Compute the displayed `(width, height)` in CSS px for a page whose rotated PDF dimensions are
/// `(pt_w, pt_h)` at `zoom`, matching `ReaderView`'s rounding and minimum-size clamping.
#[inline]
pub fn page_display_size(pt_w: f32, pt_h: f32, zoom: f32) -> (f32, f32) {
    let safe_zoom = if zoom.is_finite() { zoom.max(0.0) } else { 1.0 };
    let safe_w = if pt_w.is_finite() { pt_w } else { 612.0 };
    let safe_h = if pt_h.is_finite() { pt_h } else { 792.0 };
    (
        (safe_w * READER_CSS_PER_PT * safe_zoom)
            .round()
            .max(READER_MIN_PAGE_W),
        (safe_h * READER_CSS_PER_PT * safe_zoom)
            .round()
            .max(READER_MIN_PAGE_H),
    )
}

/// Quantize a zoom factor to hundredths (`1.0` -> `100`, `1.25` -> `125`) for stable cache keys.
#[inline]
pub fn zoom_to_hundredths(zoom: f32) -> u32 {
    if zoom.is_finite() && zoom > 0.0 {
        (zoom * 100.0).round().clamp(0.0, u32::MAX as f32) as u32
    } else {
        0
    }
}

/// Outer padding and inter-page spacing used by the PDF canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasSpacing {
    /// Horizontal outer canvas padding (`CANVAS_PAD_X`).
    pub pad_x: f32,
    /// Vertical outer canvas padding (`CANVAS_PAD_Y`).
    pub pad_y: f32,
    /// Gap between consecutive rows (vertical/wrapped) or columns (horizontal) (`PAGE_GAP`).
    pub page_gap: f32,
    /// Gap between facing pages inside a spread (`SPREAD_GAP`).
    pub spread_gap: f32,
}

impl Default for CanvasSpacing {
    fn default() -> Self {
        Self::READER_DEFAULT
    }
}

impl CanvasSpacing {
    /// Spacing constants matching `ReaderView` (`24 / 16 / 12 / 14`).
    pub const READER_DEFAULT: Self = Self {
        pad_x: READER_CANVAS_PAD_X,
        pad_y: READER_CANVAS_PAD_Y,
        page_gap: READER_PAGE_GAP,
        spread_gap: READER_SPREAD_GAP,
    };

    #[inline]
    fn bits(self) -> [u32; 4] {
        [
            self.pad_x.to_bits(),
            self.pad_y.to_bits(),
            self.page_gap.to_bits(),
            self.spread_gap.to_bits(),
        ]
    }
}

/// View-mode and viewport inputs for building or looking up cached PDF canvas geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasLayoutParams {
    pub spread_mode: SpreadMode,
    pub scroll_mode: ScrollMode,
    pub zoom: f32,
    pub view_w: f32,
    pub spacing: CanvasSpacing,
}

/// Cache key identifying all inputs that affect PDF canvas row grouping and geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanvasGeometryKey {
    pub page_order_len: usize,
    pub page_dims_hash: u64,
    pub rotations_hash: u64,
    pub spread_mode: SpreadMode,
    pub scroll_mode: ScrollMode,
    pub zoom_hundredths: u32,
    /// Rounded viewport width in CSS px when `scroll_mode == ScrollMode::Wrapped`, else `0`.
    pub wrap_width_px: u32,
}

impl CanvasGeometryKey {
    /// Whether `other` lays out the same pages in the same modes and differs only in scale (the
    /// zoom, or the width wrapped rows fill), so a spot in one maps onto the other.
    pub fn same_pages_rescaled(&self, other: &Self) -> bool {
        self != other
            && self.page_order_len == other.page_order_len
            && self.page_dims_hash == other.page_dims_hash
            && self.rotations_hash == other.rotations_hash
            && self.spread_mode == other.spread_mode
            && self.scroll_mode == other.scroll_mode
    }

    /// Build a cache key from precomputed dimension and rotation fingerprints.
    pub fn from_hashes(
        page_order_len: usize,
        page_dims_hash: u64,
        rotations_hash: u64,
        params: CanvasLayoutParams,
    ) -> Self {
        let wrap_width_px =
            if params.scroll_mode == ScrollMode::Wrapped && params.view_w.is_finite() {
                params.view_w.max(0.0).round().clamp(0.0, u32::MAX as f32) as u32
            } else {
                0
            };
        Self {
            page_order_len,
            page_dims_hash,
            rotations_hash,
            spread_mode: params.spread_mode,
            scroll_mode: params.scroll_mode,
            zoom_hundredths: zoom_to_hundredths(params.zoom),
            wrap_width_px,
        }
    }

    /// Fingerprint display-ordered page dimensions and rotations in zero heap allocations.
    pub fn compute(
        page_order_len: usize,
        params: CanvasLayoutParams,
        raw_page: impl Fn(usize) -> usize,
        page_rotation: impl Fn(usize) -> u16,
        rotated_pt_dims: impl Fn(usize, u16) -> (f32, f32),
    ) -> Self {
        let mut dims_hasher = DefaultHasher::new();
        let mut rots_hasher = DefaultHasher::new();
        page_order_len.hash(&mut dims_hasher);
        page_order_len.hash(&mut rots_hasher);
        for disp_idx in 0..page_order_len {
            let raw_p = raw_page(disp_idx);
            let rot = page_rotation(raw_p) % 360;
            let (pw, ph) = rotated_pt_dims(raw_p, rot);
            raw_p.hash(&mut dims_hasher);
            pw.to_bits().hash(&mut dims_hasher);
            ph.to_bits().hash(&mut dims_hasher);
            raw_p.hash(&mut rots_hasher);
            rot.hash(&mut rots_hasher);
        }
        Self::from_hashes(
            page_order_len,
            dims_hasher.finish(),
            rots_hasher.finish(),
            params,
        )
    }
}

/// Cached PDF canvas geometry reused across scroll frames.
///
/// Mirrors `ReaderView::render_pdf_canvas`:
/// - Vertical / Wrapped: rows stack vertically starting at `pad_y`, separated by `page_gap`; each
///   row's main-axis height is the tallest page in that row.
/// - Horizontal: columns stack sideways starting at `pad_x`, separated by `page_gap`; each
///   column's main-axis width is the widest page in that column (matching `flex_col()` spread
///   columns in `ReaderView`).
#[derive(Debug, Clone, Default)]
pub struct CachedCanvasGeometry {
    pub scroll_mode: ScrollMode,
    pub spread_mode: SpreadMode,
    /// Display page indices in each visual row (vertical/wrapped) or column (horizontal).
    pub rows: Vec<Vec<usize>>,
    /// Main-axis start coordinate (CSS px, including outer canvas padding) of each row/column.
    pub row_tops: Vec<f32>,
    /// Main-axis extent (CSS px) of each row/column (tallest page vertically, widest horizontally).
    pub row_heights: Vec<f32>,
    /// Per-raw-page `(row_main_start, disp_w, disp_h)` in CSS px.
    pub page_layout: HashMap<usize, (f32, f32, f32)>,
    /// Total scroll-axis content extent in CSS px, including outer padding at both ends.
    pub total_extent: f32,
    /// Outer padding along the main scroll axis (`pad_x` when horizontal, `pad_y` otherwise).
    pub pad_main: f32,
    /// Gap between consecutive rows/columns along the main scroll axis.
    pub page_gap: f32,
}

impl CachedCanvasGeometry {
    /// Return the row index whose midpoint cutoff (`row_tops[i] + row_heights[i] + page_gap * 0.5`)
    /// is at or after `probe_main` (clamped to the last row), in O(log N).
    ///
    /// Matches `ReaderView`'s scroll-to-`current_page` probe loop exactly.
    pub fn row_at_probe(&self, probe_main: f32) -> Option<usize> {
        let n = self.rows.len().min(self.row_tops.len());
        if n == 0 {
            return None;
        }
        if !probe_main.is_finite() {
            return Some(0);
        }
        let idx = self.row_tops[1..n]
            .partition_point(|&next_top| next_top < probe_main + self.page_gap * 0.5);
        Some(idx)
    }

    /// Return the half-open range `start..end` of rows intersecting `[scroll_lo, scroll_hi]`
    /// (`row_bottom >= scroll_lo && row_top <= scroll_hi`), in O(log N).
    pub fn visible_row_range(&self, scroll_lo: f32, scroll_hi: f32) -> Range<usize> {
        let n = self
            .rows
            .len()
            .min(self.row_tops.len())
            .min(self.row_heights.len());
        if n == 0 || !scroll_lo.is_finite() || !scroll_hi.is_finite() || scroll_hi < scroll_lo {
            return 0..0;
        }
        let mut start =
            self.row_tops[1..n].partition_point(|&next_top| next_top < scroll_lo + self.page_gap);
        if start == n - 1 && self.row_tops[start] + self.row_heights[start] < scroll_lo {
            start = n;
        }
        let end = self.row_tops[..n].partition_point(|&top| top <= scroll_hi);
        if start >= end {
            0..0
        } else {
            start..end
        }
    }

    /// Find the row containing `disp_page` in O(log N) using display-page monotonicity.
    pub fn row_of_display_page(&self, disp_page: usize) -> Option<usize> {
        let idx = self
            .rows
            .partition_point(|row| row.last().is_some_and(|&last| last < disp_page));
        self.rows
            .get(idx)
            .filter(|row| row.contains(&disp_page))
            .map(|_| idx)
    }

    /// The spot in the document at main-axis coordinate `content_main` (the scroll offset plus
    /// the distance into the viewport), in a form that survives a zoom change.
    pub fn anchor_at(&self, content_main: f32) -> Option<CanvasAnchor> {
        let n = self
            .rows
            .len()
            .min(self.row_tops.len())
            .min(self.row_heights.len());
        if n == 0 || !content_main.is_finite() {
            return None;
        }
        // The last row starting at or before the spot; row 0 for the leading padding.
        let idx = self.row_tops[..n]
            .partition_point(|&top| top <= content_main)
            .saturating_sub(1);
        let top = self.row_tops[idx];
        let extent = self.row_heights[idx].max(1.0);
        let frac = ((content_main - top) / extent).clamp(0.0, 1.0);
        Some(CanvasAnchor {
            disp_page: *self.rows[idx].first()?,
            frac,
            extra_px: content_main - (top + frac * extent),
        })
    }

    /// Main-axis coordinate of `anchor` in this geometry: the inverse of [`Self::anchor_at`].
    pub fn main_for_anchor(&self, anchor: CanvasAnchor) -> Option<f32> {
        let idx = self.row_of_display_page(anchor.disp_page)?;
        let top = *self.row_tops.get(idx)?;
        let extent = self.row_heights.get(idx)?.max(1.0);
        Some(top + anchor.frac * extent + anchor.extra_px)
    }

    /// Scroll offset that puts `anchor` `viewport_offset` px from the viewport's leading edge,
    /// kept within the scrollable range for a viewport `viewport_main` px long.
    pub fn scroll_for_anchor(
        &self,
        anchor: CanvasAnchor,
        viewport_offset: f32,
        viewport_main: f32,
    ) -> Option<f32> {
        let main = self.main_for_anchor(anchor)?;
        let max_scroll = (self.total_extent - viewport_main.max(0.0)).max(0.0);
        let scroll = main - viewport_offset;
        scroll.is_finite().then(|| scroll.clamp(0.0, max_scroll))
    }
}

/// Zoom step for one notch of Ctrl + wheel (Cmd + wheel on macOS).
pub const WHEEL_ZOOM_STEP: f32 = 1.1;
/// Touchpad travel (px) that zooms as much as one wheel notch.
pub const WHEEL_ZOOM_PX_PER_NOTCH: f32 = 40.0;

/// Zoom factor for a Ctrl/Cmd + wheel step, or `None` when it does not move vertically.
///
/// `dy` is the event's vertical delta: wheel notches (`lines`) or touchpad pixels. Positive is
/// the wheel turned away from you, which zooms in, as in the image viewer and most apps. A
/// touchpad sends many small steps, so it zooms by distance rather than per step.
pub fn wheel_zoom_factor(dy: f32, lines: bool) -> Option<f32> {
    if !dy.is_finite() || dy == 0.0 {
        return None;
    }
    let notches = if lines {
        dy
    } else {
        dy / WHEEL_ZOOM_PX_PER_NOTCH
    };
    Some(WHEEL_ZOOM_STEP.powf(notches.clamp(-3.0, 3.0)))
}

/// Maximum single-event trackpad pinch delta clamped before exponentiation.
pub const PINCH_ZOOM_MAX_DELTA: f32 = 0.6;

/// Zoom factor for a trackpad pinch gesture delta, or `None` when the delta is zero or non-finite.
///
/// Maps `delta` via `delta.clamp(-0.6, 0.6).exp()`: for small trackpad increments `exp(d) ≈ 1 + d`,
/// opposite pinches cancel cleanly (`f(d) * f(-d) == 1.0`), and extreme negative bursts stay
/// strictly positive.
pub fn pinch_zoom_factor(delta: f32) -> Option<f32> {
    if !delta.is_finite() || delta == 0.0 {
        return None;
    }
    Some(
        delta
            .clamp(-PINCH_ZOOM_MAX_DELTA, PINCH_ZOOM_MAX_DELTA)
            .exp(),
    )
}

/// A spot in the PDF canvas that stays put on screen while the zoom changes.
///
/// It is tied to a page rather than a pixel offset, so the same text stays under the viewport
/// centre (or the pointer) when every page grows or shrinks, and when wrapped rows regroup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasAnchor {
    /// First display page of the row (column, when horizontal) holding the spot.
    pub disp_page: usize,
    /// How far along that row the spot is, as a fraction of its main-axis extent (`0..=1`).
    pub frac: f32,
    /// Pixels beyond `frac` of the row: non-zero only in the outer padding or the gap after a
    /// row, which keep their size at every zoom.
    pub extra_px: f32,
}

/// Per-reader cache for [`CachedCanvasGeometry`], keyed by [`CanvasGeometryKey`].
#[derive(Debug, Clone, Default)]
pub struct PdfCanvasLayoutCache {
    key: Option<CanvasGeometryKey>,
    spacing_bits: [u32; 4],
    geometry: CachedCanvasGeometry,
    recompute_count: u64,
}

impl PdfCanvasLayoutCache {
    /// Create an empty canvas layout cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Force the next lookup to recompute geometry.
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Currently cached key, if populated.
    #[inline]
    pub fn key(&self) -> Option<CanvasGeometryKey> {
        self.key
    }

    /// Currently cached geometry, if populated.
    #[inline]
    pub fn cached(&self) -> Option<&CachedCanvasGeometry> {
        self.key.map(|_| &self.geometry)
    }

    /// Number of full layout computations performed since creation (useful for tests/telemetry).
    #[inline]
    pub fn recompute_count(&self) -> u64 {
        self.recompute_count
    }

    /// Return cached PDF canvas geometry or recompute it when any input in [`CanvasGeometryKey`]
    /// or [`CanvasSpacing`] changes.
    pub fn get_or_compute(
        &mut self,
        page_order_len: usize,
        params: CanvasLayoutParams,
        raw_page: impl Fn(usize) -> usize,
        page_rotation: impl Fn(usize) -> u16,
        rotated_pt_dims: impl Fn(usize, u16) -> (f32, f32),
    ) -> &CachedCanvasGeometry {
        let key = CanvasGeometryKey::compute(
            page_order_len,
            params,
            &raw_page,
            &page_rotation,
            &rotated_pt_dims,
        );
        self.get_or_compute_with_key(key, params, raw_page, page_rotation, rotated_pt_dims)
    }

    /// Return cached PDF canvas geometry using a precomputed [`CanvasGeometryKey`] for an O(1)
    /// cache-hit check without invoking the page closures.
    pub fn get_or_compute_with_key(
        &mut self,
        key: CanvasGeometryKey,
        params: CanvasLayoutParams,
        raw_page: impl Fn(usize) -> usize,
        page_rotation: impl Fn(usize) -> u16,
        rotated_pt_dims: impl Fn(usize, u16) -> (f32, f32),
    ) -> &CachedCanvasGeometry {
        let spacing_bits = params.spacing.bits();
        if self.key == Some(key) && self.spacing_bits == spacing_bits {
            return &self.geometry;
        }

        let count = key.page_order_len;
        let horizontal = key.scroll_mode.is_horizontal();
        let pad_main = if horizontal {
            params.spacing.pad_x
        } else {
            params.spacing.pad_y
        };
        let page_gap = params.spacing.page_gap;

        if count == 0 {
            self.geometry = CachedCanvasGeometry {
                scroll_mode: key.scroll_mode,
                spread_mode: key.spread_mode,
                rows: Vec::new(),
                row_tops: Vec::new(),
                row_heights: Vec::new(),
                page_layout: HashMap::new(),
                total_extent: 0.0,
                pad_main,
                page_gap,
            };
            self.key = Some(key);
            self.spacing_bits = spacing_bits;
            self.recompute_count = self.recompute_count.saturating_add(1);
            return &self.geometry;
        }

        // Compute display dimensions once per display page (avoids double lookup per scroll frame).
        let disp_dims: Vec<(usize, f32, f32)> = (0..count)
            .map(|disp_idx| {
                let raw_p = raw_page(disp_idx);
                let rot = page_rotation(raw_p) % 360;
                let (pw, ph) = rotated_pt_dims(raw_p, rot);
                let (disp_w, disp_h) = page_display_size(pw, ph, params.zoom);
                (raw_p, disp_w, disp_h)
            })
            .collect();

        let rows = build_layout(
            count,
            key.scroll_mode,
            key.spread_mode,
            params.view_w,
            params.spacing.pad_x,
            page_gap,
            params.spacing.spread_gap,
            |display| display,
            |display| disp_dims.get(display).map_or(READER_MIN_PAGE_W, |d| d.1),
            |display| disp_dims.get(display).map_or(READER_MIN_PAGE_H, |d| d.2),
        )
        .rows;

        let mut row_tops = Vec::with_capacity(rows.len());
        let mut row_heights = Vec::with_capacity(rows.len());
        let mut page_layout = HashMap::with_capacity(count);
        let mut main_acc = pad_main;

        for row in &rows {
            row_tops.push(main_acc);
            let mut max_main = 0.0f32;
            for &disp_idx in row {
                if let Some(&(raw_p, disp_w, disp_h)) = disp_dims.get(disp_idx) {
                    page_layout.insert(raw_p, (main_acc, disp_w, disp_h));
                    max_main = max_main.max(if horizontal { disp_w } else { disp_h });
                }
            }
            row_heights.push(max_main);
            main_acc += max_main + page_gap;
        }

        let total_extent = if rows.is_empty() {
            0.0
        } else {
            (main_acc - page_gap) + pad_main
        };

        self.geometry = CachedCanvasGeometry {
            scroll_mode: key.scroll_mode,
            spread_mode: key.spread_mode,
            rows,
            row_tops,
            row_heights,
            page_layout,
            total_extent,
            pad_main,
            page_gap,
        };
        self.key = Some(key);
        self.spacing_bits = spacing_bits;
        self.recompute_count = self.recompute_count.saturating_add(1);
        &self.geometry
    }
}

// ------------------------------------------------------------------------------------------------
// 3. Fit and navigation keys
// ------------------------------------------------------------------------------------------------

/// Zoom preset chosen from the toolbar or the View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Every page fits the viewer width.
    Width,
    /// A whole page (or spread) is visible.
    Page,
    /// Actual size (100%).
    Actual,
}

/// A reader key, resolved from a keystroke for `on_key_down`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderKey {
    /// Scroll forward / back by 90% of the viewport (Space, Shift+Space, PageUp, PageDown).
    ScrollPages(isize),
    /// Scroll by a small step (arrows).
    ScrollStep(isize),
    /// First / last row (Home, End).
    FirstRow,
    LastRow,
    /// Next / previous page or spread (Alt+Up / Alt+Down, PgUp / PgDn fallback).
    StepPage(isize),
    /// Ctrl/Cmd with +, =, -, 0 (zoom in, zoom out, fit width).
    ZoomIn,
    ZoomOut,
    FitWidth,
    /// Ctrl/Cmd with [ or ] (all pages; Shift: the current page only).
    RotateDoc(i16),
    RotatePage(i16),
    /// Ctrl/Cmd+G, Ctrl/Cmd+Shift+G (next / previous match).
    FindNext,
    FindPrevious,
    /// Ctrl/Cmd+P.
    Print,
    /// Ctrl/Cmd+C (copy the selection).
    Copy,
}

/// Resolve a keystroke into a reader key, or `None` when it is not a reader key.
///
/// `mods` carries Ctrl or Cmd, Shift and Alt. The caller handles find and the
/// Reading View first, so this only covers navigation, zoom and page operations.
pub fn reader_key(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<ReaderKey> {
    let k = key.to_ascii_lowercase();
    if ctrl {
        return match k.as_str() {
            "=" | "+" | "plus" | "equal" | "equals" | "add" | "kp_add" | "numpad_add" => {
                Some(ReaderKey::ZoomIn)
            }
            "-" | "minus" | "_" | "subtract" | "kp_subtract" | "numpad_subtract" => {
                Some(ReaderKey::ZoomOut)
            }
            "0" => Some(ReaderKey::FitWidth),
            "]" => Some(if shift {
                ReaderKey::RotatePage(90)
            } else {
                ReaderKey::RotateDoc(90)
            }),
            "[" => Some(if shift {
                ReaderKey::RotatePage(-90)
            } else {
                ReaderKey::RotateDoc(-90)
            }),
            "g" => Some(if shift {
                ReaderKey::FindPrevious
            } else {
                ReaderKey::FindNext
            }),
            "p" => Some(ReaderKey::Print),
            "c" => Some(ReaderKey::Copy),
            _ => None,
        };
    }
    if alt {
        return match k.as_str() {
            "up" => Some(ReaderKey::StepPage(-1)),
            "down" => Some(ReaderKey::StepPage(1)),
            _ => None,
        };
    }
    match k.as_str() {
        "+" | "=" | "plus" | "equal" | "equals" | "add" | "kp_add" | "numpad_add" => {
            Some(ReaderKey::ZoomIn)
        }
        "-" | "minus" | "_" | "subtract" | "kp_subtract" | "numpad_subtract" => {
            Some(ReaderKey::ZoomOut)
        }
        "space" => Some(ReaderKey::ScrollPages(if shift { -1 } else { 1 })),
        "pagedown" => Some(ReaderKey::ScrollPages(1)),
        "pageup" => Some(ReaderKey::ScrollPages(-1)),
        "home" => Some(ReaderKey::FirstRow),
        "end" => Some(ReaderKey::LastRow),
        "down" => Some(ReaderKey::ScrollStep(1)),
        "up" => Some(ReaderKey::ScrollStep(-1)),
        "right" => Some(ReaderKey::ScrollStep(1)),
        "left" => Some(ReaderKey::ScrollStep(-1)),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------
// 4. Page operations written into the PDF file
// ------------------------------------------------------------------------------------------------

/// The page's own rotation in degrees, from its `/Rotate` entry.
pub fn page_rotation_degrees(pdf: &Pdf, page_index: usize) -> u16 {
    match pdf.pages().get(page_index).map(|p| p.rotation()) {
        Some(Rotation::Horizontal) => 90,
        Some(Rotation::Flipped) => 180,
        Some(Rotation::FlippedHorizontal) => 270,
        _ => 0,
    }
}

/// Every page's own rotation in degrees, or `None` when the PDF cannot be read.
pub fn pdf_page_rotations(bytes: &[u8]) -> Option<Vec<u16>> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec())).ok()?;
    Some(
        (0..pdf.pages().len())
            .map(|i| page_rotation_degrees(&pdf, i))
            .collect(),
    )
}

/// The PDF's page count, or `None` when the file cannot be read.
pub fn pdf_page_count(bytes: &[u8]) -> Option<usize> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec())).ok()?;
    Some(pdf.pages().len())
}

fn root_identifier(pdf: &Pdf) -> ObjectIdentifier {
    pdf.xref().root_id()
}

/// Every page's indirect object reference, in display order.
fn page_refs(pdf: &Pdf) -> Result<Vec<ObjRef>, String> {
    let mut out = Vec::with_capacity(pdf.pages().len());
    for (i, page) in pdf.pages().iter().enumerate() {
        let id = page
            .raw()
            .obj_id()
            .ok_or_else(|| format!("page {} is not an indirect object", i + 1))?;
        out.push(id.into());
    }
    if out.is_empty() {
        return Err("the PDF has no pages".to_owned());
    }
    Ok(out)
}

/// One dictionary entry, key and serialized value, in document order.
type DictEntry = (String, String);

fn dict_entries(dict: &Dict<'_>) -> Vec<DictEntry> {
    dict.entries()
        .map(|(key, value)| (key.as_str().to_owned(), value.to_string()))
        .collect()
}

fn serialize_dict(entries: &[DictEntry]) -> String {
    let mut out = String::with_capacity(entries.len() * 24 + 4);
    out.push_str("<<");
    for (key, value) in entries {
        out.push('/');
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    }
    out.push_str(">>");
    out
}

fn set_entry(entries: &mut Vec<DictEntry>, key: &str, value: Option<String>) {
    entries.retain(|(k, _)| k != key);
    if let Some(value) = value {
        entries.push((key.to_owned(), value));
    }
}

fn get_int(dict: &Dict<'_>, key: &[u8]) -> Option<i64> {
    dict.get::<i32>(key).map(i64::from)
}

/// The start offset of the file's last cross-reference section, from `startxref`.
fn last_startxref(bytes: &[u8]) -> Option<usize> {
    let needle = b"startxref";
    let mut i = bytes.len();
    let mut found = None;
    while i >= needle.len() {
        if &bytes[i - needle.len()..i] == needle {
            found = Some(i - needle.len());
            break;
        }
        i -= 1;
    }
    let tail = std::str::from_utf8(&bytes[found?..]).ok()?;
    let rest = tail.strip_prefix("startxref")?;
    rest.split_whitespace().next()?.parse::<usize>().ok()
}

/// Highest object number defined in `bytes` (`N G obj`), so the incremental
/// update's `/Size` always covers the whole file, even objects it leaves alone.
fn max_object_number(bytes: &[u8]) -> u32 {
    let mut max = 0u32;
    let mut last_number: Option<u32> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if let Ok(n) = std::str::from_utf8(&bytes[start..i])
                    .unwrap_or("")
                    .parse::<u32>()
                {
                    last_number = Some(n);
                }
            }
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                // Skip literal strings, so "obj" inside them is never an object header.
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                last_number = None;
            }
            b'o' if bytes.len() >= i + 3 && &bytes[i..i + 3] == b"obj" => {
                if let Some(n) = last_number.take() {
                    max = max.max(n);
                }
                i += 3;
            }
            _ => {
                if !bytes[i].is_ascii_whitespace() {
                    last_number = None;
                }
                i += 1;
            }
        }
    }
    max
}

/// Append `objects` (object number, generation, serialized body) to `bytes` as
/// one incremental update whose `/Prev` points at the existing cross-reference
/// section. The original bytes stay verbatim, so fonts, images and everything
/// else are preserved exactly.
fn append_incremental_update(
    bytes: &[u8],
    root: ObjectIdentifier,
    objects: &[(u32, u16, String)],
) -> Result<Vec<u8>, String> {
    if objects.is_empty() {
        return Ok(bytes.to_vec());
    }
    let prev = last_startxref(bytes).ok_or_else(|| "the PDF has no startxref".to_owned())?;
    let size = max_object_number(bytes)
        .max(objects.iter().map(|(n, _, _)| *n).max().unwrap_or(0))
        .saturating_add(1)
        .max(1);

    let mut out = Vec::with_capacity(bytes.len() + objects.len() * 256 + 512);
    out.extend_from_slice(bytes);
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }

    let mut written: Vec<(u32, u16, usize)> = Vec::with_capacity(objects.len());
    for (num, generation, body) in objects {
        written.push((*num, *generation, out.len()));
        out.extend_from_slice(format!("{num} {generation} obj\n").as_bytes());
        out.extend_from_slice(body.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
    }
    written.sort_by_key(|(num, _, _)| *num);

    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n");
    let mut i = 0usize;
    while i < written.len() {
        let mut j = i + 1;
        while j < written.len() && written[j].0 == written[j - 1].0 + 1 {
            j += 1;
        }
        out.extend_from_slice(format!("{} {}\n", written[i].0, j - i).as_bytes());
        for &(_, generation, offset) in &written[i..j] {
            out.extend_from_slice(format!("{offset:010} {generation:05} n \n").as_bytes());
        }
        i = j;
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {size} /Root {} {} R /Prev {prev} >>\nstartxref\n{xref_offset}\n%%EOF\n",
            root.obj_number, root.gen_number
        )
        .as_bytes(),
    );
    Ok(out)
}

/// Rotate `pages` (0-based display pages) by `turns` quarter turns clockwise
/// (negative: anticlockwise), written into the PDF file. The new bytes still
/// parse and carry the expected `/Rotate` on every page.
pub fn rotate_pages_in_pdf(bytes: &[u8], pages: &[usize], turns: i32) -> Result<Vec<u8>, String> {
    let turns = turns.rem_euclid(4);
    if turns == 0 {
        return Ok(bytes.to_vec());
    }
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec()))
        .map_err(|e| format!("the PDF cannot be read: {e:?}"))?;
    let refs = page_refs(&pdf)?;
    let mut targets: Vec<usize> = pages.iter().copied().filter(|&p| p < refs.len()).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() {
        return Ok(bytes.to_vec());
    }

    let mut objects: Vec<(u32, u16, String)> = Vec::with_capacity(targets.len());
    let mut expected: Vec<(usize, u16)> = Vec::with_capacity(targets.len());
    for &page_index in &targets {
        let r = refs[page_index];
        let dict = pdf
            .xref()
            .get::<Dict>(r.into())
            .ok_or_else(|| format!("page {} cannot be read", page_index + 1))?;
        let mut entries = dict_entries(&dict);
        let current = get_int(&dict, b"Rotate").unwrap_or(0).rem_euclid(360) as i32;
        let next = (current + turns * 90).rem_euclid(360);
        set_entry(
            &mut entries,
            "Rotate",
            if next == 0 {
                None
            } else {
                Some(next.to_string())
            },
        );
        objects.push((
            r.obj_number as u32,
            r.gen_number as u16,
            serialize_dict(&entries),
        ));
        expected.push((page_index, next as u16));
    }

    let root = root_identifier(&pdf);
    let out = append_incremental_update(bytes, root, &objects)?;
    let check = Pdf::new(std::sync::Arc::new(out.clone()))
        .map_err(|e| format!("the rotated PDF cannot be read back: {e:?}"))?;
    for &(page_index, want) in &expected {
        let got = page_rotation_degrees(&check, page_index);
        if got != want % 360 {
            return Err(format!("page {} did not keep its rotation", page_index + 1));
        }
    }
    Ok(out)
}

/// One `/Pages` node: its reference and children in document order.
struct PageNode {
    id: ObjRef,
    children: Vec<PageChild>,
}

enum PageChild {
    Node(PageNode),
    Page(ObjRef),
}

fn read_page_tree(pdf: &Pdf, node: ObjRef) -> Result<PageNode, String> {
    let dict = pdf
        .xref()
        .get::<Dict>(node.into())
        .ok_or_else(|| "a page tree node cannot be read".to_owned())?;
    let kids = dict
        .get::<Array>(b"Kids")
        .ok_or_else(|| "a page tree node has no /Kids".to_owned())?;
    let mut children = Vec::new();
    for kid in kids.raw_iter() {
        let r = kid
            .as_obj_ref()
            .ok_or_else(|| "the PDF has an inline page tree node".to_owned())?;
        let child = pdf
            .xref()
            .get::<Dict>(r.into())
            .ok_or_else(|| "a page tree child cannot be read".to_owned())?;
        let is_node = child
            .get::<Name>(b"Type")
            .is_some_and(|n| n.as_ref() == b"Pages");
        if is_node {
            children.push(PageChild::Node(read_page_tree(pdf, r)?));
        } else {
            children.push(PageChild::Page(r));
        }
    }
    Ok(PageNode { id: node, children })
}

/// Drop the removed pages from the tree; `None` when a node keeps no page.
fn prune_page_tree(node: PageNode, removed: &HashSet<ObjRef>) -> Option<(PageNode, i64)> {
    let mut children = Vec::new();
    let mut count = 0i64;
    for child in node.children {
        match child {
            PageChild::Page(r) => {
                if !removed.contains(&r) {
                    children.push(PageChild::Page(r));
                    count += 1;
                }
            }
            PageChild::Node(n) => {
                if let Some((n, sub)) = prune_page_tree(n, removed) {
                    children.push(PageChild::Node(n));
                    count += sub;
                }
            }
        }
    }
    if count == 0 {
        None
    } else {
        Some((
            PageNode {
                id: node.id,
                children,
            },
            count,
        ))
    }
}

/// Updated dictionaries for every surviving `/Pages` node, top to bottom.
fn page_tree_rewrites(node: &PageNode, out: &mut Vec<(u32, u16, String)>) {
    let kids: Vec<String> = node
        .children
        .iter()
        .map(|child| match child {
            PageChild::Page(r) => format!("{} {} R", r.obj_number, r.gen_number),
            PageChild::Node(n) => format!("{} {} R", n.id.obj_number, n.id.gen_number),
        })
        .collect();
    let count = node
        .children
        .iter()
        .map(|child| match child {
            PageChild::Node(n) => page_tree_count(n),
            PageChild::Page(_) => 1,
        })
        .sum::<i64>();
    out.push((
        node.id.obj_number as u32,
        node.id.gen_number as u16,
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {count} >>",
            kids.join(" ")
        ),
    ));
    for child in &node.children {
        if let PageChild::Node(n) = child {
            page_tree_rewrites(n, out);
        }
    }
}

fn page_tree_count(node: &PageNode) -> i64 {
    node.children
        .iter()
        .map(|child| match child {
            PageChild::Page(_) => 1,
            PageChild::Node(n) => page_tree_count(n),
        })
        .sum()
}

/// Delete `pages` (0-based display pages) from the PDF file. At least one page
/// must remain. Returns the old-page-index map (`None` for deleted pages) so the
/// caller can move annotations with their pages.
pub fn delete_pages_in_pdf(
    bytes: &[u8],
    pages: &[usize],
) -> Result<(Vec<u8>, Vec<Option<usize>>), String> {
    let pdf = Pdf::new(std::sync::Arc::new(bytes.to_vec()))
        .map_err(|e| format!("the PDF cannot be read: {e:?}"))?;
    let refs = page_refs(&pdf)?;
    let mut targets: Vec<usize> = pages.iter().copied().filter(|&p| p < refs.len()).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() {
        return Ok((bytes.to_vec(), (0..refs.len()).map(Some).collect()));
    }
    if targets.len() >= refs.len() {
        return Err("a PDF must keep at least one page".to_owned());
    }

    // Old page index -> new page index (None for deleted pages).
    let removed_indexes: HashSet<usize> = targets.iter().copied().collect();
    let mapping: Vec<Option<usize>> = (0..refs.len())
        .map(|i| {
            if removed_indexes.contains(&i) {
                None
            } else {
                Some(i - removed_indexes.iter().filter(|&&d| d < i).count())
            }
        })
        .collect();

    let removed_refs: HashSet<ObjRef> = targets.iter().map(|&p| refs[p]).collect();

    let catalog = pdf
        .xref()
        .get::<Dict>(root_identifier(&pdf))
        .ok_or_else(|| "the PDF catalog cannot be read".to_owned())?;
    let root_ref = catalog
        .get_ref(b"Pages")
        .ok_or_else(|| "the PDF catalog has no page tree".to_owned())?;
    let tree = read_page_tree(&pdf, root_ref)?;
    let (pruned, count) = prune_page_tree(tree, &removed_refs)
        .ok_or_else(|| "a PDF must keep at least one page".to_owned())?;
    if count as usize != refs.len() - removed_indexes.len() {
        return Err("the page tree does not match the page list".to_owned());
    }
    let mut objects = Vec::new();
    page_tree_rewrites(&pruned, &mut objects);

    let out = append_incremental_update(bytes, root_identifier(&pdf), &objects)?;
    let check = Pdf::new(std::sync::Arc::new(out.clone()))
        .map_err(|e| format!("the shortened PDF cannot be read back: {e:?}"))?;
    if check.pages().len() != refs.len() - removed_indexes.len() {
        return Err("the shortened PDF does not have the expected page count".to_owned());
    }
    Ok((out, mapping))
}

/// Write `bytes` over `path` through a temporary file in the same folder,
/// flushed to disk and renamed over the original, so a reader of the file sees
/// either the old or the new document, never half of one. A `<name>.zn-bak-*`
/// copy of the original is kept until the caller reports success.
#[cfg(not(target_arch = "wasm32"))]
pub struct FileSwap {
    path: std::path::PathBuf,
    backup: Option<std::path::PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileSwap {
    /// Replace the file at `path` with `bytes`.
    pub fn replace(path: &str, bytes: &[u8]) -> std::io::Result<Self> {
        let path = std::path::PathBuf::from(path);
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".to_owned());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let tmp = dir.join(format!(".{name}.{stamp}.zn-tmp"));
        let backup = dir.join(format!(".{name}.{stamp}.zn-bak"));

        let mut had_backup = false;
        if path.is_file() {
            std::fs::copy(&path, &backup)?;
            had_backup = true;
        }
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &path)
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&tmp);
            if had_backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(write.err().unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::Other, "the file could not be replaced")
            }));
        }
        Ok(Self {
            path,
            backup: had_backup.then_some(backup),
        })
    }

    /// The file the change was written to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the backup after the change is final.
    pub fn finish(self) {
        if let Some(backup) = self.backup {
            let _ = std::fs::remove_file(backup);
        }
    }

    /// Put the original back after a failure that must not keep the change.
    pub fn roll_back(self) -> std::io::Result<()> {
        match self.backup {
            Some(backup) => std::fs::rename(backup, &self.path),
            None => std::fs::remove_file(&self.path),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// 5. Printing
// ------------------------------------------------------------------------------------------------

/// The command that opens the system print dialog (or prints through the system
/// viewer where the platform has no reusable dialog command).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintCommand {
    pub program: &'static str,
    pub args: Vec<String>,
    /// What the reader tells the person it did.
    pub description: String,
}

impl PrintCommand {
    /// Build a `std::process::Command` configured to suppress any console window on Windows.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn to_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(self.program);
        cmd.args(&self.args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Spawn this print command without blocking the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn spawn(&self) -> Result<(), String> {
        self.to_command()
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// The print command for `path`, or `None` for the sample document (which has
/// no file to print).
pub fn print_command(path: Option<&str>, is_demo: bool) -> Option<PrintCommand> {
    if is_demo {
        return None;
    }
    let path = path.filter(|p| !p.trim().is_empty())?;
    #[cfg(target_os = "windows")]
    {
        // The default PDF app's Print verb shows its own print dialog.
        // `-WindowStyle Hidden` avoids a PowerShell console flash when spawned
        // directly; callers should also prefer `PrintCommand::spawn()` which sets
        // `CREATE_NO_WINDOW` (`0x0800_0000`).
        let quoted = path.replace('\'', "''");
        Some(PrintCommand {
            program: "powershell",
            args: vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-WindowStyle".to_owned(),
                "Hidden".to_owned(),
                "-Command".to_owned(),
                format!("Start-Process -FilePath '{quoted}' -Verb Print"),
            ],
            description: zn_i18n::t(zn_i18n::MsgId::ReaderPrintOpenedDialog).to_string(),
        })
    }
    #[cfg(target_os = "macos")]
    {
        Some(PrintCommand {
            program: "open",
            args: vec![path.to_owned()],
            description: zn_i18n::t(zn_i18n::MsgId::ReaderPrintOpenedViewer).to_string(),
        })
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Some(PrintCommand {
            program: "xdg-open",
            args: vec![path.to_owned()],
            description: zn_i18n::t(zn_i18n::MsgId::ReaderPrintOpenedViewer).to_string(),
        })
    }
}

/// Context passed to the background worker that writes a page operation.
#[derive(Debug, Clone, Default)]
pub struct PageOpResult {
    pub bytes: Vec<u8>,
    pub mapping: Vec<Option<usize>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_modes_round_trip_through_their_stored_names() {
        for mode in [
            ScrollMode::Vertical,
            ScrollMode::Horizontal,
            ScrollMode::Wrapped,
        ] {
            assert_eq!(ScrollMode::from_pref(mode.as_str()), mode);
        }
        assert_eq!(ScrollMode::from_pref("nonsense"), ScrollMode::Vertical);
        assert_eq!(ScrollMode::from_pref("Horizontal"), ScrollMode::Horizontal);
        assert_eq!(ScrollMode::Horizontal.label(), "Horizontal");
        assert!(ScrollMode::Horizontal.is_horizontal());
        assert!(!ScrollMode::Wrapped.is_horizontal());
    }

    #[test]
    fn spread_modes_round_trip_through_their_stored_names() {
        for mode in [SpreadMode::None, SpreadMode::Odd, SpreadMode::Even] {
            assert_eq!(SpreadMode::from_pref(mode.as_str()), mode);
        }
        assert_eq!(SpreadMode::from_pref("even"), SpreadMode::Even);
        assert_eq!(SpreadMode::from_pref("nonsense"), SpreadMode::None);
        assert!(!SpreadMode::None.is_two_up());
        assert!(SpreadMode::Odd.is_two_up());
    }

    #[test]
    fn odd_and_even_spreads_group_pages_as_the_old_reader_did() {
        // Odd: 1+2, 3+4, … Even: page 1 alone, then 2+3, 4+5, …
        assert_eq!(unit_starts(5, SpreadMode::None), vec![0, 1, 2, 3, 4]);
        assert_eq!(unit_starts(5, SpreadMode::Odd), vec![0, 2, 4]);
        assert_eq!(unit_starts(5, SpreadMode::Even), vec![0, 1, 3]);
        assert_eq!(unit_of(5, SpreadMode::Odd, 1), (0, 2));
        assert_eq!(unit_of(5, SpreadMode::Odd, 2), (2, 4));
        assert_eq!(unit_of(5, SpreadMode::Even, 0), (0, 1));
        assert_eq!(unit_of(5, SpreadMode::Even, 1), (1, 3));
        assert_eq!(unit_of(5, SpreadMode::Even, 4), (3, 5));
    }

    #[test]
    fn vertical_layout_stacks_rows_with_padding_and_gaps() {
        // Three A4-letter pages at 1 css px per pt: 612×792.
        let layout = build_layout(
            3,
            ScrollMode::Vertical,
            SpreadMode::None,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 612.0,
            |_| 792.0,
        );
        assert_eq!(layout.rows.len(), 3);
        // First row starts at the outer padding, each row is one page plus the gap.
        assert_eq!(layout.starts[0], 16.0);
        assert_eq!(layout.starts[1], 16.0 + 792.0 + 12.0);
        assert_eq!(layout.total, 16.0 + 3.0 * 792.0 + 2.0 * 12.0 + 16.0);
        assert_eq!(layout.max_cross, 612.0);
        assert_eq!(layout.page_main, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn spread_layout_puts_two_pages_in_one_row() {
        let layout = build_layout(
            4,
            ScrollMode::Vertical,
            SpreadMode::Odd,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 612.0,
            |_| 792.0,
        );
        assert_eq!(layout.rows.len(), 2);
        assert_eq!(layout.rows[0], vec![0, 1]);
        assert_eq!(layout.rows[1], vec![2, 3]);
        // The second page of the spread sits after the first plus the spread gap.
        assert_eq!(layout.page_main[1], 612.0 + 14.0);
        // Vertical scrolling: each row is as tall as its pages, 792 px.
        assert_eq!(layout.total, 16.0 + 792.0 + 12.0 + 792.0 + 16.0);
    }

    #[test]
    fn even_spread_keeps_the_first_page_alone() {
        let layout = build_layout(
            3,
            ScrollMode::Vertical,
            SpreadMode::Even,
            800.0,
            0.0,
            0.0,
            10.0,
            |p| p,
            |_| 600.0,
            |_| 800.0,
        );
        assert_eq!(layout.rows, vec![vec![0], vec![1, 2]]);
        assert_eq!(layout.page_main[2], 600.0 + 10.0);
    }

    #[test]
    fn wrapped_layout_packs_as_many_pages_per_row_as_fit() {
        // 3 pages of 300 css px and a 4th of 200 fit in 1000 px: 3 + 1.
        let widths = [300.0f32, 300.0, 300.0, 200.0];
        let layout = build_layout(
            4,
            ScrollMode::Wrapped,
            SpreadMode::None,
            1000.0,
            10.0,
            8.0,
            6.0,
            |p| p,
            |p| widths[p],
            |_| 400.0,
        );
        assert_eq!(layout.rows, vec![vec![0, 1, 2], vec![3]]);
        // Wrapped rows stack vertically: the first row is 400 px tall.
        assert_eq!(layout.starts[1], 10.0 + 400.0 + 8.0);
    }

    #[test]
    fn horizontal_layout_advances_columns_sideways() {
        let layout = build_layout(
            3,
            ScrollMode::Horizontal,
            SpreadMode::None,
            800.0,
            16.0,
            12.0,
            14.0,
            |p| p,
            |_| 400.0,
            |_| 500.0,
        );
        assert_eq!(layout.scroll, ScrollMode::Horizontal);
        assert_eq!(layout.starts[1], 16.0 + 400.0 + 12.0);
        assert_eq!(layout.max_cross, 500.0);
    }

    #[test]
    fn shorter_pages_are_centred_against_the_tallest_page() {
        let heights = [400.0f32, 800.0];
        let layout = build_layout(
            2,
            ScrollMode::Horizontal,
            SpreadMode::None,
            800.0,
            0.0,
            0.0,
            0.0,
            |p| p,
            |_| 300.0,
            |p| heights[p],
        );
        assert_eq!(layout.page_cross[0], 200.0);
        assert_eq!(layout.page_cross[1], 0.0);
    }

    #[test]
    fn reader_keys_cover_navigation_zoom_rotate_and_print() {
        assert_eq!(
            reader_key("pagedown", false, false, false),
            Some(ReaderKey::ScrollPages(1))
        );
        assert_eq!(
            reader_key("space", false, true, false),
            Some(ReaderKey::ScrollPages(-1))
        );
        assert_eq!(
            reader_key("home", false, false, false),
            Some(ReaderKey::FirstRow)
        );
        assert_eq!(
            reader_key("end", false, false, false),
            Some(ReaderKey::LastRow)
        );
        assert_eq!(
            reader_key("right", false, false, false),
            Some(ReaderKey::ScrollStep(1))
        );
        assert_eq!(
            reader_key("up", false, false, false),
            Some(ReaderKey::ScrollStep(-1))
        );
        assert_eq!(
            reader_key("down", false, false, true),
            Some(ReaderKey::StepPage(1))
        );
        assert_eq!(reader_key("=", true, false, false), Some(ReaderKey::ZoomIn));
        assert_eq!(reader_key("+", true, false, false), Some(ReaderKey::ZoomIn));
        for k in [
            "+",
            "=",
            "plus",
            "equal",
            "equals",
            "add",
            "kp_add",
            "numpad_add",
        ] {
            assert_eq!(
                reader_key(k, true, false, false),
                Some(ReaderKey::ZoomIn),
                "Ctrl+{k} should zoom in"
            );
            assert_eq!(
                reader_key(k, false, false, false),
                Some(ReaderKey::ZoomIn),
                "bare {k} should zoom in"
            );
        }
        for k in [
            "-",
            "minus",
            "_",
            "subtract",
            "kp_subtract",
            "numpad_subtract",
        ] {
            assert_eq!(
                reader_key(k, true, false, false),
                Some(ReaderKey::ZoomOut),
                "Ctrl+{k} should zoom out"
            );
            assert_eq!(
                reader_key(k, false, false, false),
                Some(ReaderKey::ZoomOut),
                "bare {k} should zoom out"
            );
        }
        assert_eq!(
            reader_key("-", true, false, false),
            Some(ReaderKey::ZoomOut)
        );
        assert_eq!(
            reader_key("0", true, false, false),
            Some(ReaderKey::FitWidth)
        );
        assert_eq!(
            reader_key("g", true, false, false),
            Some(ReaderKey::FindNext)
        );
        assert_eq!(
            reader_key("g", true, true, false),
            Some(ReaderKey::FindPrevious)
        );
        assert_eq!(
            reader_key("]", true, false, false),
            Some(ReaderKey::RotateDoc(90))
        );
        assert_eq!(
            reader_key("]", true, true, false),
            Some(ReaderKey::RotatePage(90))
        );
        assert_eq!(
            reader_key("[", true, true, false),
            Some(ReaderKey::RotatePage(-90))
        );
        assert_eq!(reader_key("p", true, false, false), Some(ReaderKey::Print));
        assert_eq!(reader_key("c", true, false, false), Some(ReaderKey::Copy));
        assert_eq!(reader_key("u", true, false, false), None);
        assert_eq!(reader_key("pagedown", true, false, false), None);
    }

    #[test]
    fn print_command_names_the_platform_dialog() {
        assert!(print_command(None, false).is_none());
        assert!(print_command(Some("C:\\docs\\paper.pdf"), true).is_none());
        let cmd = print_command(Some("C:\\docs\\paper.pdf"), false).expect("a print command");
        #[cfg(target_os = "windows")]
        {
            assert_eq!(cmd.program, "powershell");
            assert!(cmd.args.iter().any(|a| a.contains("Start-Process")));
            assert!(cmd.args.iter().any(|a| a.contains("-Verb Print")));
            assert!(cmd.args.iter().any(|a| a.contains("C:\\docs\\paper.pdf")));
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(cmd.program, "open");
            assert_eq!(cmd.args, vec!["C:\\docs\\paper.pdf".to_owned()]);
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            assert_eq!(cmd.program, "xdg-open");
            assert_eq!(cmd.args, vec!["C:\\docs\\paper.pdf".to_owned()]);
        }
        assert!(!cmd.description.is_empty());
    }

    #[test]
    fn canvas_layout_cache_hit_avoids_recomputation() {
        use std::cell::Cell;

        let mut cache = PdfCanvasLayoutCache::new();
        let params = CanvasLayoutParams {
            spread_mode: SpreadMode::None,
            scroll_mode: ScrollMode::Vertical,
            zoom: 1.0,
            view_w: 1000.0,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let dims = [(612.0f32, 792.0f32); 6];
        let _ = cache.get_or_compute(dims.len(), params, |d| d, |_| 0, |raw, _| dims[raw]);
        assert_eq!(cache.recompute_count(), 1);

        // Identical inputs hit the cache without recomputing.
        let _ = cache.get_or_compute(dims.len(), params, |d| d, |_| 0, |raw, _| dims[raw]);
        assert_eq!(cache.recompute_count(), 1);

        // Changing viewport width in Vertical mode must NOT invalidate the cache.
        let wider_params = CanvasLayoutParams {
            view_w: 1600.0,
            ..params
        };
        let _ = cache.get_or_compute(dims.len(), wider_params, |d| d, |_| 0, |raw, _| dims[raw]);
        assert_eq!(cache.recompute_count(), 1);

        // Precomputed-key lookup avoids invoking page closures entirely on a cache hit.
        let key = cache.key().expect("populated cache key");
        let closure_calls = Cell::new(0usize);
        let _ = cache.get_or_compute_with_key(
            key,
            wider_params,
            |d| {
                closure_calls.set(closure_calls.get() + 1);
                d
            },
            |_| 0,
            |raw, _| dims[raw],
        );
        assert_eq!(closure_calls.get(), 0);
        assert_eq!(cache.recompute_count(), 1);
    }

    #[test]
    fn canvas_layout_cache_invalidates_on_zoom_rotation_spread_and_scroll_changes() {
        let mut cache = PdfCanvasLayoutCache::new();
        let base_dims = [(612.0f32, 792.0f32); 4];
        let rotated = |raw: usize, rot: u16| -> (f32, f32) {
            let (w, h) = base_dims[raw];
            if rot % 180 == 90 {
                (h, w)
            } else {
                (w, h)
            }
        };
        let mut params = CanvasLayoutParams {
            spread_mode: SpreadMode::None,
            scroll_mode: ScrollMode::Vertical,
            zoom: 1.0,
            view_w: 1100.0,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let mut rots = [0u16; 4];

        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 1);

        // Zoom change invalidates.
        params.zoom = 1.25;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 2);

        // 90-degree rotation invalidates.
        rots[1] = 90;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 3);

        // 180-degree rotation (same width/height) STILL invalidates via rotations_hash.
        rots[2] = 180;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 4);

        // Spread mode change invalidates.
        params.spread_mode = SpreadMode::Odd;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 5);

        // Scroll mode change invalidates.
        params.scroll_mode = ScrollMode::Horizontal;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 6);

        // Wrapped mode invalidates when viewport width changes.
        params.scroll_mode = ScrollMode::Wrapped;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 7);
        params.view_w = 600.0;
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 8);

        // Explicit invalidate forces recompute even with unchanged inputs.
        cache.invalidate();
        assert!(cache.cached().is_none());
        let _ = cache.get_or_compute(4, params, |d| d, |r| rots[r], rotated);
        assert_eq!(cache.recompute_count(), 9);
    }

    #[test]
    fn canvas_layout_geometry_matches_reader_view_vertical_and_horizontal_spreads() {
        let mut cache = PdfCanvasLayoutCache::new();
        // Mixed-size pages (in PDF points) to verify max-height/max-width row extents.
        let pt_dims = [
            (612.0f32, 792.0f32),
            (612.0, 900.0),
            (720.0, 600.0),
            (500.0, 700.0),
        ];
        let zoom = 1.0;
        let disp: Vec<(f32, f32)> = pt_dims
            .iter()
            .map(|&(w, h)| page_display_size(w, h, zoom))
            .collect();

        // 1. Vertical Odd spread: rows [[0, 1], [2, 3]].
        let v_params = CanvasLayoutParams {
            spread_mode: SpreadMode::Odd,
            scroll_mode: ScrollMode::Vertical,
            zoom,
            view_w: 1400.0,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let v_geom = cache
            .get_or_compute(pt_dims.len(), v_params, |d| d, |_| 0, |raw, _| pt_dims[raw])
            .clone();
        assert_eq!(v_geom.rows, vec![vec![0, 1], vec![2, 3]]);
        let row0_h = disp[0].1.max(disp[1].1);
        let row1_h = disp[2].1.max(disp[3].1);
        let expected_top0 = READER_CANVAS_PAD_Y;
        let expected_top1 = expected_top0 + row0_h + READER_PAGE_GAP;
        assert_eq!(v_geom.row_tops, vec![expected_top0, expected_top1]);
        assert_eq!(v_geom.row_heights, vec![row0_h, row1_h]);
        assert_eq!(
            v_geom.total_extent,
            expected_top1 + row1_h + READER_CANVAS_PAD_Y
        );
        assert_eq!(
            v_geom.page_layout.get(&0),
            Some(&(expected_top0, disp[0].0, disp[0].1))
        );
        assert_eq!(
            v_geom.page_layout.get(&1),
            Some(&(expected_top0, disp[1].0, disp[1].1))
        );
        assert_eq!(
            v_geom.page_layout.get(&2),
            Some(&(expected_top1, disp[2].0, disp[2].1))
        );
        assert_eq!(
            v_geom.page_layout.get(&3),
            Some(&(expected_top1, disp[3].0, disp[3].1))
        );

        // 2. Horizontal Odd spread: columns [[0, 1], [2, 3]], using CANVAS_PAD_X and max width.
        let h_params = CanvasLayoutParams {
            scroll_mode: ScrollMode::Horizontal,
            ..v_params
        };
        let h_geom = cache
            .get_or_compute(pt_dims.len(), h_params, |d| d, |_| 0, |raw, _| pt_dims[raw])
            .clone();
        assert_eq!(h_geom.rows, vec![vec![0, 1], vec![2, 3]]);
        let col0_w = disp[0].0.max(disp[1].0);
        let col1_w = disp[2].0.max(disp[3].0);
        let expected_col0 = READER_CANVAS_PAD_X;
        let expected_col1 = expected_col0 + col0_w + READER_PAGE_GAP;
        assert_eq!(h_geom.row_tops, vec![expected_col0, expected_col1]);
        assert_eq!(h_geom.row_heights, vec![col0_w, col1_w]);
        assert_eq!(
            h_geom.total_extent,
            expected_col1 + col1_w + READER_CANVAS_PAD_X
        );
        assert_eq!(
            h_geom.page_layout.get(&2),
            Some(&(expected_col1, disp[2].0, disp[2].1))
        );

        // 3. Reordered / deleted pages via non-identity `raw_page`.
        let order = [3usize, 1];
        let reordered_params = CanvasLayoutParams {
            spread_mode: SpreadMode::None,
            scroll_mode: ScrollMode::Vertical,
            zoom,
            view_w: 1000.0,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let r_geom = cache
            .get_or_compute(
                order.len(),
                reordered_params,
                |d| order[d],
                |_| 0,
                |raw, _| pt_dims[raw],
            )
            .clone();
        assert_eq!(r_geom.rows, vec![vec![0], vec![1]]);
        assert_eq!(
            r_geom.row_tops,
            vec![
                READER_CANVAS_PAD_Y,
                READER_CANVAS_PAD_Y + disp[3].1 + READER_PAGE_GAP
            ]
        );
        assert_eq!(
            r_geom.page_layout.get(&3),
            Some(&(READER_CANVAS_PAD_Y, disp[3].0, disp[3].1))
        );
        assert_eq!(
            r_geom.page_layout.get(&1),
            Some(&(
                READER_CANVAS_PAD_Y + disp[3].1 + READER_PAGE_GAP,
                disp[1].0,
                disp[1].1
            ))
        );
        assert!(!r_geom.page_layout.contains_key(&0));

        // 4. Empty document produces empty geometry cleanly.
        let empty = cache.get_or_compute(0, v_params, |d| d, |_| 0, |_, _| (612.0, 792.0));
        assert!(empty.rows.is_empty());
        assert!(empty.row_tops.is_empty());
        assert!(empty.row_heights.is_empty());
        assert!(empty.page_layout.is_empty());
        assert_eq!(empty.total_extent, 0.0);
        assert_eq!(empty.row_at_probe(80.0), None);
        assert_eq!(empty.visible_row_range(0.0, 800.0), 0..0);
    }

    #[test]
    fn cached_canvas_geometry_binary_search_helpers_match_linear_scan() {
        let mut cache = PdfCanvasLayoutCache::new();
        let params = CanvasLayoutParams {
            spread_mode: SpreadMode::Odd,
            scroll_mode: ScrollMode::Vertical,
            zoom: 1.0,
            view_w: 1400.0,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let geom = cache
            .get_or_compute(
                25,
                params,
                |d| d,
                |_| 0,
                |raw, _| (612.0, 650.0 + ((raw * 41) % 240) as f32),
            )
            .clone();

        // Verify `row_of_display_page` matches linear search for every page + out-of-range.
        for disp in 0..27 {
            let expected = geom.rows.iter().position(|r| r.contains(&disp));
            assert_eq!(geom.row_of_display_page(disp), expected);
        }

        // Verify `row_at_probe` matches `ReaderView`'s linear probe loop at every offset.
        for step in 0..=40 {
            let probe = (step as f32) * (geom.total_extent / 35.0) - 50.0;
            let mut expected = None;
            for (row_idx, (&top, &extent)) in geom
                .row_tops
                .iter()
                .zip(geom.row_heights.iter())
                .enumerate()
            {
                if probe <= top + extent + geom.page_gap * 0.5 || row_idx + 1 == geom.rows.len() {
                    expected = Some(row_idx);
                    break;
                }
            }
            assert_eq!(geom.row_at_probe(probe), expected, "probe={probe}");
        }

        // Verify `visible_row_range` matches linear visibility filter at every viewport window,
        // including windows falling entirely inside an inter-row gap or past the end.
        let mut test_windows = vec![
            (0.0f32, 10.0f32),
            (0.0, 900.0),
            (geom.total_extent + 50.0, geom.total_extent + 500.0),
        ];
        for i in 0..geom.rows.len() {
            let top = geom.row_tops[i];
            let bot = top + geom.row_heights[i];
            test_windows.push((top, bot));
            test_windows.push((bot + 1.0, bot + geom.page_gap - 1.0));
            test_windows.push((top - 200.0, top + 600.0));
        }
        for (lo, hi) in test_windows {
            let expected_rows: Vec<usize> = (0..geom.rows.len())
                .filter(|&r| {
                    let top = geom.row_tops[r];
                    let bot = top + geom.row_heights[r];
                    bot >= lo && top <= hi
                })
                .collect();
            let got_rows: Vec<usize> = geom.visible_row_range(lo, hi).collect();
            assert_eq!(got_rows, expected_rows, "window=[{lo}, {hi}]");
        }
    }

    fn letter_geometry(
        pages: usize,
        zoom: f32,
        scroll_mode: ScrollMode,
        view_w: f32,
    ) -> (CanvasGeometryKey, CachedCanvasGeometry) {
        let params = CanvasLayoutParams {
            spread_mode: SpreadMode::None,
            scroll_mode,
            zoom,
            view_w,
            spacing: CanvasSpacing::READER_DEFAULT,
        };
        let mut cache = PdfCanvasLayoutCache::new();
        let geom = cache
            .get_or_compute(pages, params, |d| d, |_| 0, |_, _| (612.0, 792.0))
            .clone();
        (cache.key().expect("key after compute"), geom)
    }

    #[test]
    fn zoom_anchor_keeps_the_same_spot_under_the_viewport_centre() {
        let viewport = 800.0;
        let (key_a, at_100) = letter_geometry(20, 1.0, ScrollMode::Vertical, 1100.0);
        let (key_b, at_150) = letter_geometry(20, 1.5, ScrollMode::Vertical, 1100.0);
        assert!(key_a.same_pages_rescaled(&key_b), "only the zoom differs");
        assert!(!key_a.same_pages_rescaled(&key_a), "an unchanged layout needs no anchoring");

        // Halfway down page 5 (display index 4) sits at the viewport centre.
        let row = at_100.row_of_display_page(4).unwrap();
        let spot = at_100.row_tops[row] + at_100.row_heights[row] * 0.5;
        let scroll = spot - viewport / 2.0;
        let anchor = at_100.anchor_at(scroll + viewport / 2.0).unwrap();
        assert_eq!(anchor.disp_page, 4);
        assert!((anchor.frac - 0.5).abs() < 1e-4);
        assert!(anchor.extra_px.abs() < 1e-3);

        // After zooming, the same spot is again at the centre, not wherever the old offset lands.
        let new_scroll = at_150
            .scroll_for_anchor(anchor, viewport / 2.0, viewport)
            .unwrap();
        let row = at_150.row_of_display_page(4).unwrap();
        let expected = at_150.row_tops[row] + at_150.row_heights[row] * 0.5 - viewport / 2.0;
        assert!((new_scroll - expected).abs() < 1e-3, "{new_scroll} vs {expected}");
        assert!(
            (new_scroll - scroll).abs() > 100.0,
            "keeping the old pixel offset would show another place"
        );
        let back = at_150.anchor_at(new_scroll + viewport / 2.0).unwrap();
        assert_eq!(back.disp_page, 4);
        assert!((back.frac - 0.5).abs() < 1e-4);
    }

    #[test]
    fn zoom_anchor_follows_the_pointer_and_keeps_gaps_and_edges() {
        let viewport = 700.0;
        let (_, small) = letter_geometry(6, 0.8, ScrollMode::Vertical, 1100.0);
        let (_, big) = letter_geometry(6, 2.0, ScrollMode::Vertical, 1100.0);

        // A pointer 100 px into the viewport, over the gap after page 2: the gap does not scale.
        let gap_spot = small.row_tops[1] + small.row_heights[1] + 5.0;
        let anchor = small.anchor_at(gap_spot).unwrap();
        assert_eq!(anchor.disp_page, 1);
        assert_eq!(anchor.frac, 1.0);
        assert!((anchor.extra_px - 5.0).abs() < 1e-3);
        let new_main = big.main_for_anchor(anchor).unwrap();
        assert!((new_main - (big.row_tops[1] + big.row_heights[1] + 5.0)).abs() < 1e-3);
        let scroll = big.scroll_for_anchor(anchor, 100.0, viewport).unwrap();
        assert!((scroll - (new_main - 100.0)).abs() < 1e-3);

        // The top padding stays at the top: zooming at the very start never scrolls past it.
        let top = small.anchor_at(0.0).unwrap();
        assert_eq!(top.disp_page, 0);
        assert_eq!(big.scroll_for_anchor(top, 0.0, viewport), Some(0.0));

        // The result never runs past the end of the document.
        let last = small.anchor_at(small.total_extent).unwrap();
        let end = small.scroll_for_anchor(last, 0.0, viewport).unwrap();
        assert!((end - (small.total_extent - viewport)).abs() < 1e-3);

        assert!(small.anchor_at(f32::NAN).is_none());
        assert!(CachedCanvasGeometry::default().anchor_at(10.0).is_none());
    }

    #[test]
    fn wheel_zoom_turns_away_to_zoom_in_and_follows_touchpad_distance() {
        assert_eq!(wheel_zoom_factor(1.0, true), Some(WHEEL_ZOOM_STEP));
        assert_eq!(wheel_zoom_factor(-1.0, true), Some(1.0 / WHEEL_ZOOM_STEP));
        assert_eq!(wheel_zoom_factor(0.0, true), None);
        assert_eq!(wheel_zoom_factor(f32::NAN, false), None);
        // Ten 4 px touchpad steps zoom as much as one notch.
        let step = wheel_zoom_factor(WHEEL_ZOOM_PX_PER_NOTCH / 10.0, false).unwrap();
        assert!((step.powi(10) - WHEEL_ZOOM_STEP).abs() < 1e-4);
        // A burst (fast wheel, flung touchpad) is capped.
        assert_eq!(wheel_zoom_factor(50.0, true), wheel_zoom_factor(3.0, true));
    }

    #[test]
    fn pinch_zoom_factor_scales_cancels_and_clamps() {
        let zoom_in = pinch_zoom_factor(0.25).expect("positive delta zooms in");
        let zoom_out = pinch_zoom_factor(-0.25).expect("negative delta zooms out");
        assert!(zoom_in > 1.0);
        assert!(zoom_out > 0.0 && zoom_out < 1.0);
        assert!((zoom_in * zoom_out - 1.0).abs() < 1e-6);

        assert_eq!(pinch_zoom_factor(0.0), None);
        assert_eq!(pinch_zoom_factor(-0.0), None);
        assert_eq!(pinch_zoom_factor(f32::NAN), None);
        assert_eq!(pinch_zoom_factor(f32::INFINITY), None);
        assert_eq!(pinch_zoom_factor(f32::NEG_INFINITY), None);

        assert_eq!(
            pinch_zoom_factor(5.0),
            pinch_zoom_factor(PINCH_ZOOM_MAX_DELTA)
        );
        let clamped_out = pinch_zoom_factor(-5.0).unwrap();
        assert_eq!(
            clamped_out,
            pinch_zoom_factor(-PINCH_ZOOM_MAX_DELTA).unwrap()
        );
        assert!(clamped_out > 0.0);
    }

    #[test]
    fn zoom_anchor_survives_wrapped_rows_regrouping() {
        let viewport = 900.0;
        let (key_a, wide) = letter_geometry(24, 0.5, ScrollMode::Wrapped, 1400.0);
        let (key_b, tall) = letter_geometry(24, 1.2, ScrollMode::Wrapped, 1400.0);
        assert!(key_a.same_pages_rescaled(&key_b));
        assert!(
            wide.rows[0].len() > tall.rows[0].len(),
            "zooming in fits fewer pages on a row"
        );

        let row = wide.row_of_display_page(12).unwrap();
        let first = wide.rows[row][0];
        let spot = wide.row_tops[row] + wide.row_heights[row] * 0.25;
        let anchor = wide.anchor_at(spot).unwrap();
        assert_eq!(anchor.disp_page, first);
        let new_main = tall.main_for_anchor(anchor).unwrap();
        let new_row = tall.row_of_display_page(first).unwrap();
        assert!(tall.rows[new_row].contains(&first));
        assert!(
            (new_main - (tall.row_tops[new_row] + tall.row_heights[new_row] * 0.25)).abs() < 1e-3
        );
        assert!(tall.scroll_for_anchor(anchor, viewport / 2.0, viewport).is_some());
    }
}
