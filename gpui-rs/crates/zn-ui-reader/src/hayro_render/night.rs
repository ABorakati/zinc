// Adapted from anomalyco/darkline (`crates/core/src/hayro/render/night.rs`).
// Licensed under Apache-2.0 OR MIT.

//! Perceptual Oklab dark mode and warm sepia paper mapping.
//! Applied once, before a paint or image reaches either the CPU canvas or a recorded display list.

use super::RenderTheme;
use hayro::hayro_interpret::{ImageData, LumaData};
use hayro::vello_cpu::color::{AlphaColor, LinearSrgb, Oklab, Srgb};
use std::sync::LazyLock;

const SEPIA_R: u16 = 244;
const SEPIA_G: u16 = 236;
const SEPIA_B: u16 = 216;

impl RenderTheme {
    /// Background color for clearing the canvas or blank tile margins.
    pub fn bg_color(self) -> AlphaColor<Srgb> {
        match self {
            Self::Normal => AlphaColor::from_rgba8(255, 255, 255, 255),
            Self::Dark => AlphaColor::from_rgba8(24, 24, 26, 255),
            Self::Sepia => AlphaColor::from_rgba8(244, 236, 216, 255),
        }
    }

    /// Background color encoded as GPUI premultiplied BGRA8 bytes.
    pub fn bg_bgra8(self) -> [u8; 4] {
        match self {
            Self::Normal => [255, 255, 255, 255],
            Self::Dark => [26, 24, 24, 255],
            Self::Sepia => [216, 236, 244, 255],
        }
    }

    /// Map a straight-alpha sRGB paint.
    pub fn ink(self, rgba: [u8; 4], text: bool) -> [u8; 4] {
        self.paint(rgba, text, false)
    }

    pub(super) fn paint(self, rgba: [u8; 4], text: bool, highlight: bool) -> [u8; 4] {
        match self {
            Self::Normal => rgba,
            Self::Sepia => sepia_rgba(rgba),
            Self::Dark => {
                let [r, g, b, a] = rgba;
                if r == g && g == b {
                    return neutral(r, a);
                }
                night(AlphaColor::from_rgba8(r, g, b, a), text, highlight)
                    .to_rgba8()
                    .to_u8_array()
            }
        }
    }

    /// A mesh commonly repeats the same 8-bit colour across hundreds of adjacent pixels.
    /// Cache the unassociated colour, not the alpha, and keep the Normal path allocation-free.
    pub(super) fn texture_mapper(self) -> impl FnMut([f32; 4]) -> AlphaColor<Srgb> {
        let mut cache = (self != Self::Normal).then(|| vec![None; 256]);
        move |sample| {
            let color = AlphaColor::<Srgb>::new(sample);
            let Some(table) = &mut cache else {
                return color;
            };
            let [r, g, b, _] = color.to_rgba8().to_u8_array();
            let index = r
                .wrapping_mul(17)
                .wrapping_add(g.wrapping_mul(5))
                .wrapping_add(b);
            let slot = &mut table[index as usize];
            if let Some((key, mapped)) = *slot
                && key == [r, g, b]
            {
                return AlphaColor::<Srgb>::new(mapped).with_alpha(sample[3]);
            }
            let [r1, g1, b1, _] = self.ink([r, g, b, 255], false);
            let mapped = AlphaColor::<Srgb>::from_rgba8(r1, g1, b1, 255);
            *slot = Some(([r, g, b], mapped.components));
            mapped.with_alpha(sample[3])
        }
    }

    pub(super) fn shade(self, rgba: [f32; 4]) -> AlphaColor<Srgb> {
        let color = AlphaColor::new(rgba);
        match self {
            Self::Normal => color,
            Self::Dark => night(color, false, false),
            Self::Sepia => {
                let [r, g, b, a] = sepia_rgba(color.to_rgba8().to_u8_array());
                AlphaColor::from_rgba8(r, g, b, a)
            }
        }
    }
}

/// Tint an sRGB color onto warm sepia stock (`#F4ECD8`).
#[inline]
pub(super) fn sepia_rgba([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    [
        ((u16::from(r) * SEPIA_R + 127) / 255) as u8,
        ((u16::from(g) * SEPIA_G + 127) / 255) as u8,
        ((u16::from(b) * SEPIA_B + 127) / 255) as u8,
        a,
    ]
}

// A soft neutral ramp with a little extra separation for midtone rules and small print.
// Maps gray 255 (paper) -> [24, 24, 26] (`#18181A`) and gray 0 (ink) -> [216, 216, 218].
pub(super) fn neutral(gray: u8, alpha: u8) -> [u8; 4] {
    let g = u32::from(gray);
    let y = 216 - ((g * (765 + g) * 192 + 130050) / 260100) as u8;
    [y, y, y + 2, alpha]
}

fn night(color: AlphaColor<Srgb>, text: bool, highlight: bool) -> AlphaColor<Srgb> {
    let [r, g, blue, alpha] = color.components;
    let spread = r.max(g).max(blue) - r.min(g).min(blue);
    let [l, a, b, _] = color.convert::<Oklab>().components;
    // Near neutrals follow the same ramp as black type and white paper. Reflect lightness
    // on the neutral axis; retain more of the original lightness of saturated chart colours
    // so the bright end of a colour scale still stands out. Highlights need room for ink.
    let accent = (spread * 2.5).min(1.0);
    let gray = ((r * 0.213 + g * 0.715 + blue * 0.072) * 255.0).round() as u8;
    static BASE: LazyLock<[f32; 256]> = LazyLock::new(|| {
        std::array::from_fn(|i| {
            let [r, g, b, _] = neutral(i as u8, 255);
            AlphaColor::<Srgb>::from_rgba8(r, g, b, 255)
                .convert::<Oklab>()
                .components[0]
        })
    });
    let base = BASE[gray as usize];
    let vivid = if highlight {
        0.43
    } else if text {
        0.76
    } else {
        (0.93 - l * 0.72).max(l * 0.91).max(0.59)
    };
    let target = base + (vivid - base) * accent;
    // Reducing both chromatic axes together keeps the hue. Clipping RGB instead shifts
    // saturated blues to purple and makes distinct chart series look the same.
    let at = |c| AlphaColor::<Oklab>::new([target, a * c, b * c, alpha]).convert::<LinearSrgb>();
    let mut high = 1.0;
    let mut low = 0.0;
    let mut c = high;
    for _ in 0..7 {
        let rgb = at(c);
        if rgb.components[..3].iter().all(|x| (0.0..=1.0).contains(x)) {
            if c == 1.0 {
                return rgb.convert();
            }
            low = c;
        } else {
            high = c;
        }
        c = (low + high) * 0.5;
    }
    at(low).convert()
}

fn luma([r, g, b]: [u8; 3]) -> u8 {
    ((54 * u16::from(r) + 183 * u16::from(g) + 19 * u16::from(b) + 128) >> 8) as u8
}

fn spread([r, g, b]: [u8; 3]) -> u8 {
    r.max(g).max(b) - r.min(g).min(b)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageKind {
    Photo,
    Scan,
    Drawing,
    Glyph,
}

/// Whole-image 4,096-sample LCG stratified classifier.
/// Distinguishes full-page scans, transparent dark line drawings, and Type 3 glyph bitmaps
/// from photographs, microscopy images, and colorful raster figures.
fn classify_image(
    image: &ImageData,
    alpha: Option<&LumaData>,
    paper_sized: bool,
    glyph: bool,
) -> ImageKind {
    if !paper_sized && !glyph && alpha.is_none() {
        return ImageKind::Photo;
    }
    let (w, h, pixels) = match image {
        ImageData::Luma(i) => (i.width, i.height, i.data.len()),
        ImageData::Rgb(i) => (i.width, i.height, i.data.len() / 3),
    };
    if pixels == 0 || u64::from(w) * u64::from(h) != pixels as u64 {
        return ImageKind::Photo;
    }
    if let Some(m) = alpha
        && (m.data.is_empty() || u64::from(m.width) * u64::from(m.height) != m.data.len() as u64)
    {
        return ImageKind::Photo;
    }
    let mut visible = 0;
    let mut transparent = false;
    let mut coloured = 0;
    let mut paper = 0;
    let mut dark = 0;
    // Stratify the samples: a regular stride along a text scan can land between every line.
    let mut seed = 17u32;
    let count = pixels.min(4096);
    for n in 0..count {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let i = ((n as u64 * 65536 + (seed >> 16) as u64) * pixels as u64
            / (count as u64 * 65536)) as usize;
        if let Some(mask) = alpha {
            let x = (i as u64 % u64::from(w)) * u64::from(mask.width) / u64::from(w);
            let y = (i as u64 / u64::from(w)) * u64::from(mask.height) / u64::from(h);
            let opacity = mask.data[(y * u64::from(mask.width) + x) as usize];
            transparent |= opacity < 240;
            if opacity < 12 {
                continue;
            }
        }
        let y = match image {
            ImageData::Luma(gray) => gray.data[i],
            ImageData::Rgb(rgb) => {
                let sample = rgb.data.as_chunks::<3>().0[i];
                let y = luma(sample);
                // Cream stock and the pale background plane of a segmented scan are paper.
                coloured += i32::from(spread(sample) > if y >= 200 { 64 } else { 28 });
                y
            }
        };
        visible += 1;
        paper += i32::from(y >= 200);
        dark += i32::from(y <= 80);
    }
    if visible == 0 {
        return ImageKind::Photo;
    }
    // Require a dominant paper peak and few midtones, or transparent dark line work.
    // A small stamp or highlighter need not disqualify an otherwise neutral page.
    let scan = paper_sized && paper * 100 >= visible * 56 && (paper + dark) * 100 >= visible * 78;
    let drawing = transparent && dark * 100 >= visible * 80;
    if (!scan && !drawing && !glyph) || coloured * 100 > visible * if scan { 8 } else { 1 } {
        return ImageKind::Photo;
    }
    if scan {
        ImageKind::Scan
    } else if drawing {
        ImageKind::Drawing
    } else {
        ImageKind::Glyph
    }
}

/// Decide on the whole decoded source, before tile clipping, alpha premultiplication or
/// image resampling. Colour spaces (including ICC and CMYK) have already become RGB or gray.
///
/// Returns `true` when the image was classified as a scan/drawing/glyph and inverted onto the
/// dark paper ramp; returns `false` when it is a photograph/figure left completely unchanged.
pub(super) fn adapt(
    image: &mut ImageData,
    alpha: Option<&LumaData>,
    paper_sized: bool,
    glyph: bool,
) -> bool {
    let kind = classify_image(image, alpha, paper_sized, glyph);
    if kind == ImageKind::Photo {
        return false;
    }
    let scan = kind == ImageKind::Scan;
    // Scanner shadows and off-white stock shouldn't turn into luminous borders.
    let ramp: [[u8; 4]; 256] = std::array::from_fn(|i| {
        let value = if scan {
            (i.saturating_sub(16) * 255 / 206).min(255)
        } else {
            i
        };
        neutral(value as u8, 255)
    });
    match image {
        ImageData::Luma(gray) => {
            for p in &mut gray.data {
                *p = ramp[*p as usize][0];
            }
        }
        ImageData::Rgb(rgb) => {
            for sample in rgb.data.as_chunks_mut::<3>().0 {
                let [r, g, b, _] = ramp[luma(*sample) as usize];
                // Ease from paper into coloured marks, rather than leaving a bright fringe
                // where scanner noise crosses a chroma threshold.
                let weight = spread(*sample).saturating_sub(64).min(64);
                *sample = if weight == 0 {
                    [r, g, b]
                } else {
                    let [x, y, z] = *sample;
                    let [u, v, w, _] = RenderTheme::Dark.ink([x, y, z, 255], false);
                    let t = u16::from(weight);
                    let mix = |a, b| ((u16::from(a) * (64 - t) + u16::from(b) * t) / 64) as u8;
                    [mix(r, u), mix(g, v), mix(b, w)]
                };
            }
        }
    }
    true
}

/// Apply warm sepia stock tinting to scans, drawings, and Type 3 glyph bitmaps while keeping
/// photographs and colorful figures in their true colors.
///
/// Returns `true` when the image was tinted as a scan/drawing/glyph.
pub(super) fn adapt_sepia(
    image: &mut ImageData,
    alpha: Option<&LumaData>,
    paper_sized: bool,
    glyph: bool,
) -> bool {
    let kind = classify_image(image, alpha, paper_sized, glyph);
    if kind == ImageKind::Photo {
        return false;
    }
    match image {
        // Luma pixels are tinted during RGBA expansion in `image.rs` (`LumaTint::Sepia`).
        ImageData::Luma(_) => {}
        ImageData::Rgb(rgb) => {
            for sample in rgb.data.as_chunks_mut::<3>().0 {
                let [r, g, b, _] = sepia_rgba([sample[0], sample[1], sample[2], 255]);
                *sample = [r, g, b];
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro::hayro_interpret::RgbData;

    #[test]
    fn dark_theme_maps_paper_and_ink() {
        assert_eq!(RenderTheme::Dark.ink([255, 255, 255, 255], false), [24, 24, 26, 255]);
        assert_eq!(RenderTheme::Dark.ink([0, 0, 0, 255], false), [216, 216, 218, 255]);
        assert_eq!(RenderTheme::Dark.bg_color().to_rgba8().to_u8_array(), [24, 24, 26, 255]);
        assert_eq!(RenderTheme::Dark.bg_bgra8(), [26, 24, 24, 255]);
    }

    #[test]
    fn dark_theme_preserves_saturated_blue_hue_in_oklab() {
        let orig = [0u8, 80, 255, 255];
        let mapped = RenderTheme::Dark.ink(orig, false);
        let [_, a0, b0, _] = AlphaColor::<Srgb>::from_rgba8(orig[0], orig[1], orig[2], 255)
            .convert::<Oklab>()
            .components;
        let [_, a1, b1, _] = AlphaColor::<Srgb>::from_rgba8(mapped[0], mapped[1], mapped[2], 255)
            .convert::<Oklab>()
            .components;
        let hue0 = b0.atan2(a0);
        let hue1 = b1.atan2(a1);
        let mut diff = (hue1 - hue0).abs();
        if diff > std::f32::consts::PI {
            diff = std::f32::consts::TAU - diff;
        }
        assert!(
            diff < 0.15,
            "blue hue shifted excessively in Oklab: orig={hue0:.4} mapped={hue1:.4} diff={diff:.4} mapped_rgb={mapped:?}"
        );
        // Must remain clearly blue (blue channel dominates red and green).
        assert!(mapped[2] > mapped[0] && mapped[2] > mapped[1], "mapped={mapped:?}");
    }

    #[test]
    fn sepia_theme_tints_white_and_preserves_black() {
        assert_eq!(RenderTheme::Sepia.ink([255, 255, 255, 255], false), [244, 236, 216, 255]);
        assert_eq!(RenderTheme::Sepia.ink([0, 0, 0, 255], false), [0, 0, 0, 255]);
        assert_eq!(RenderTheme::Sepia.bg_bgra8(), [216, 236, 244, 255]);
    }

    #[test]
    fn adapt_preserves_colorful_photo() {
        let (w, h) = (64u32, 64u32);
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255) / w) as u8;
                let g = ((y * 255) / h) as u8;
                let b = (((x + y) * 127) / w) as u8;
                data.extend_from_slice(&[r, g, b]);
            }
        }
        let orig = data.clone();
        let mut img = ImageData::Rgb(RgbData {
            data,
            width: w,
            height: h,
            interpolate: true,
            scale_factors: (1.0, 1.0),
        });
        assert!(!adapt(&mut img, None, true, false));
        let ImageData::Rgb(after) = img else {
            unreachable!()
        };
        assert_eq!(after.data, orig);
    }

    #[test]
    fn adapt_inverts_scanned_text_page_rgb_and_luma() {
        let (w, h) = (100u32, 100u32);
        let total = (w * h) as usize;
        // 85% white paper, 15% dark ink.
        let mut luma_data = vec![250u8; total];
        let mut rgb_data = vec![250u8; total * 3];
        for i in 0..(total * 15 / 100) {
            luma_data[i] = 20;
            rgb_data[i * 3] = 20;
            rgb_data[i * 3 + 1] = 20;
            rgb_data[i * 3 + 2] = 20;
        }
        let mut img_luma = ImageData::Luma(LumaData {
            data: luma_data,
            width: w,
            height: h,
            interpolate: false,
            scale_factors: (1.0, 1.0),
        });
        assert!(adapt(&mut img_luma, None, true, false));
        let ImageData::Luma(after_luma) = img_luma else {
            unreachable!()
        };
        assert!(after_luma.data[0] > 180, "dark ink should invert light: {}", after_luma.data[0]);
        assert!(
            after_luma.data[total - 1] < 40,
            "white paper should invert dark: {}",
            after_luma.data[total - 1]
        );

        let mut img_rgb = ImageData::Rgb(RgbData {
            data: rgb_data,
            width: w,
            height: h,
            interpolate: false,
            scale_factors: (1.0, 1.0),
        });
        assert!(adapt(&mut img_rgb, None, true, false));
        let ImageData::Rgb(after_rgb) = img_rgb else {
            unreachable!()
        };
        assert!(after_rgb.data[0] > 180, "dark ink should invert light: {}", after_rgb.data[0]);
        assert!(
            after_rgb.data[(total - 1) * 3] < 40,
            "white paper should invert dark: {}",
            after_rgb.data[(total - 1) * 3]
        );
    }

    #[test]
    fn adapt_inverts_transparent_dark_line_diagram() {
        let (w, h) = (64u32, 64u32);
        let total = (w * h) as usize;
        // 85% opaque dark ink, 15% transparent background (not paper-sized).
        let mut rgb_data = vec![15u8; total * 3];
        let mut alpha_data = vec![255u8; total];
        for i in (total * 85 / 100)..total {
            rgb_data[i * 3] = 255;
            rgb_data[i * 3 + 1] = 255;
            rgb_data[i * 3 + 2] = 255;
            alpha_data[i] = 0;
        }
        let alpha = LumaData {
            data: alpha_data,
            width: w,
            height: h,
            interpolate: false,
            scale_factors: (1.0, 1.0),
        };
        let mut img = ImageData::Rgb(RgbData {
            data: rgb_data,
            width: w,
            height: h,
            interpolate: false,
            scale_factors: (1.0, 1.0),
        });
        assert!(adapt(&mut img, Some(&alpha), false, false));
        let ImageData::Rgb(after) = img else {
            unreachable!()
        };
        assert!(after.data[0] > 180, "dark stroke should invert light: {}", after.data[0]);
    }
}
