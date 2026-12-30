//! High-zoom PDF tile grid virtualizer.
//!
//! Computes the exact visible `512×512` tiles (plus an optional prefetch halo ring) sorted
//! center-outward so pages remain razor-sharp well past the old 16 Mpx full-page bitmap ceiling,
//! up to `hayro` / `vello_cpu`'s `65535 × 65535` device-pixel limit.

use crate::tile_cache::{TILE_SIZE, TileKey};

/// Maximum rendered page side in device pixels (`hayro` / `vello_cpu`'s `u16` coordinate ceiling).
/// `65_535 × 65_535` ≈ 4.29 Gpx (268× larger than the old 16 Mpx full-page bitmap cap).
pub const MAX_PAGE_SIDE_PX: u32 = u16::MAX as u32;

/// Above this scaled page pixel count (4 Mpx = 16 MiB BGRA), prefer `512×512` tiled rendering.
pub const TILED_RENDER_PIXEL_THRESHOLD: u64 = 4 * 1024 * 1024;

/// Above this device scale (`zoom * window_scale_factor`), prefer `512×512` tiled rendering.
pub const TILED_RENDER_ZOOM_THRESHOLD: f32 = 1.35;

/// Device-pixel dimensions and tile grid layout for one zoomed PDF page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageTileGrid {
    pub page_width_px: u32,
    pub page_height_px: u32,
    pub cols: u16,
    pub rows: u16,
    pub scale_q: u32,
}

impl PageTileGrid {
    /// Total number of tiles covering the entire page (`cols * rows`).
    pub fn total_tiles(&self) -> usize {
        self.cols as usize * self.rows as usize
    }

    /// True when no tiles are needed (invalid or empty page dimensions).
    pub fn is_empty(&self) -> bool {
        self.cols == 0 || self.rows == 0 || self.page_width_px == 0 || self.page_height_px == 0
    }
}

/// One tile to paint or prefetch, placed in logical GPUI points relative to the page's top-left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisibleTileSpec {
    pub col: u16,
    pub row: u16,
    /// Tile rect in logical GPUI points relative to the page's top-left corner.
    pub x_pt: f32,
    pub y_pt: f32,
    pub w_pt: f32,
    pub h_pt: f32,
    /// True for tiles directly intersecting the viewport; false for prefetch halo ring tiles.
    pub primary: bool,
}

/// True when a page at `(page_w_pt, page_h_pt)` rendered at `device_scale` (`zoom * scale_factor`)
/// exceeds whole-page raster thresholds (`> 4 Mpx` or `device_scale > 1.35`) and benefits from
/// `512×512` tiling.
pub fn should_use_tiled_rendering(page_w_pt: f32, page_h_pt: f32, device_scale: f32) -> bool {
    if !page_w_pt.is_finite()
        || !page_h_pt.is_finite()
        || !device_scale.is_finite()
        || page_w_pt <= 0.0
        || page_h_pt <= 0.0
        || device_scale <= 0.0
    {
        return false;
    }
    if device_scale > TILED_RENDER_ZOOM_THRESHOLD {
        return true;
    }
    let w_px = (page_w_pt as f64 * device_scale as f64)
        .round()
        .clamp(1.0, MAX_PAGE_SIDE_PX as f64);
    let h_px = (page_h_pt as f64 * device_scale as f64)
        .round()
        .clamp(1.0, MAX_PAGE_SIDE_PX as f64);
    w_px * h_px > TILED_RENDER_PIXEL_THRESHOLD as f64
}

/// Compute the [`PageTileGrid`] and prioritized [`VisibleTileSpec`] list (viewport-center outward
/// first, followed by a `halo_tiles` prefetch ring around the visible viewport).
///
/// - `page_w_pt`, `page_h_pt`: unzoomed PDF page dimensions in points.
/// - `zoom`: logical zoom factor (a page renders at `page_w_pt * zoom × page_h_pt * zoom` logical pts).
/// - `window_scale_factor`: physical pixels per logical point (e.g. `2.0` on Retina/HiDPI).
/// - `visible_local_rect_pt`: `[x, y, w, h]` of the visible viewport clipped to the zoomed page
///   in logical GPUI points relative to the page's top-left corner.
/// - `halo_tiles`: number of surrounding prefetch tile rings to schedule after primary tiles.
pub fn compute_visible_page_tiles(
    page_w_pt: f32,
    page_h_pt: f32,
    zoom: f32,
    window_scale_factor: f32,
    visible_local_rect_pt: [f32; 4],
    halo_tiles: u16,
) -> (PageTileGrid, Vec<VisibleTileSpec>) {
    let empty_grid = PageTileGrid {
        page_width_px: 0,
        page_height_px: 0,
        cols: 0,
        rows: 0,
        scale_q: 1,
    };

    if !page_w_pt.is_finite()
        || !page_h_pt.is_finite()
        || !zoom.is_finite()
        || !window_scale_factor.is_finite()
        || page_w_pt <= 0.0
        || page_h_pt <= 0.0
        || zoom <= 0.0
        || window_scale_factor <= 0.0
    {
        return (empty_grid, Vec::new());
    }

    let max_scale_w = MAX_PAGE_SIDE_PX as f64 / page_w_pt as f64;
    let max_scale_h = MAX_PAGE_SIDE_PX as f64 / page_h_pt as f64;
    let raw_device_scale = (zoom as f64) * (window_scale_factor as f64);
    let clamped_scale = raw_device_scale.min(max_scale_w).min(max_scale_h);

    let mut scale_q = TileKey::quantize(clamped_scale as f32);
    // Ensure rounding up to the 1/256th grid never pushes either page side above MAX_PAGE_SIDE_PX.
    while scale_q > 1 {
        let s = scale_q as f64 / 256.0;
        if (page_w_pt as f64 * s).round() <= MAX_PAGE_SIDE_PX as f64
            && (page_h_pt as f64 * s).round() <= MAX_PAGE_SIDE_PX as f64
        {
            break;
        }
        scale_q -= 1;
    }

    let eff_scale = scale_q as f64 / 256.0;
    let page_width_px = (page_w_pt as f64 * eff_scale)
        .round()
        .clamp(1.0, MAX_PAGE_SIDE_PX as f64) as u32;
    let page_height_px = (page_h_pt as f64 * eff_scale)
        .round()
        .clamp(1.0, MAX_PAGE_SIDE_PX as f64) as u32;

    let cols = page_width_px.div_ceil(TILE_SIZE) as u16;
    let rows = page_height_px.div_ceil(TILE_SIZE) as u16;
    let grid = PageTileGrid {
        page_width_px,
        page_height_px,
        cols,
        rows,
        scale_q,
    };

    let [vx, vy, vw, vh] = visible_local_rect_pt;
    if !vx.is_finite() || !vy.is_finite() || !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return (grid, Vec::new());
    }

    let display_w_pt = page_w_pt * zoom;
    let display_h_pt = page_h_pt * zoom;
    if !display_w_pt.is_finite() || !display_h_pt.is_finite() || display_w_pt <= 0.0 || display_h_pt <= 0.0 {
        return (grid, Vec::new());
    }

    let vis_x0 = vx.max(0.0).min(display_w_pt);
    let vis_y0 = vy.max(0.0).min(display_h_pt);
    let vis_x1 = (vx + vw).max(0.0).min(display_w_pt);
    let vis_y1 = (vy + vh).max(0.0).min(display_h_pt);
    if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
        return (grid, Vec::new());
    }

    let px_per_pt_x = page_width_px as f64 / display_w_pt as f64;
    let px_per_pt_y = page_height_px as f64 / display_h_pt as f64;
    let px0 = vis_x0 as f64 * px_per_pt_x;
    let py0 = vis_y0 as f64 * px_per_pt_y;
    let px1 = vis_x1 as f64 * px_per_pt_x;
    let py1 = vis_y1 as f64 * px_per_pt_y;

    let max_col = cols - 1;
    let max_row = rows - 1;
    let tile_f = TILE_SIZE as f64;

    let c0 = (px0 / tile_f).floor().clamp(0.0, max_col as f64) as u16;
    let r0 = (py0 / tile_f).floor().clamp(0.0, max_row as f64) as u16;
    let c1 = (((px1 - 1e-6).max(px0)) / tile_f)
        .floor()
        .clamp(0.0, max_col as f64) as u16;
    let r1 = (((py1 - 1e-6).max(py0)) / tile_f)
        .floor()
        .clamp(0.0, max_row as f64) as u16;

    let hc0 = c0.saturating_sub(halo_tiles);
    let hr0 = r0.saturating_sub(halo_tiles);
    let hc1 = c1.saturating_add(halo_tiles).min(max_col);
    let hr1 = r1.saturating_add(halo_tiles).min(max_row);

    let center_x = (px0 + px1) * 0.5;
    let center_y = (py0 + py1) * 0.5;

    let cap = (hc1 - hc0 + 1) as usize * (hr1 - hr0 + 1) as usize;
    let mut ranked: Vec<(f64, VisibleTileSpec)> = Vec::with_capacity(cap);

    let pw_f = page_width_px as f64;
    let ph_f = page_height_px as f64;
    let dw_f = display_w_pt as f64;
    let dh_f = display_h_pt as f64;
    // GPUI rounds a tile's position and its size to device pixels separately, so a fractional edge
    // can leave a one-pixel gap to the next tile. Edges that already lie on device pixels cannot.
    let win_scale = window_scale_factor as f64;
    let snap_edge = |pt: f64| ((pt * win_scale).round() / win_scale) as f32;

    for row in hr0..=hr1 {
        let y0_px = row as u32 * TILE_SIZE;
        let y1_px = (y0_px + TILE_SIZE).min(page_height_px);
        let y0_pt = snap_edge(y0_px as f64 / ph_f * dh_f);
        let y1_pt = if y1_px == page_height_px {
            display_h_pt
        } else {
            snap_edge(y1_px as f64 / ph_f * dh_f)
        };
        let h_pt = y1_pt - y0_pt;
        let tile_cy = (y0_px + y1_px) as f64 * 0.5;

        for col in hc0..=hc1 {
            let x0_px = col as u32 * TILE_SIZE;
            let x1_px = (x0_px + TILE_SIZE).min(page_width_px);
            let x0_pt = snap_edge(x0_px as f64 / pw_f * dw_f);
            let x1_pt = if x1_px == page_width_px {
                display_w_pt
            } else {
                snap_edge(x1_px as f64 / pw_f * dw_f)
            };
            let w_pt = x1_pt - x0_pt;
            let tile_cx = (x0_px + x1_px) as f64 * 0.5;

            let dx = tile_cx - center_x;
            let dy = tile_cy - center_y;
            let dist_sq = dx * dx + dy * dy;
            let primary = col >= c0 && col <= c1 && row >= r0 && row <= r1;

            ranked.push((
                dist_sq,
                VisibleTileSpec {
                    col,
                    row,
                    x_pt: x0_pt,
                    y_pt: y0_pt,
                    w_pt,
                    h_pt,
                    primary,
                },
            ));
        }
    }

    ranked.sort_by(|(da, a), (db, b)| {
        (!a.primary)
            .cmp(&(!b.primary))
            .then_with(|| da.total_cmp(db))
            .then_with(|| a.row.cmp(&b.row))
            .then_with(|| a.col.cmp(&b.col))
    });

    let specs = ranked.into_iter().map(|(_, spec)| spec).collect();
    (grid, specs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_use_tiled_rendering_thresholds() {
        // Standard A4 at 1.0x -> ~0.5 Mpx, low zoom -> whole-page raster is fine.
        assert!(!should_use_tiled_rendering(595.0, 842.0, 1.0));
        // Exceeds zoom threshold (1.35).
        assert!(should_use_tiled_rendering(595.0, 842.0, 1.5));
        // Huge poster at 1.0x -> > 4 Mpx -> tiled even though device_scale <= 1.35.
        assert!(should_use_tiled_rendering(2400.0, 2400.0, 1.0));
        // Invalid inputs never trigger tiling.
        assert!(!should_use_tiled_rendering(0.0, 842.0, 4.0));
        assert!(!should_use_tiled_rendering(595.0, f32::NAN, 4.0));
        assert!(!should_use_tiled_rendering(595.0, 842.0, -1.0));
    }

    #[test]
    fn a4_at_6x_zoom_retina_virtualizes_past_16mpx_seamlessly() {
        let page_w_pt = 595.0_f32;
        let page_h_pt = 842.0_f32;
        let zoom = 6.0_f32;
        let scale_factor = 2.0_f32;
        let display_w_pt = page_w_pt * zoom; // 3570.0 pt
        let display_h_pt = page_h_pt * zoom; // 5052.0 pt

        // Viewport in the middle of the page: 600 x 500 logical pts.
        let vis = [1200.0_f32, 2000.0, 600.0, 500.0];
        let (grid, tiles) =
            compute_visible_page_tiles(page_w_pt, page_h_pt, zoom, scale_factor, vis, 1);

        assert_eq!(grid.page_width_px, 7140);
        assert_eq!(grid.page_height_px, 10104);
        assert!((grid.page_width_px as u64) * (grid.page_height_px as u64) > 16 * 1024 * 1024);
        assert_eq!(grid.cols, 14); // ceil(7140 / 512)
        assert_eq!(grid.rows, 20); // ceil(10104 / 512)
        assert_eq!(grid.scale_q, TileKey::quantize(12.0));

        // Ensure we only requested the visible tiles + 1-tile halo, not all 280 tiles.
        assert!(tiles.len() < grid.total_tiles());

        // Primary tiles must strictly precede halo tiles and be sorted center-outward.
        let first_halo = tiles.iter().position(|t| !t.primary);
        assert!(first_halo.is_some(), "expected 1-tile halo prefetch ring");
        let split = first_halo.unwrap();
        assert!(tiles[..split].iter().all(|t| t.primary));
        assert!(tiles[split..].iter().all(|t| !t.primary));

        let cx = (vis[0] + vis[2] * 0.5) * scale_factor;
        let cy = (vis[1] + vis[3] * 0.5) * scale_factor;
        let dist_sq = |t: &VisibleTileSpec| {
            let x0 = t.col as f32 * TILE_SIZE as f32;
            let y0 = t.row as f32 * TILE_SIZE as f32;
            let x1 = (x0 + TILE_SIZE as f32).min(grid.page_width_px as f32);
            let y1 = (y0 + TILE_SIZE as f32).min(grid.page_height_px as f32);
            let dx = (x0 + x1) * 0.5 - cx;
            let dy = (y0 + y1) * 0.5 - cy;
            dx * dx + dy * dy
        };
        for pair in tiles[..split].windows(2) {
            assert!(
                dist_sq(&pair[0]) <= dist_sq(&pair[1]) + 1e-3,
                "primary tiles must be sorted center-outward"
            );
        }
        for pair in tiles[split..].windows(2) {
            assert!(
                dist_sq(&pair[0]) <= dist_sq(&pair[1]) + 1e-3,
                "halo tiles must be sorted center-outward"
            );
        }

        // Full-page coverage check: sum of tile logical-point widths/heights equals display size
        // exactly with zero gaps between neighbors.
        let (_, all_tiles) = compute_visible_page_tiles(
            page_w_pt,
            page_h_pt,
            zoom,
            scale_factor,
            [0.0, 0.0, display_w_pt, display_h_pt],
            0,
        );
        assert_eq!(all_tiles.len(), grid.total_tiles());

        let mut row0: Vec<&VisibleTileSpec> = all_tiles.iter().filter(|t| t.row == 0).collect();
        row0.sort_by_key(|t| t.col);
        assert_eq!(row0.first().unwrap().x_pt, 0.0);
        for pair in row0.windows(2) {
            assert_eq!(
                pair[0].x_pt + pair[0].w_pt,
                pair[1].x_pt,
                "horizontal gap between col {} and {}",
                pair[0].col,
                pair[1].col
            );
        }
        let last_col = row0.last().unwrap();
        assert_eq!(last_col.x_pt + last_col.w_pt, display_w_pt);

        let mut col0: Vec<&VisibleTileSpec> = all_tiles.iter().filter(|t| t.col == 0).collect();
        col0.sort_by_key(|t| t.row);
        assert_eq!(col0.first().unwrap().y_pt, 0.0);
        for pair in col0.windows(2) {
            assert_eq!(
                pair[0].y_pt + pair[0].h_pt,
                pair[1].y_pt,
                "vertical gap between row {} and {}",
                pair[0].row,
                pair[1].row
            );
        }
        let last_row = col0.last().unwrap();
        assert_eq!(last_row.y_pt + last_row.h_pt, display_h_pt);
    }

    /// Every tile must end on the device pixel where the next one starts, after GPUI has rounded
    /// position and size separately. A gap shows the coarser page bitmap as a line through the text.
    #[test]
    fn neighbouring_tiles_meet_on_device_pixels_at_every_zoom() {
        // As GPUI's `round_to_device_pixel`: midpoints go towards zero.
        let device_px = |pt: f32, scale: f32| (pt * scale - 0.5).ceil() as i64;
        let (page_w_pt, page_h_pt) = (612.0_f32, 792.0_f32);

        for scale in [1.0_f32, 1.2, 1.25, 1.5, 5.0 / 3.0, 2.0] {
            for step in 0..200 {
                let zoom = 1.4 + step as f32 * 0.02;
                let whole_page = [0.0, 0.0, page_w_pt * zoom, page_h_pt * zoom];
                let (grid, tiles) =
                    compute_visible_page_tiles(page_w_pt, page_h_pt, zoom, scale, whole_page, 0);
                assert_eq!(tiles.len(), grid.total_tiles());

                for tile in &tiles {
                    let right = device_px(tile.x_pt, scale) + device_px(tile.w_pt, scale);
                    let bottom = device_px(tile.y_pt, scale) + device_px(tile.h_pt, scale);
                    for next in &tiles {
                        if next.row == tile.row && next.col == tile.col + 1 {
                            assert_eq!(right, device_px(next.x_pt, scale), "columns, zoom {zoom}, scale {scale}");
                        }
                        if next.col == tile.col && next.row == tile.row + 1 {
                            assert_eq!(bottom, device_px(next.y_pt, scale), "rows, zoom {zoom}, scale {scale}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn extreme_zoom_clamps_safely_at_u16_max_device_pixels() {
        let (grid, tiles) = compute_visible_page_tiles(
            595.0,
            842.0,
            100.0,
            2.0,
            [0.0, 0.0, 500.0, 500.0],
            1,
        );
        assert!(grid.page_width_px <= MAX_PAGE_SIDE_PX);
        assert!(grid.page_height_px <= MAX_PAGE_SIDE_PX);
        assert!(grid.page_height_px == MAX_PAGE_SIDE_PX || grid.page_height_px >= MAX_PAGE_SIDE_PX - 4);
        assert!(!tiles.is_empty());
        // Verify quantized scale itself stays within the u16 ceiling.
        let s = grid.scale_q as f64 / 256.0;
        assert!((842.0 * s).round() <= MAX_PAGE_SIDE_PX as f64);
    }

    #[test]
    fn offscreen_and_degenerate_viewports_return_no_tiles() {
        let (grid, tiles) =
            compute_visible_page_tiles(595.0, 842.0, 2.0, 2.0, [2000.0, 0.0, 400.0, 400.0], 1);
        assert!(!grid.is_empty());
        assert!(tiles.is_empty());

        let (empty, no_tiles) =
            compute_visible_page_tiles(0.0, 842.0, 2.0, 2.0, [0.0, 0.0, 400.0, 400.0], 1);
        assert!(empty.is_empty());
        assert!(no_tiles.is_empty());
    }
}
