//! RaTeX layout, hardened SVG conversion, and sharp device-pixel rasterization via resvg.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock};

use gpui::{Hsla, Image, ImageFormat, RenderImage, SvgRenderer};
use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
use ratex_svg::{SvgOptions, render_to_svg};
use ratex_types::{display_item::DisplayList, math_style::MathStyle};
use resvg::tiny_skia::{Pixmap, Transform};

use super::safety::{
    MAX_DISPLAY_ITEMS, MAX_LAYOUT_HEIGHT_EM, MAX_LAYOUT_WIDTH_EM, ensure_contrast,
    hsla_to_ratex_color, prepare_source, sanitize_ast,
};

/// Maximum SVG document size passed into usvg.
pub(crate) const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
/// Maximum single side of a rasterized formula bitmap in device pixels.
pub(crate) const MAX_RASTER_DIM_PX: u32 = 2048;
/// Maximum total pixels of a rasterized formula bitmap (8 MiB RGBA).
pub(crate) const MAX_RASTER_PIXELS: u64 = 2 * 1024 * 1024;

/// A parsed, sanitized, and laid-out formula whose exact TeX metrics are known.
#[derive(Clone, Debug)]
pub(crate) struct PreparedFormula {
    pub(crate) display_list: Arc<DisplayList>,
    pub(crate) width_em: f32,
    pub(crate) height_em: f32,
    pub(crate) depth_em: f32,
    pub(crate) item_count: usize,
}

/// A rasterized formula bitmap with exact logical dimensions and TeX baseline offset.
#[derive(Clone)]
pub(crate) struct RasterizedFormula {
    pub(crate) image: Arc<RenderImage>,
    pub(crate) logical_width: f32,
    pub(crate) logical_height: f32,
    /// Distance in logical pixels from the top of the image to the TeX baseline.
    pub(crate) baseline_from_top: f32,
    /// Distance in logical pixels from the TeX baseline to the bottom of the image.
    pub(crate) below_baseline: f32,
    /// Exact RGBA bitmap memory footprint in bytes, used for cache accounting.
    pub(crate) byte_size: usize,
}

/// Hardened usvg options: no resources directory, no filesystem/URL image resolution,
/// no data-URI image decoding, and an empty font database.
static HARDENED_USVG_OPTIONS: LazyLock<usvg::Options<'static>> = LazyLock::new(|| usvg::Options {
    resources_dir: None,
    image_href_resolver: usvg::ImageHrefResolver {
        resolve_data: Box::new(|_, _, _| None),
        resolve_string: Box::new(|_, _| None),
    },
    fontdb: Arc::new(usvg::fontdb::Database::new()),
    ..Default::default()
});

/// Parses, sanitizes, and lays out `tex` into a bounded [`PreparedFormula`].
/// Never panics; returns `None` on invalid input, safety limit breach, or layout failure.
pub(crate) fn prepare_formula(
    tex: &str,
    display: bool,
    fg: Hsla,
    bg: Hsla,
) -> Option<PreparedFormula> {
    let source = prepare_source(tex).ok()?;
    let fg_color = hsla_to_ratex_color(fg);
    let bg_color = hsla_to_ratex_color(bg);

    catch_unwind(AssertUnwindSafe(move || {
        let mut ast = ratex_parser::parse(&source).ok()?;
        sanitize_ast(&mut ast).ok()?;

        let opts = LayoutOptions::default()
            .with_style(if display {
                MathStyle::Display
            } else {
                MathStyle::Text
            })
            .with_color(fg_color);
        let root = layout(&ast, &opts);
        validate_layout(&root).ok()?;

        let total_h = root.height + root.depth;
        if !root.width.is_finite()
            || !root.height.is_finite()
            || !root.depth.is_finite()
            || root.width < 0.0
            || root.height < 0.0
            || root.depth < 0.0
            || root.width > MAX_LAYOUT_WIDTH_EM
            || total_h > MAX_LAYOUT_HEIGHT_EM
        {
            return None;
        }

        let mut list = to_display_list(&root);
        if list.items.len() > MAX_DISPLAY_ITEMS {
            return None;
        }
        let list_total_h = list.height + list.depth;
        if !list.width.is_finite()
            || !list.height.is_finite()
            || !list.depth.is_finite()
            || list.width > MAX_LAYOUT_WIDTH_EM
            || list_total_h > MAX_LAYOUT_HEIGHT_EM
        {
            return None;
        }

        ensure_contrast(&mut list, fg_color, bg_color);

        let item_count = list.items.len();
        let width_em = list.width.max(0.0) as f32;
        let height_em = list.height.max(0.0) as f32;
        let depth_em = list.depth.max(0.0) as f32;
        Some(PreparedFormula {
            display_list: Arc::new(list),
            width_em,
            height_em,
            depth_em,
            item_count,
        })
    }))
    .ok()
    .flatten()
}

/// Estimates rasterized device pixels for a prepared formula at `em_px` and `scale`.
pub(crate) fn estimate_device_pixels(prepared: &PreparedFormula, em_px: f32, scale: f32) -> u64 {
    let pad = aa_pad(scale) * 2.0;
    let w = ((prepared.width_em * em_px + pad) * scale).ceil().max(1.0) as u64;
    let h = (((prepared.height_em + prepared.depth_em) * em_px + pad) * scale)
        .ceil()
        .max(1.0) as u64;
    w.saturating_mul(h)
}

/// Estimates logical metrics `(width, above_baseline, below_baseline)` before rasterization,
/// used to reserve space while a large formula draws in the background.
pub(crate) fn estimated_metrics(
    prepared: &PreparedFormula,
    em_px: f32,
    scale: f32,
) -> (f32, f32, f32) {
    let pad = aa_pad(scale);
    let width = (prepared.width_em * em_px + pad * 2.0).max(1.0);
    let above = (prepared.height_em * em_px + pad).max(0.5);
    let below = (prepared.depth_em * em_px + pad).max(0.5);
    (width, above, below)
}

fn aa_pad(scale: f32) -> f32 {
    let scale = scale.max(0.5);
    (1.0 / scale).max(0.5)
}

/// Rasterizes a [`PreparedFormula`] at `em_px` logical font size and `scale` DPI factor.
/// Enforces pixel and SVG limits before allocating the bitmap.
pub(crate) fn rasterize_prepared(
    prepared: &PreparedFormula,
    em_px: f32,
    scale: f32,
    svg_renderer: SvgRenderer,
) -> Option<RasterizedFormula> {
    if !em_px.is_finite() || !scale.is_finite() || em_px <= 0.0 || scale <= 0.0 {
        return None;
    }

    catch_unwind(AssertUnwindSafe(move || {
        let em = f64::from(em_px);
        let raw_svg = render_to_svg(
            &prepared.display_list,
            &SvgOptions {
                font_size: em,
                padding: 0.0,
                stroke_width: (em / 25.0).max(0.55),
                embed_glyphs: true,
                font_dir: String::new(),
            },
        );
        if raw_svg.len() > MAX_SVG_BYTES {
            return None;
        }

        let nom_w = (prepared.width_em * em_px).max(0.5);
        let nom_h = ((prepared.height_em + prepared.depth_em) * em_px).max(0.5);
        let px_svg = rewrite_svg_root_px(&raw_svg, nom_w, nom_h)?;

        let tree = usvg::Tree::from_data(px_svg.as_bytes(), &HARDENED_USVG_OPTIONS).ok()?;
        let stroke_box = tree.root().abs_stroke_bounding_box();
        let fill_box = tree.root().abs_bounding_box();

        let mut ink_left = 0.0_f32;
        let mut ink_top = 0.0_f32;
        let mut ink_right = nom_w;
        let mut ink_bottom = nom_h;
        for b in [stroke_box, fill_box] {
            if b.width() > 0.0 && b.height() > 0.0 {
                ink_left = ink_left.min(b.left());
                ink_top = ink_top.min(b.top());
                ink_right = ink_right.max(b.right());
                ink_bottom = ink_bottom.max(b.bottom());
            }
        }

        let pad = aa_pad(scale);
        let left = ink_left - pad;
        let top = ink_top - pad;
        let right = ink_right + pad;
        let bottom = ink_bottom + pad;

        let raw_w = (right - left) * scale;
        let raw_h = (bottom - top) * scale;
        if !raw_w.is_finite() || !raw_h.is_finite() || raw_w <= 0.0 || raw_h <= 0.0 {
            return None;
        }

        let dev_w = raw_w.ceil().max(1.0) as u64;
        let dev_h = raw_h.ceil().max(1.0) as u64;
        if dev_w > u64::from(MAX_RASTER_DIM_PX)
            || dev_h > u64::from(MAX_RASTER_DIM_PX)
            || dev_w.saturating_mul(dev_h) > MAX_RASTER_PIXELS
        {
            return None;
        }

        let dev_w = dev_w as u32;
        let dev_h = dev_h as u32;
        let mut pixmap = Pixmap::new(dev_w, dev_h)?;
        let transform = Transform::from_row(scale, 0.0, 0.0, scale, -left * scale, -top * scale);
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let image = pixmap_to_render_image(&pixmap, svg_renderer)?;
        let logical_width = dev_w as f32 / scale;
        let logical_height = dev_h as f32 / scale;
        let baseline_from_top = (prepared.height_em * em_px) - top;
        let below_baseline = (logical_height - baseline_from_top).max(0.0);
        let byte_size = (dev_w as usize)
            .saturating_mul(dev_h as usize)
            .saturating_mul(4);

        Some(RasterizedFormula {
            image,
            logical_width,
            logical_height,
            baseline_from_top,
            below_baseline,
            byte_size,
        })
    }))
    .ok()
    .flatten()
}

/// Replaces RaTeX's `pt`-sized `<svg ...>` tag with an identical `px` viewport so usvg does
/// not apply a 96/72 pt-to-px scale factor.
fn rewrite_svg_root_px(svg: &str, width: f32, height: f32) -> Option<String> {
    let open = svg.find('>')?;
    let close = svg.rfind("</svg>")?;
    if open + 1 > close {
        return None;
    }
    let body = &svg[open + 1..close];
    let mut out = String::with_capacity(body.len() + 128);
    use std::fmt::Write;
    let _ = write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\">{body}</svg>"
    );
    Some(out)
}

/// Converts a premultiplied RGBA `tiny_skia::Pixmap` into a GPUI `RenderImage` via an
/// uncompressed P7 PAM header (no zlib compression cost).
fn pixmap_to_render_image(pixmap: &Pixmap, svg_renderer: SvgRenderer) -> Option<Arc<RenderImage>> {
    let w = pixmap.width();
    let h = pixmap.height();
    let src = pixmap.data();
    let header =
        format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n");
    let mut pam = Vec::with_capacity(header.len() + src.len());
    pam.extend_from_slice(header.as_bytes());
    for px in src.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            pam.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            pam.extend_from_slice(px);
        } else {
            let af = f32::from(a);
            let unpremul = |c: u8| ((f32::from(c) * 255.0 / af).round().clamp(0.0, 255.0)) as u8;
            pam.extend_from_slice(&[unpremul(px[0]), unpremul(px[1]), unpremul(px[2]), a]);
        }
    }
    Image::from_bytes(ImageFormat::Pnm, pam)
        .to_image_data(svg_renderer)
        .ok()
}

/// Parses raw SVG bytes with our hardened options (exposed for safety unit tests).
#[cfg(test)]
pub(crate) fn parse_svg_hardened(bytes: &[u8]) -> Result<usvg::Tree, usvg::Error> {
    usvg::Tree::from_data(bytes, &HARDENED_USVG_OPTIONS)
}
