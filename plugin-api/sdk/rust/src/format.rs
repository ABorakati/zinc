//! Helpers for a document-format plugin (the `format` feature, world `plugin-format`).
//!
//! The host asks for page sizes in points (1/72 inch) and for boxes as fractions of the page from its top-left
//! corner (see `plugin-api/wit/format.wit`). Scanned formats think in pixels at some resolution, often with the
//! origin at the bottom left; these turn one into the other.

use crate::callbacks::document_format::PageSize;

/// The size in points of a page scanned at `dpi` that is `width_px` x `height_px` pixels. A `dpi` of 0 is read
/// as 300, the usual scanning resolution.
pub fn page_size_from_pixels(width_px: u32, height_px: u32, dpi: u32) -> PageSize {
    let dpi = if dpi == 0 { 300.0 } else { dpi as f32 };
    PageSize {
        width: (width_px.max(1) as f32) * 72.0 / dpi,
        height: (height_px.max(1) as f32) * 72.0 / dpi,
    }
}

/// A box in page fractions (`x`, `y`, `width`, `height`, from the top left), clamped to the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frac {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Frac {
    /// From a pixel rectangle whose origin is the top-left corner of a `page_w` x `page_h` page.
    pub fn from_top_left(x: f32, y: f32, w: f32, h: f32, page_w: f32, page_h: f32) -> Self {
        let pw = page_w.max(1.0);
        let ph = page_h.max(1.0);
        let x0 = (x / pw).clamp(0.0, 1.0);
        let y0 = (y / ph).clamp(0.0, 1.0);
        let x1 = ((x + w) / pw).clamp(x0, 1.0);
        let y1 = ((y + h) / ph).clamp(y0, 1.0);
        Self { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
    }

    /// From a pixel rectangle whose origin is the bottom-left corner (`y` grows upward, `y` is the bottom edge),
    /// as in DjVu and PDF.
    pub fn from_bottom_left(x: f32, y: f32, w: f32, h: f32, page_w: f32, page_h: f32) -> Self {
        Self::from_top_left(x, page_h - (y + h), w, h, page_w, page_h)
    }

    /// `true` when the box has no area.
    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_from_pixels() {
        let s = page_size_from_pixels(2550, 3300, 300);
        assert!((s.width - 612.0).abs() < 0.01 && (s.height - 792.0).abs() < 0.01);
        assert_eq!(page_size_from_pixels(300, 300, 0).width, 72.0);
    }

    #[test]
    fn bottom_left_flips_y() {
        let f = Frac::from_bottom_left(10.0, 80.0, 20.0, 10.0, 100.0, 100.0);
        assert!((f.y - 0.10).abs() < 1e-6 && (f.height - 0.10).abs() < 1e-6 && (f.x - 0.10).abs() < 1e-6);
        let c = Frac::from_top_left(-5.0, 95.0, 20.0, 20.0, 100.0, 100.0);
        assert_eq!((c.x, c.y), (0.0, 0.95));
        assert!((c.width - 0.15).abs() < 1e-6 && (c.height - 0.05).abs() < 1e-6);
    }
}
