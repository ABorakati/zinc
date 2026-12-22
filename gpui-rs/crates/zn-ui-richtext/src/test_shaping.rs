//! Test shaping that returns right-to-left text the way the platforms do:
//! glyphs in visual (left to right on screen) order, with the byte indices of
//! a right-to-left run running backwards. The ordering is a small subset of the
//! Unicode bidi algorithm: strong letters, neutrals between two runs of the same
//! direction take it (else the paragraph's), digits and Latin letters inside a
//! right-to-left paragraph sit one level up, trailing spaces go to the paragraph
//! level, and runs are reversed from the highest level down (rule L2).

use crate::bidi;
use gpui::{
    Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, LineLayout, NoopTextSystem, Pixels, PlatformTextSystem, RenderGlyphParams, ShapedGlyph, ShapedGlyphs,
    ShapedRun, Size, TextRenderingMode, point, px,
};
use std::borrow::Cow;

/// Byte index of each character of `text`, in the order drawn left to right.
pub fn visual_order(text: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();
    let base = bidi::rtl_line(text);
    let strong = |c: char| {
        if c == '\u{200F}' || bidi::is_rtl(c) {
            Some(true)
        } else if c == '\u{200E}' || c.is_alphanumeric() {
            Some(false)
        } else {
            None
        }
    };
    let dirs: Vec<Option<bool>> = chars.iter().map(|&(_, c)| strong(c)).collect();
    let mut levels: Vec<u8> = (0..n)
        .map(|i| {
            let rtl = dirs[i].unwrap_or_else(|| {
                let before = dirs[..i].iter().rev().find_map(|d| *d).unwrap_or(base);
                let after = dirs[i + 1..].iter().find_map(|d| *d).unwrap_or(base);
                if before == after { before } else { base }
            });
            match (base, rtl) {
                (false, false) => 0,
                (_, true) => 1,
                (true, false) => 2,
            }
        })
        .collect();
    for i in (0..n).rev() {
        if !chars[i].1.is_whitespace() {
            break;
        }
        levels[i] = base as u8;
    }
    let mut order: Vec<usize> = (0..n).collect();
    let max = levels.iter().copied().max().unwrap_or(0);
    for lvl in (1..=max).rev() {
        let mut i = 0;
        while i < n {
            if levels[order[i]] >= lvl {
                let mut j = i;
                while j < n && levels[order[j]] >= lvl {
                    j += 1;
                }
                order[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
    }
    order.into_iter().map(|i| chars[i].0).collect()
}

/// `text` shaped as the platform would: one glyph `adv` wide per character, in
/// visual order.
pub fn shape_visual(text: &str, adv: f32) -> LineLayout {
    let glyphs: Vec<ShapedGlyph> =
        visual_order(text).into_iter().enumerate().map(|(k, index)| ShapedGlyph { id: GlyphId(1), position: point(px(k as f32 * adv), px(0.)), index, is_emoji: false }).collect();
    let width = px(glyphs.len() as f32 * adv);
    LineLayout { font_size: px(16.), width, ascent: px(12.), descent: px(4.), runs: vec![ShapedRun { font_id: FontId(1), glyphs: ShapedGlyphs::from_vec(glyphs) }], len: text.len() }
}

/// The byte indices drawn in each wrapped row, left to right.
pub fn rows_drawn(layout: &LineLayout, wraps: &[gpui::WrapBoundary]) -> Vec<Vec<usize>> {
    let mut rows = vec![vec![]];
    let mut pending = wraps.iter().peekable();
    for (run_ix, run) in layout.runs.iter().enumerate() {
        for (glyph_ix, g) in run.glyphs.iter().enumerate() {
            if pending.peek().is_some_and(|b| b.run_ix == run_ix && b.glyph_ix == glyph_ix) {
                pending.next();
                rows.push(vec![]);
            }
            rows.last_mut().unwrap().push(g.index);
        }
    }
    rows
}

/// GPUI's no-op text system, with each line put in visual order.
pub struct VisualOrderTextSystem(pub NoopTextSystem);

impl PlatformTextSystem for VisualOrderTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> gpui::Result<()> {
        self.0.add_fonts(fonts)
    }
    fn all_font_names(&self) -> Vec<String> {
        self.0.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> gpui::Result<FontId> {
        self.0.font_id(descriptor)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.0.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> gpui::Result<Bounds<f32>> {
        self.0.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> gpui::Result<Size<f32>> {
        self.0.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> gpui::Result<Bounds<DevicePixels>> {
        self.0.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(&self, params: &RenderGlyphParams, raster_bounds: Bounds<DevicePixels>) -> gpui::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.rasterize_glyph(params, raster_bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut layout = self.0.layout_line(text, font_size, runs);
        if !bidi::has_rtl(text) && !text.contains('\u{200F}') {
            return layout;
        }
        // The no-op system lays one glyph per character in byte order.
        let glyphs: Vec<(ShapedGlyph, FontId)> = layout.runs.iter().flat_map(|r| r.glyphs.iter().map(move |g| (g.clone(), r.font_id))).collect();
        let adv = |k: usize| glyphs.get(k + 1).map_or(layout.width, |g| g.0.position.x) - glyphs[k].0.position.x;
        let mut x = px(0.);
        let mut out: Vec<ShapedRun> = vec![];
        for index in visual_order(text) {
            let Some(k) = glyphs.iter().position(|g| g.0.index == index) else { continue };
            let g = ShapedGlyph { position: point(x, px(0.)), ..glyphs[k].0.clone() };
            x += adv(k);
            match out.last_mut() {
                Some(r) if r.font_id == glyphs[k].1 => r.glyphs.push(g),
                _ => out.push(ShapedRun { font_id: glyphs[k].1, glyphs: ShapedGlyphs::from_vec(vec![g]) }),
            }
        }
        layout.runs = out;
        layout
    }
    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.0.recommended_rendering_mode(font_id, font_size)
    }
}

#[test]
fn visual_order_follows_the_platform() {
    // "اب ab": the Latin word sits at the left end, each run in its own order.
    assert_eq!(visual_order("اب ab"), [5, 6, 4, 2, 0]);
    assert_eq!(visual_order("ab اب"), [0, 1, 2, 5, 3]);
    assert_eq!(visual_order("abc"), [0, 1, 2]);
    // A trailing space sits at the paragraph's end (the left of a right-to-left line).
    assert_eq!(visual_order("اب "), [4, 2, 0]);
}
