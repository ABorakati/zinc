//! Pure-Rust image preprocessing for scanned PDF OCR.
//!
//! Adapted from `storytold/pdfcraft` (`crates/ocr/src/preprocess.rs`, Apache-2.0 / MIT).
//!
//! Fixed pipeline order:
//! (a) DPI normalization to 300 dpi (only when at least one step is enabled),
//! (b) 90/180/270 orientation correction,
//! (c) projection-variance deskew (`-10°..=+10°`),
//! (d) 3×3 median filter denoise,
//! (e) integral-image Sauvola adaptive binarization (`window = 8`, `k = 0.34`, `R = 128`).
//!
//! Every geometric step composes its inverse in `f64` into [`InverseTransform`] so recognized
//! word quads map back accurately into the original raster coordinate space.

use zn_base::error::{CoreError, CoreResult};

use crate::{OcrImageRef, PreprocessOptions, Quad2D, RasterPixelFormat};

/// Maximum permitted raster dimension on either side.
pub const MAX_SIDE: u32 = 16_384;
/// Maximum permitted total raster pixels (64 MP).
pub const MAX_PIXELS: usize = 64_000_000;

/// Owned RGBA8 raster buffer produced by preprocessing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl OwnedRgba {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> CoreResult<Self> {
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidInput("image dimensions must be non-zero".into()));
        }
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(CoreError::InvalidInput("image side exceeds maximum".into()));
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| CoreError::InvalidInput("image pixel count overflow".into()))?;
        if pixels > MAX_PIXELS {
            return Err(CoreError::InvalidInput("image area exceeds maximum".into()));
        }
        let expected = pixels
            .checked_mul(4)
            .ok_or_else(|| CoreError::InvalidInput("image byte length overflow".into()))?;
        if rgba.len() != expected {
            return Err(CoreError::InvalidInput(format!(
                "RGBA buffer length mismatch: got {}, expected {expected}",
                rgba.len()
            )));
        }
        Ok(Self { width, height, rgba })
    }

    /// Borrow as an [`OcrImageRef`].
    pub fn as_ref(&self, dpi: f32) -> OcrImageRef<'_> {
        OcrImageRef {
            data: &self.rgba,
            width: self.width,
            height: self.height,
            format: RasterPixelFormat::Rgba8,
            dpi,
        }
    }

    #[inline]
    fn min_side(&self) -> u32 {
        self.width.min(self.height)
    }

    #[inline]
    fn byte(&self, x: f64, y: f64, ch: usize) -> u8 {
        let cx = x.clamp(0.0, f64::from(self.width.saturating_sub(1))) as usize;
        let cy = y.clamp(0.0, f64::from(self.height.saturating_sub(1))) as usize;
        self.rgba
            .get((cy * self.width as usize + cx) * 4 + ch)
            .copied()
            .unwrap_or(255)
    }
}

/// Exact `f64` affine map `(x, y) -> (a*x + c*y + e, b*x + d*y + f)` mapping coordinates in the
/// preprocessed image back to the original input raster.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InverseTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Default for InverseTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl InverseTransform {
    /// Identity transform.
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Uniform scaling transform.
    pub const fn scale(s: f64) -> Self {
        Self {
            a: s,
            b: 0.0,
            c: 0.0,
            d: s,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Compose `outer(inner(p))`.
    pub fn compose(outer: &Self, inner: &Self) -> Self {
        Self {
            a: outer.a * inner.a + outer.c * inner.b,
            b: outer.b * inner.a + outer.d * inner.b,
            c: outer.a * inner.c + outer.c * inner.d,
            d: outer.b * inner.c + outer.d * inner.d,
            e: outer.a * inner.e + outer.c * inner.f + outer.e,
            f: outer.b * inner.e + outer.d * inner.f + outer.f,
        }
    }

    /// Map a point from the preprocessed image back to the input raster.
    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }

    /// Map all 4 corners of a quad back into the input raster coordinate space.
    pub fn map_quad(&self, quad: Quad2D) -> Quad2D {
        quad.map(|[x, y]| {
            let (ox, oy) = self.apply(x, y);
            [ox, oy]
        })
    }

    /// Map `[left, top, right, bottom]` back to the input raster, rounding outward to whole pixels.
    pub fn map_rect(&self, rect: [f32; 4]) -> [f32; 4] {
        let corners = [
            (rect[0], rect[1]),
            (rect[2], rect[1]),
            (rect[0], rect[3]),
            (rect[2], rect[3]),
        ];
        let mut lo = (f64::INFINITY, f64::INFINITY);
        let mut hi = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut finite = false;
        for (x, y) in corners {
            if !(x.is_finite() && y.is_finite()) {
                continue;
            }
            let (mx, my) = self.apply(f64::from(x), f64::from(y));
            if mx.is_finite() && my.is_finite() {
                finite = true;
                lo = (lo.0.min(mx), lo.1.min(my));
                hi = (hi.0.max(mx), hi.1.max(my));
            }
        }
        if !finite {
            return rect;
        }
        [lo.0.floor() as f32, lo.1.floor() as f32, hi.0.ceil() as f32, hi.1.ceil() as f32]
    }
}

/// Output of [`preprocess`].
#[derive(Debug)]
pub struct Preprocessed {
    pub image: OwnedRgba,
    pub inverse_transform: InverseTransform,
    pub dpi: f32,
    pub skew_degrees: f32,
}

/// Fast check for blank / near-blank pages (uniform color with no ink contrast).
///
/// Samples up to ~100,000 pixels across the raster so even 4K pages finish in well under 1 ms.
pub fn is_blank_page(image: OcrImageRef<'_>) -> bool {
    let (w, h) = (image.width as usize, image.height as usize);
    if w == 0 || h == 0 || image.data.len() < 4 {
        return true;
    }
    let total = w.saturating_mul(h);
    let step = (total / 100_000).max(1);
    let max_idx = (image.data.len() / 4).min(total);
    let mut min_luma = u32::MAX;
    let mut max_luma = 0u32;
    let mut idx = 0usize;
    while idx < max_idx {
        let base = idx * 4;
        let (r, g, b) = match image.format {
            RasterPixelFormat::Rgba8 => (
                u32::from(image.data[base]),
                u32::from(image.data[base + 1]),
                u32::from(image.data[base + 2]),
            ),
            RasterPixelFormat::Bgra8 => (
                u32::from(image.data[base + 2]),
                u32::from(image.data[base + 1]),
                u32::from(image.data[base]),
            ),
        };
        let luma = (299 * r + 587 * g + 114 * b) / 1000;
        if luma < min_luma {
            min_luma = luma;
        }
        if luma > max_luma {
            max_luma = luma;
        }
        // Threshold matches a subtle 12-level contrast spread (ignores faint scanner dust).
        if max_luma - min_luma >= 12 {
            return false;
        }
        idx += step;
    }
    true
}

/// Convert an [`OcrImageRef`] to an owned RGBA8 raster buffer.
pub fn to_owned_rgba(image: OcrImageRef<'_>) -> CoreResult<OwnedRgba> {
    let pixels = (image.width as usize)
        .checked_mul(image.height as usize)
        .ok_or_else(|| CoreError::InvalidInput("pixel count overflow".into()))?;
    let bytes = pixels
        .checked_mul(4)
        .ok_or_else(|| CoreError::InvalidInput("buffer length overflow".into()))?;
    let rgba = match image.format {
        RasterPixelFormat::Rgba8 => image.data[..bytes].to_vec(),
        RasterPixelFormat::Bgra8 => {
            let mut out = vec![255u8; bytes];
            for (dst, src) in out.chunks_exact_mut(4).zip(image.data[..bytes].chunks_exact(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
            out
        }
    };
    OwnedRgba::new(image.width, image.height, rgba)
}

/// Run the fixed preprocessing pipeline on `image`.
pub fn preprocess(image: OcrImageRef<'_>, options: &PreprocessOptions) -> CoreResult<Preprocessed> {
    let mut current = to_owned_rgba(image)?;
    let mut inverse = InverseTransform::identity();
    let mut dpi = if image.dpi.is_finite() && image.dpi >= 1.0 {
        image.dpi
    } else {
        300.0
    };
    let mut skew_degrees = 0.0f32;

    // (a) DPI normalization: only runs when at least one step is enabled.
    if options.any() && dpi < 300.0 {
        let scale = f64::from(300.0 / dpi);
        current = resize_bilinear(&current, scale)?;
        inverse = InverseTransform::compose(&inverse, &InverseTransform::scale(1.0 / scale));
        dpi = 300.0;
    }

    // (b) 90/180/270 orientation correction.
    if options.auto_rotate {
        let (w, h) = (current.width, current.height);
        let turns = detect_orientation(&current);
        if turns != 0 {
            current = rotate_quarter_turns(&current, turns);
            inverse = InverseTransform::compose(&inverse, &inverse_quarter_turns(turns, w, h));
        }
    }

    // (c) Projection-variance deskew.
    if options.deskew
        && let Some(angle) = estimate_skew(&current)
    {
        let (straightened, back) = deskew_rotate(&current, angle);
        current = straightened;
        inverse = InverseTransform::compose(&inverse, &back);
        skew_degrees = angle as f32;
    }

    // (d) 3x3 median denoise.
    if options.denoise {
        current = median3(&current);
    }

    // (e) Integral-image Sauvola binarization.
    if options.binarize {
        current = sauvola(&current);
    }

    Ok(Preprocessed {
        image: current,
        inverse_transform: inverse,
        dpi,
        skew_degrees,
    })
}

fn scaled_size(width: u32, height: u32, scale: f64) -> CoreResult<(u32, u32)> {
    let new_w = (f64::from(width) * scale).ceil();
    let new_h = (f64::from(height) * scale).ceil();
    if !new_w.is_finite()
        || !new_h.is_finite()
        || !(1.0..=f64::from(MAX_SIDE)).contains(&new_w)
        || !(1.0..=f64::from(MAX_SIDE)).contains(&new_h)
    {
        return Err(CoreError::InvalidInput("upscaled image side exceeds maximum".into()));
    }
    let (nw, nh) = (new_w as u32, new_h as u32);
    if (nw as usize).checked_mul(nh as usize).is_none_or(|p| p > MAX_PIXELS) {
        return Err(CoreError::InvalidInput("upscaled image area exceeds maximum".into()));
    }
    Ok((nw, nh))
}

/// Bilinear resize by `scale`, clamped at edges and guarded by `MAX_SIDE` / `MAX_PIXELS`.
pub fn resize_bilinear(image: &OwnedRgba, scale: f64) -> CoreResult<OwnedRgba> {
    let (nw, nh) = scaled_size(image.width, image.height, scale)?;
    let bytes = (nw as usize)
        .checked_mul(nh as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| CoreError::InvalidInput("upscaled buffer size overflow".into()))?;
    let mut out = vec![255u8; bytes];
    for (y, row) in out.chunks_exact_mut(4 * nw as usize).enumerate() {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let sx = (x as f64 + 0.5) / scale - 0.5;
            let sy = (y as f64 + 0.5) / scale - 0.5;
            let (x0, y0) = (sx.floor().max(0.0), sy.floor().max(0.0));
            let (fx, fy) = (sx - x0, sy - y0);
            for (ch, o) in px.iter_mut().enumerate() {
                let blend = |dx: f64, dy: f64| f64::from(image.byte(x0 + dx, y0 + dy, ch));
                let v = blend(0.0, 0.0) * (1.0 - fx) * (1.0 - fy)
                    + blend(1.0, 0.0) * fx * (1.0 - fy)
                    + blend(0.0, 1.0) * (1.0 - fx) * fy
                    + blend(1.0, 1.0) * fx * fy;
                *o = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    OwnedRgba::new(nw, nh, out)
}

/// Rec.601 grayscale conversion.
pub(crate) fn grayscale(image: &OwnedRgba) -> Vec<u8> {
    image
        .rgba
        .chunks_exact(4)
        .map(|p| ((299 * u32::from(p[0]) + 587 * u32::from(p[1]) + 114 * u32::from(p[2])) / 1000).min(255) as u8)
        .collect()
}

/// Detect clockwise quarter-turn correction (`0`, `1`, `2`, or `3`) to orient text upright.
pub fn detect_orientation(image: &OwnedRgba) -> u32 {
    if image.min_side() < 32 {
        return 0;
    }
    let gray = grayscale(image);
    let (Some(&lo), Some(&hi)) = (gray.iter().min(), gray.iter().max()) else {
        return 0;
    };
    if hi.saturating_sub(lo) < 8 {
        return 0;
    }
    let t = (u32::from(lo) + u32::from(hi)) / 2;
    let ink: Vec<bool> = gray.iter().map(|&g| u32::from(g) < t).collect();
    let (w, h) = (image.width as usize, image.height as usize);
    let total: u64 = ink.iter().filter(|i| **i).count() as u64;
    if total == 0 {
        return 0;
    }
    let mut scores = [0.0f64; 4];
    let mut asyms = [0.0f64; 4];
    for k in 0u32..4 {
        let profile = rotated_row_profile(&ink, w, h, k);
        scores[k as usize] = profile
            .windows(2)
            .map(|p| (p[1] as f64 - p[0] as f64).powi(2))
            .sum();
        asyms[k as usize] = band_bottom_heaviness(&profile);
    }
    let row_axis = scores[0].max(scores[2]);
    let column_axis = scores[1].max(scores[3]);
    if row_axis >= column_axis {
        if row_axis < column_axis * 1.3 {
            return 0;
        }
        if asyms[0] > 0.15 * total as f64 {
            0
        } else if asyms[2] > 0.15 * total as f64 {
            2
        } else {
            0
        }
    } else {
        if column_axis < row_axis * 1.3 {
            return 0;
        }
        if asyms[1] > 0.15 * total as f64 {
            1
        } else if asyms[3] > 0.15 * total as f64 {
            3
        } else {
            0
        }
    }
}

fn rotated_row_profile(ink: &[bool], w: usize, h: usize, k: u32) -> Vec<u64> {
    let len = if k % 2 == 0 { h } else { w };
    let mut profile = vec![0u64; len];
    for (y, row) in ink.chunks_exact(w).enumerate() {
        for (x, &on) in row.iter().enumerate() {
            if !on {
                continue;
            }
            let ny = match k {
                1 => x,
                2 => h - 1 - y,
                3 => w - 1 - x,
                _ => y,
            };
            if let Some(p) = profile.get_mut(ny) {
                *p += 1;
            }
        }
    }
    profile
}

fn band_bottom_heaviness(profile: &[u64]) -> f64 {
    let mut asym = 0.0;
    let mut start: Option<usize> = None;
    for (i, &p) in profile.iter().chain(std::iter::once(&0)).enumerate() {
        match (start, p > 0) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                let mid = (s + i) / 2;
                let lower: u64 = profile
                    .get(s..i)
                    .map_or(0, |b| b[mid.saturating_sub(s)..].iter().sum());
                let upper: u64 = profile
                    .get(s..i)
                    .map_or(0, |b| b[..mid.saturating_sub(s)].iter().sum());
                asym += lower as f64 - upper as f64;
                start = None;
            }
            _ => {}
        }
    }
    asym
}

/// Rotate an RGBA raster by `k` quarter turns clockwise.
pub fn rotate_quarter_turns(image: &OwnedRgba, k: u32) -> OwnedRgba {
    let k = k % 4;
    if k == 0 {
        return image.clone();
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let (nw, nh) = if k % 2 == 0 {
        (image.width, image.height)
    } else {
        (image.height, image.width)
    };
    let mut out = vec![255u8; nw as usize * nh as usize * 4];
    for (y, row) in image.rgba.chunks_exact(w * 4).enumerate() {
        for (x, px) in row.chunks_exact(4).enumerate() {
            let (nx, ny) = match k {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                3 => (y, w - 1 - x),
                _ => (x, y),
            };
            let dst_off = (ny * nw as usize + nx) * 4;
            if let Some(dst) = out.get_mut(dst_off..dst_off + 4) {
                dst.copy_from_slice(px);
            }
        }
    }
    OwnedRgba::new(nw, nh, out).unwrap_or_else(|_| image.clone())
}

fn inverse_quarter_turns(k: u32, old_w: u32, old_h: u32) -> InverseTransform {
    let (w, h) = (f64::from(old_w), f64::from(old_h));
    match k % 4 {
        1 => InverseTransform {
            a: 0.0,
            b: -1.0,
            c: 1.0,
            d: 0.0,
            e: 0.0,
            f: h - 1.0,
        },
        2 => InverseTransform {
            a: -1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            e: w - 1.0,
            f: h - 1.0,
        },
        3 => InverseTransform {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            e: w - 1.0,
            f: 0.0,
        },
        _ => InverseTransform::identity(),
    }
}

/// Estimate text-line skew in degrees (`-10°..=+10°`, positive means lines run downhill to the
/// right). Uses coarse `0.5°` search followed by `0.1°` local refinement.
pub fn estimate_skew(image: &OwnedRgba) -> Option<f64> {
    if image.min_side() < 64 {
        return None;
    }
    let gray = grayscale(image);
    let (Some(&lo), Some(&hi)) = (gray.iter().min(), gray.iter().max()) else {
        return None;
    };
    if hi.saturating_sub(lo) < 8 {
        return None;
    }
    let t = (u32::from(lo) + u32::from(hi)) / 2;
    let ink: Vec<bool> = gray.iter().map(|&g| u32::from(g) < t).collect();
    if !ink.iter().any(|&i| i) {
        return None;
    }
    let (w, h) = (image.width, image.height);
    let cx = f64::from(w) / 2.0;
    let max_shift = (f64::from(w) / 2.0 * 11f64.to_radians().tan()).ceil() as i64 + 2;
    let mut profile = vec![0u64; (h as i64 + 2 * max_shift + 1) as usize];
    let mut score = |phi_deg: f64| -> f64 {
        profile.fill(0);
        let slope = phi_deg.to_radians().tan();
        for (y, row) in ink.chunks_exact(w as usize).enumerate() {
            for (x, &on) in row.iter().enumerate() {
                if !on {
                    continue;
                }
                let r = y as f64 - (x as f64 - cx) * slope;
                let idx = r.round() as i64 + max_shift;
                if let Some(p) = profile.get_mut(idx as usize) {
                    *p += 1;
                }
            }
        }
        profile.iter().map(|&p| (p as f64).powi(2)).sum()
    };

    let zero_score = score(0.0);
    let mut best = (0.0f64, zero_score);

    // Coarse sweep: -10.0° ..= +10.0° in 0.5° increments.
    for step in -20i32..=20 {
        let phi = f64::from(step) * 0.5;
        let s = score(phi);
        if s > best.1 {
            best = (phi, s);
        }
    }

    // Fine sweep around coarse winner: ±0.5° in 0.1° increments.
    let center = best.0;
    for step in -5i32..=5 {
        let phi = (center + f64::from(step) * 0.1).clamp(-10.0, 10.0);
        let s = score(phi);
        if s > best.1 {
            best = (phi, s);
        }
    }

    let (angle, best_score) = best;
    if angle.abs() < 0.1 || best_score < 1.02 * zero_score {
        return None;
    }
    Some(angle)
}

/// Rotate an image by `-angle_deg` around its center and return `(rotated, inverse_transform)`.
pub fn deskew_rotate(image: &OwnedRgba, angle_deg: f64) -> (OwnedRgba, InverseTransform) {
    let phi = angle_deg.to_radians();
    let (cos, sin) = (phi.cos(), phi.sin());
    let (w, h) = (image.width, image.height);
    let (cx, cy) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let back = InverseTransform {
        a: cos,
        b: sin,
        c: -sin,
        d: cos,
        e: cx - cos * cx + sin * cy,
        f: cy - sin * cx - cos * cy,
    };
    let mut out = vec![255u8; w as usize * h as usize * 4];
    for (y, row) in out.chunks_exact_mut(w as usize * 4).enumerate() {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let (sx, sy) = back.apply(x as f64, y as f64);
            let (xi, yi) = (sx.round() as i64, sy.round() as i64);
            if xi < 0 || yi < 0 || xi >= w as i64 || yi >= h as i64 {
                continue;
            }
            let src_off = (yi as usize * w as usize + xi as usize) * 4;
            if let Some(src) = image.rgba.get(src_off..src_off + 4) {
                px.copy_from_slice(src);
            }
        }
    }
    (OwnedRgba::new(w, h, out).unwrap_or_else(|_| image.clone()), back)
}

/// 3×3 median filter per RGB channel with edge clamping; preserves dimensions and alpha.
pub fn median3(image: &OwnedRgba) -> OwnedRgba {
    let (w, h) = (image.width as usize, image.height as usize);
    let mut out = image.rgba.clone();
    for (i, dst) in out.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % w, i / w);
        let mut rgb = [255u8; 3];
        for (ch, v) in rgb.iter_mut().enumerate() {
            let mut window = [0u8; 9];
            for (n, (dx, dy)) in [
                (-1i64, -1i64),
                (0, -1),
                (1, -1),
                (-1, 0),
                (0, 0),
                (1, 0),
                (-1, 1),
                (0, 1),
                (1, 1),
            ]
            .iter()
            .enumerate()
            {
                let nx = (x as i64 + dx).clamp(0, w as i64 - 1) as usize;
                let ny = (y as i64 + dy).clamp(0, h as i64 - 1) as usize;
                window[n] = image.byte(nx as f64, ny as f64, ch);
            }
            window.sort_unstable();
            *v = window[4];
        }
        let alpha = dst[3];
        dst.copy_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
    }
    OwnedRgba::new(image.width, image.height, out).unwrap_or_else(|_| image.clone())
}

/// Sauvola adaptive binarization ink mask using an integral image (`window = 8`, `k = 0.34`).
pub fn sauvola_mask(image: &OwnedRgba) -> Vec<bool> {
    let (w, h) = (image.width as usize, image.height as usize);
    let gray = grayscale(image);
    let stride = w + 1;
    let mut sums = vec![0u64; stride * (h + 1)];
    let mut squares = vec![0u64; stride * (h + 1)];
    for (y, row) in gray.chunks_exact(w).enumerate() {
        let (mut row_sum, mut row_sq) = (0u64, 0u64);
        for (x, &g) in row.iter().enumerate() {
            let gv = u64::from(g);
            row_sum += gv;
            row_sq += gv * gv;
            let above = sums[y * stride + x + 1];
            let above_sq = squares[y * stride + x + 1];
            sums[(y + 1) * stride + x + 1] = above + row_sum;
            squares[(y + 1) * stride + x + 1] = above_sq + row_sq;
        }
    }

    let (k, r) = (0.34f64, 128.0f64);
    let half = 4usize;
    let mut ink = vec![false; w * h];
    for (y, row) in ink.chunks_exact_mut(w).enumerate() {
        for (x, dst) in row.iter_mut().enumerate() {
            let (x0, y0) = (x.saturating_sub(half), y.saturating_sub(half));
            let (x1, y1) = ((x + half).min(w), (y + half).min(h));
            let n = ((x1 - x0) * (y1 - y0)) as f64;
            let sum = rect_sum(&sums, stride, x0, y0, x1, y1);
            let sq = rect_sum(&squares, stride, x0, y0, x1, y1);
            let mean = sum / n;
            let var = (sq / n - mean * mean).max(0.0);
            let threshold = mean * (1.0 + k * (var.sqrt() / r - 1.0));
            *dst = f64::from(gray[y * w + x]) <= threshold;
        }
    }
    ink
}

/// Sauvola adaptive binarization followed by a 1-pixel 8-neighbor ink dilation.
pub fn sauvola(image: &OwnedRgba) -> OwnedRgba {
    let (w, h) = (image.width as usize, image.height as usize);
    let ink = dilate1(&sauvola_mask(image), w, h);
    let mut out = image.rgba.clone();
    for (i, px) in out.chunks_exact_mut(4).enumerate() {
        let v = if ink[i] { 0u8 } else { 255u8 };
        px[0] = v;
        px[1] = v;
        px[2] = v;
    }
    OwnedRgba::new(image.width, image.height, out).unwrap_or_else(|_| image.clone())
}

fn dilate1(ink: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut out = ink.to_vec();
    for y in 0..h {
        for x in 0..w {
            if !ink[y * w + x] {
                continue;
            }
            for dy in [-1isize, 0, 1] {
                for dx in [-1isize, 0, 1] {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    if nx >= 0 && ny >= 0 && nx < w as isize && ny < h as isize {
                        out[ny as usize * w + nx as usize] = true;
                    }
                }
            }
        }
    }
    out
}

#[inline]
fn rect_sum(table: &[u64], stride: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
    let a = table[y1 * stride + x1];
    let b = table[y0 * stride + x1];
    let c = table[y1 * stride + x0];
    let d = table[y0 * stride + x0];
    (a + d - b - c) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, v: u8) -> OwnedRgba {
        let mut rgba = vec![v; (w * h * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        OwnedRgba::new(w, h, rgba).unwrap()
    }

    fn fill(img: &mut OwnedRgba, x0: u32, y0: u32, w: u32, h: u32, rgb: [u8; 3]) {
        for y in y0..(y0 + h).min(img.height) {
            for x in x0..(x0 + w).min(img.width) {
                let off = ((y * img.width + x) * 4) as usize;
                img.rgba[off] = rgb[0];
                img.rgba[off + 1] = rgb[1];
                img.rgba[off + 2] = rgb[2];
                img.rgba[off + 3] = 255;
            }
        }
    }

    #[test]
    fn a_skewed_page_is_read_line_by_line() {
        // Two words on each of two lines, on an upright page that maps back to one turned by
        // two degrees: there the end of the first line lies below the start of the second.
        let (sin, cos) = 2.0_f64.to_radians().sin_cos();
        let back = InverseTransform { a: cos, b: sin, c: -sin, d: cos, e: 0.0, f: 0.0 };
        let word = |text: &str, x: f64, y: f64, line| crate::OcrWord {
            text: text.to_owned(),
            pixel_quad: [[x, y], [x + 60.0, y], [x + 60.0, y + 12.0], [x, y + 12.0]],
            norm_rect: [0.0; 4],
            confidence: 1.0,
            line_index: line,
        };
        let mut words = vec![
            word("one", 20.0, 40.0, 0),
            word("two", 920.0, 40.0, 0),
            word("three", 20.0, 58.0, 1),
            word("four", 920.0, 58.0, 1),
        ];
        let text = crate::in_reading_order(&mut words, 0.45, (1000, 200), &back, (1000, 200));
        assert_eq!(text, "one two\nthree four");
        assert!(words[1].pixel_quad[0][1] > words[2].pixel_quad[0][1], "mapped back, skewed");
    }

    fn sheared_lines(degrees: f64) -> OwnedRgba {
        let (w, h) = (320u32, 140u32);
        let mut img = solid(w, h, 255);
        let slope = degrees.to_radians().tan();
        for base in [26u32, 54, 82, 110] {
            for x in 24..296u32 {
                let y = (base as f64 + (x as f64 - 160.0) * slope)
                    .round()
                    .clamp(0.0, f64::from(h - 9)) as u32;
                fill(&mut img, x, y, 1, 7, [0, 0, 0]);
            }
        }
        img
    }

    #[test]
    fn sauvola_binarizes_dark_ink_on_uneven_gray_background() {
        let (w, h) = (128u32, 64u32);
        let mut img = solid(w, h, 255);
        for y in 0..h {
            for x in 0..w {
                // Smooth illumination gradient from dark gray (110) to bright paper (240).
                let bg = (110.0 + 130.0 * (x as f64 / w as f64)).round() as u8;
                fill(&mut img, x, y, 1, 1, [bg, bg, bg]);
            }
        }
        // Dark ink strokes (4px wide, narrower than the 8×8 Sauvola window) on both halves.
        fill(&mut img, 18, 20, 4, 24, [15, 15, 15]);
        fill(&mut img, 98, 20, 4, 24, [35, 35, 35]);

        let bin = sauvola(&img);
        // Ink pixels must become black (0).
        assert_eq!(bin.rgba[((30 * w + 20) * 4) as usize], 0);
        assert_eq!(bin.rgba[((30 * w + 100) * 4) as usize], 0);
        // Background pixels on both sides must become white (255).
        assert_eq!(bin.rgba[((8 * w + 10) * 4) as usize], 255);
        assert_eq!(bin.rgba[((8 * w + 118) * 4) as usize], 255);
    }

    #[test]
    fn deskew_recovers_angle_and_inverse_transform_maps_within_one_pixel() {
        for target_deg in [3.25, -2.75] {
            let src = sheared_lines(target_deg);
            let opts = PreprocessOptions {
                deskew: true,
                ..Default::default()
            };
            let prep = preprocess(src.as_ref(300.0), &opts).unwrap();
            assert!(
                (f64::from(prep.skew_degrees) - target_deg).abs() <= 0.35,
                "expected ~{target_deg}°, got {}°",
                prep.skew_degrees
            );

            // Round-trip forward rotation -> inverse transform for several points.
            let phi = f64::from(prep.skew_degrees).to_radians();
            let (cos, sin) = (phi.cos(), phi.sin());
            let (cx, cy) = (f64::from(src.width) / 2.0, f64::from(src.height) / 2.0);
            for (sx, sy) in [(40.0, 30.0), (160.0, 70.0), (275.0, 108.0)] {
                let dx = cx + cos * (sx - cx) + sin * (sy - cy);
                let dy = cy - sin * (sx - cx) + cos * (sy - cy);
                let (rx, ry) = prep.inverse_transform.apply(dx, dy);
                assert!(
                    (rx - sx).abs() < 1.0 && (ry - sy).abs() < 1.0,
                    "inverse drifted: ({sx}, {sy}) -> ({rx}, {ry})"
                );
            }
        }
    }

    #[test]
    fn median3_removes_isolated_speck_and_keeps_solid_block() {
        let mut src = solid(32, 32, 255);
        fill(&mut src, 15, 15, 1, 1, [0, 0, 0]);
        fill(&mut src, 4, 4, 6, 6, [0, 0, 0]);
        let out = median3(&src);
        assert_eq!(out.rgba[((15 * 32 + 15) * 4) as usize], 255);
        assert_eq!(out.rgba[((6 * 32 + 6) * 4) as usize], 0);
    }

    #[test]
    fn auto_rotate_corrects_quarter_turns_and_inverts_quad() {
        let mut base = solid(240, 64, 255);
        for gx in [20u32, 100, 180] {
            fill(&mut base, gx, 12, 12, 40, [0, 0, 0]);
            fill(&mut base, gx, 40, 36, 12, [0, 0, 0]);
        }
        for k in 1..=3u32 {
            let scanned = rotate_quarter_turns(&base, 4 - k);
            let opts = PreprocessOptions {
                auto_rotate: true,
                ..Default::default()
            };
            let prep = preprocess(scanned.as_ref(300.0), &opts).unwrap();
            assert!(prep.image.width > prep.image.height, "k={k}: expected horizontal output");
            let mapped = prep.inverse_transform.map_rect([0.0, 0.0, 239.0, 63.0]);
            assert!(mapped[2] > mapped[0] && mapped[3] > mapped[1]);
        }
    }
}
