//! Fast native BGRA8 region cropping and white-margin trimming.
//!
//! Mirrors the exact pixel semantics of `gpui-ui/src/reader/structure/regions.ts`
//! (`trimWhite`) in pure Rust with single-pass scanline copies and SIMD row
//! scanners (runtime-dispatched AVX2 on `x86_64`, NEON on `aarch64`, and a
//! portable scalar fallback for `wasm32` and other targets).

use zn_base::error::{CoreError, CoreResult};

/// Default white-margin padding (in pixels) preserved around detected ink.
pub const DEFAULT_TRIM_MARGIN: u32 = 6;

/// Pixel luminance channel threshold below which a BGRA pixel counts as ink.
const INK_THRESHOLD: u8 = 245;

#[inline]
fn is_ink(px: &[u8]) -> bool {
    px[0] < INK_THRESHOLD || px[1] < INK_THRESHOLD || px[2] < INK_THRESHOLD
}

#[inline]
fn row_has_ink_scalar(row: &[u8]) -> bool {
    row.chunks_exact(4).any(is_ink)
}

#[inline]
fn row_first_ink_scalar(row: &[u8]) -> Option<usize> {
    row.chunks_exact(4).position(is_ink)
}

#[inline]
fn row_last_ink_scalar(row: &[u8]) -> Option<usize> {
    row.chunks_exact(4).rposition(is_ink)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn row_has_ink_avx2(row: &[u8]) -> bool {
    use std::arch::x86_64::{
        __m256i, _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_set1_epi32, _mm256_setzero_si256,
        _mm256_subs_epu8,
    };

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    // SAFETY: Caller verified AVX2 support; every `chunks_exact(32)` slice
    // has 32 readable bytes valid for unaligned `_mm256_loadu_si256`.
    unsafe {
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000_u32 as i32);
        let v_thresh = _mm256_set1_epi8(INK_THRESHOLD as i8);
        let v_zero = _mm256_setzero_si256();
        for chunk in chunks {
            let px = _mm256_loadu_si256(chunk.as_ptr().cast::<__m256i>());
            let masked = _mm256_or_si256(px, alpha_ff);
            let diff = _mm256_subs_epu8(v_thresh, masked);
            let eq_zero = _mm256_cmpeq_epi32(diff, v_zero);
            let blank_mask = _mm256_movemask_ps(_mm256_castsi256_ps(eq_zero)) as u32;
            if ((!blank_mask) & 0xFF) != 0 {
                return true;
            }
        }
    }
    row_has_ink_scalar(rem)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn row_first_ink_avx2(row: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{
        __m256i, _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_set1_epi32, _mm256_setzero_si256,
        _mm256_subs_epu8,
    };

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    let full_pixels = chunks.len() * 8;
    // SAFETY: Caller verified AVX2 support; every `chunks_exact(32)` slice
    // has 32 readable bytes valid for unaligned `_mm256_loadu_si256`.
    unsafe {
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000_u32 as i32);
        let v_thresh = _mm256_set1_epi8(INK_THRESHOLD as i8);
        let v_zero = _mm256_setzero_si256();
        for (chunk_idx, chunk) in chunks.enumerate() {
            let px = _mm256_loadu_si256(chunk.as_ptr().cast::<__m256i>());
            let masked = _mm256_or_si256(px, alpha_ff);
            let diff = _mm256_subs_epu8(v_thresh, masked);
            let eq_zero = _mm256_cmpeq_epi32(diff, v_zero);
            let blank_mask = _mm256_movemask_ps(_mm256_castsi256_ps(eq_zero)) as u32;
            let ink_mask = (!blank_mask) & 0xFF;
            if ink_mask != 0 {
                return Some(chunk_idx * 8 + ink_mask.trailing_zeros() as usize);
            }
        }
    }
    row_first_ink_scalar(rem).map(|off| full_pixels + off)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn row_last_ink_avx2(row: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{
        __m256i, _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_set1_epi32, _mm256_setzero_si256,
        _mm256_subs_epu8,
    };

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    let full_pixels = chunks.len() * 8;
    if let Some(off) = row_last_ink_scalar(rem) {
        return Some(full_pixels + off);
    }
    // SAFETY: Caller verified AVX2 support; every `chunks_exact(32)` slice
    // has 32 readable bytes valid for unaligned `_mm256_loadu_si256`.
    unsafe {
        let alpha_ff = _mm256_set1_epi32(0xFF00_0000_u32 as i32);
        let v_thresh = _mm256_set1_epi8(INK_THRESHOLD as i8);
        let v_zero = _mm256_setzero_si256();
        for (chunk_idx, chunk) in chunks.enumerate().rev() {
            let px = _mm256_loadu_si256(chunk.as_ptr().cast::<__m256i>());
            let masked = _mm256_or_si256(px, alpha_ff);
            let diff = _mm256_subs_epu8(v_thresh, masked);
            let eq_zero = _mm256_cmpeq_epi32(diff, v_zero);
            let blank_mask = _mm256_movemask_ps(_mm256_castsi256_ps(eq_zero)) as u32;
            let ink_mask = (!blank_mask) & 0xFF;
            if ink_mask != 0 {
                return Some(chunk_idx * 8 + (7 - (ink_mask as u8).leading_zeros() as usize));
            }
        }
    }
    None
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn row_has_ink_neon(row: &[u8]) -> bool {
    use std::arch::aarch64::{vclt_u8, vdup_n_u8, vld4_u8, vmaxv_u8, vmin_u8};

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    // SAFETY: Caller verified NEON support; every `chunks_exact(32)` slice
    // has 32 readable bytes valid for `vld4_u8`.
    unsafe {
        let v_thresh = vdup_n_u8(INK_THRESHOLD);
        for chunk in chunks {
            let px = vld4_u8(chunk.as_ptr());
            let min_bgr = vmin_u8(vmin_u8(px.0, px.1), px.2);
            let is_ink_vec = vclt_u8(min_bgr, v_thresh);
            if vmaxv_u8(is_ink_vec) != 0 {
                return true;
            }
        }
    }
    row_has_ink_scalar(rem)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn row_first_ink_neon(row: &[u8]) -> Option<usize> {
    use std::arch::aarch64::{vclt_u8, vdup_n_u8, vld4_u8, vmaxv_u8, vmin_u8, vst1_u8};

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    let full_pixels = chunks.len() * 8;
    // SAFETY: Caller verified NEON support; `chunk` has 32 readable bytes for `vld4_u8`
    // and `lanes` has 8 writable bytes for `vst1_u8`.
    unsafe {
        let v_thresh = vdup_n_u8(INK_THRESHOLD);
        for (chunk_idx, chunk) in chunks.enumerate() {
            let px = vld4_u8(chunk.as_ptr());
            let min_bgr = vmin_u8(vmin_u8(px.0, px.1), px.2);
            let is_ink_vec = vclt_u8(min_bgr, v_thresh);
            if vmaxv_u8(is_ink_vec) != 0 {
                let mut lanes = [0u8; 8];
                vst1_u8(lanes.as_mut_ptr(), is_ink_vec);
                if let Some(lane) = lanes.iter().position(|&b| b != 0) {
                    return Some(chunk_idx * 8 + lane);
                }
            }
        }
    }
    row_first_ink_scalar(rem).map(|off| full_pixels + off)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn row_last_ink_neon(row: &[u8]) -> Option<usize> {
    use std::arch::aarch64::{vclt_u8, vdup_n_u8, vld4_u8, vmaxv_u8, vmin_u8, vst1_u8};

    let chunks = row.chunks_exact(32);
    let rem = chunks.remainder();
    let full_pixels = chunks.len() * 8;
    if let Some(off) = row_last_ink_scalar(rem) {
        return Some(full_pixels + off);
    }
    // SAFETY: Caller verified NEON support; `chunk` has 32 readable bytes for `vld4_u8`
    // and `lanes` has 8 writable bytes for `vst1_u8`.
    unsafe {
        let v_thresh = vdup_n_u8(INK_THRESHOLD);
        for (chunk_idx, chunk) in chunks.enumerate().rev() {
            let px = vld4_u8(chunk.as_ptr());
            let min_bgr = vmin_u8(vmin_u8(px.0, px.1), px.2);
            let is_ink_vec = vclt_u8(min_bgr, v_thresh);
            if vmaxv_u8(is_ink_vec) != 0 {
                let mut lanes = [0u8; 8];
                vst1_u8(lanes.as_mut_ptr(), is_ink_vec);
                if let Some(lane) = lanes.iter().rposition(|&b| b != 0) {
                    return Some(chunk_idx * 8 + lane);
                }
            }
        }
    }
    None
}

/// Returns `true` iff any BGRA8 pixel in `row` has ink (`B < 245 || G < 245 || R < 245`).
#[inline]
fn row_has_ink(row: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was verified by runtime CPU feature detection.
            return unsafe { row_has_ink_avx2(row) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: NEON availability was verified by runtime CPU feature detection.
            return unsafe { row_has_ink_neon(row) };
        }
    }
    row_has_ink_scalar(row)
}

/// Returns the pixel index (`0..row.len() / 4`) of the leftmost ink pixel in `row`.
#[inline]
fn row_first_ink(row: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was verified by runtime CPU feature detection.
            return unsafe { row_first_ink_avx2(row) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: NEON availability was verified by runtime CPU feature detection.
            return unsafe { row_first_ink_neon(row) };
        }
    }
    row_first_ink_scalar(row)
}

/// Returns the pixel index (`0..row.len() / 4`) of the rightmost ink pixel in `row`.
#[inline]
fn row_last_ink(row: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was verified by runtime CPU feature detection.
            return unsafe { row_last_ink_avx2(row) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: NEON availability was verified by runtime CPU feature detection.
            return unsafe { row_last_ink_neon(row) };
        }
    }
    row_last_ink_scalar(row)
}

/// Cropped BGRA8 pixel buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CroppedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Crop a BGRA8 image to `(crop_x, crop_y, crop_w, crop_h)` (or the full image when
/// `crop_w == 0 || crop_h == 0`) and optionally trim surrounding white margins.
///
/// When `trim_white` is `true`, scans BGRA pixels for ink (`b < 245 || g < 245 || r < 245`),
/// finds the tight `[x1..=x2, y1..=y2]` bounding box, expands it by `margin` clamped to the
/// cropped bounds, leaves the region unchanged if it is completely blank or if the trimmed
/// box already covers at least `(w - 2) x (h - 2)`, and copies scanlines tightly in one pass.
#[allow(clippy::too_many_arguments, reason = "flat BGRA crop-and-trim API")]
pub fn crop_and_trim_bgra(
    bgra: &[u8],
    img_w: u32,
    img_h: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    trim_white: bool,
    margin: u32,
) -> CoreResult<CroppedImage> {
    if img_w == 0 || img_h == 0 {
        return Err(CoreError::InvalidInput(format!(
            "invalid source image dimensions: {img_w}x{img_h}"
        )));
    }
    let src_w = img_w as usize;
    let src_h = img_h as usize;
    let expected_bytes = src_w
        .checked_mul(src_h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| CoreError::InvalidInput("image dimensions overflow".into()))?;
    if bgra.len() < expected_bytes {
        return Err(CoreError::InvalidInput(format!(
            "invalid BGRA pixel buffer: got {} bytes, expected at least {} for {}x{}",
            bgra.len(),
            expected_bytes,
            img_w,
            img_h
        )));
    }

    let (rx, ry, rw, rh) = if crop_w == 0 || crop_h == 0 {
        (0usize, 0usize, src_w, src_h)
    } else {
        let end_x = crop_x
            .checked_add(crop_w)
            .ok_or_else(|| CoreError::InvalidInput("crop_x + crop_w overflow".into()))?;
        let end_y = crop_y
            .checked_add(crop_h)
            .ok_or_else(|| CoreError::InvalidInput("crop_y + crop_h overflow".into()))?;
        if end_x > img_w || end_y > img_h {
            return Err(CoreError::InvalidInput(format!(
                "crop rect ({crop_x}, {crop_y}, {crop_w}, {crop_h}) exceeds image bounds {img_w}x{img_h}"
            )));
        }
        (
            crop_x as usize,
            crop_y as usize,
            crop_w as usize,
            crop_h as usize,
        )
    };

    let (final_x, final_y, final_w, final_h) = if trim_white {
        let row_slice = |ly: usize| -> &[u8] {
            let start = ((ry + ly) * src_w + rx) * 4;
            &bgra[start..start + rw * 4]
        };

        // 1. Scan inward from top and bottom edges to skip blank margins without visiting interior pixels.
        let min_y = (0..rh).find(|&ly| row_has_ink(row_slice(ly)));

        if let Some(min_y) = min_y {
            let max_y = (min_y..rh)
                .rev()
                .find(|&ly| row_has_ink(row_slice(ly)))
                .unwrap_or(min_y);

            // Seed left/right bounds from the first ink row (guaranteed to contain ink),
            // then only inspect pixels outside [min_x..=max_x] on subsequent rows.
            let first_row = row_slice(min_y);
            let mut min_x = row_first_ink(first_row).unwrap_or(0);
            let mut max_x =
                row_last_ink(&first_row[min_x * 4..]).map_or(min_x, |off| min_x + off);

            for ly in (min_y + 1)..=max_y {
                if min_x == 0 && max_x + 1 == rw {
                    break;
                }
                let row = row_slice(ly);
                if min_x > 0
                    && let Some(lx) = row_first_ink(&row[..min_x * 4])
                {
                    min_x = lx;
                }
                if max_x + 1 < rw
                    && let Some(off) = row_last_ink(&row[(max_x + 1) * 4..])
                {
                    max_x = max_x + 1 + off;
                }
            }

            let m = margin as usize;
            let tx1 = min_x.saturating_sub(m);
            let ty1 = min_y.saturating_sub(m);
            let tx2 = max_x.saturating_add(m).min(rw - 1);
            let ty2 = max_y.saturating_add(m).min(rh - 1);
            let tw = tx2 - tx1 + 1;
            let th = ty2 - ty1 + 1;

            if tw >= rw.saturating_sub(2) && th >= rh.saturating_sub(2) {
                (rx, ry, rw, rh)
            } else {
                (rx + tx1, ry + ty1, tw, th)
            }
        } else {
            (rx, ry, rw, rh)
        }
    } else {
        (rx, ry, rw, rh)
    };

    let row_bytes = final_w * 4;
    let pixels = if final_x == 0 && final_w == src_w {
        let start = final_y * row_bytes;
        let end = start + final_h * row_bytes;
        bgra[start..end].to_vec()
    } else {
        let mut out = Vec::with_capacity(final_h * row_bytes);
        for row in 0..final_h {
            let src_off = ((final_y + row) * src_w + final_x) * 4;
            out.extend_from_slice(&bgra[src_off..src_off + row_bytes]);
        }
        out
    };

    Ok(CroppedImage {
        width: final_w as u32,
        height: final_h as u32,
        pixels,
    })
}

/// Convenience wrapper that trims white margins from a full BGRA8 image.
pub fn trim_white_bgra(bgra: &[u8], w: u32, h: u32, margin: u32) -> CoreResult<CroppedImage> {
    crop_and_trim_bgra(bgra, w, h, 0, 0, w, h, true, margin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_bgra(w: u32, h: u32) -> Vec<u8> {
        vec![255u8; (w as usize) * (h as usize) * 4]
    }

    fn set_px(buf: &mut [u8], w: u32, x: u32, y: u32, bgra: [u8; 4]) {
        let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
        buf[off..off + 4].copy_from_slice(&bgra);
    }

    /// Reference port of `regions.ts`'s `trimWhite` to assert exact pixel identity.
    fn reference_trim_white(bgra: &[u8], w: usize, h: usize, margin: usize) -> (usize, usize, Vec<u8>) {
        let mut x1 = w;
        let mut x2: isize = -1;
        let mut y1 = h;
        let mut y2: isize = -1;
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                if bgra[i] < 245 || bgra[i + 1] < 245 || bgra[i + 2] < 245 {
                    if x < x1 {
                        x1 = x;
                    }
                    if (x as isize) > x2 {
                        x2 = x as isize;
                    }
                    if y < y1 {
                        y1 = y;
                    }
                    if (y as isize) > y2 {
                        y2 = y as isize;
                    }
                }
            }
        }
        if x2 < 0 {
            return (w, h, bgra.to_vec());
        }
        let x1 = x1.saturating_sub(margin);
        let y1 = y1.saturating_sub(margin);
        let x2 = ((x2 as usize) + margin).min(w - 1);
        let y2 = ((y2 as usize) + margin).min(h - 1);
        let tw = x2 - x1 + 1;
        let th = y2 - y1 + 1;
        if (tw as isize) >= (w as isize) - 2 && (th as isize) >= (h as isize) - 2 {
            return (w, h, bgra.to_vec());
        }
        let mut out = vec![0u8; tw * th * 4];
        for y in 0..th {
            let src = ((y1 + y) * w + x1) * 4;
            out[y * tw * 4..(y + 1) * tw * 4].copy_from_slice(&bgra[src..src + tw * 4]);
        }
        (tw, th, out)
    }

    #[test]
    fn trim_white_matches_regions_ts_pixel_for_pixel() {
        let (w, h) = (40u32, 30u32);
        let mut img = white_bgra(w, h);
        // Near-white pixel (245, 245, 245) must NOT count as ink.
        set_px(&mut img, w, 1, 1, [245, 245, 245, 255]);
        // Distinct ink block at x in [12..=20], y in [10..=15].
        for y in 10..=15 {
            for x in 12..=20 {
                set_px(&mut img, w, x, y, [10 + x as u8, 20 + y as u8, 30, 255]);
            }
        }

        let got = trim_white_bgra(&img, w, h, DEFAULT_TRIM_MARGIN).expect("trim");
        let (rw, rh, rpx) = reference_trim_white(&img, w as usize, h as usize, DEFAULT_TRIM_MARGIN as usize);

        assert_eq!(got.width as usize, rw);
        assert_eq!(got.height as usize, rh);
        // x: 12-6=6 ..= 20+6=26 => width 21; y: 10-6=4 ..= 15+6=21 => height 18
        assert_eq!(got.width, 21);
        assert_eq!(got.height, 18);
        assert_eq!(got.pixels, rpx);
    }

    #[test]
    fn blank_white_image_is_preserved_unchanged() {
        let (w, h) = (16u32, 12u32);
        let mut img = white_bgra(w, h);
        // Pixels at 245..=255 and alpha=0 are still treated as non-ink.
        set_px(&mut img, w, 5, 5, [245, 246, 250, 0]);

        let got = trim_white_bgra(&img, w, h, 6).expect("trim blank");
        assert_eq!(got.width, w);
        assert_eq!(got.height, h);
        assert_eq!(got.pixels, img);
    }

    #[test]
    fn near_full_ink_image_is_preserved_unchanged() {
        let (w, h) = (20u32, 20u32);
        let mut img = white_bgra(w, h);
        // Ink spans [1..=18] -> with margin 0, tw = 18 >= w - 2 (18) and th = 18 >= h - 2 (18)
        set_px(&mut img, w, 1, 1, [0, 0, 0, 255]);
        set_px(&mut img, w, 18, 18, [0, 0, 0, 255]);

        let got = trim_white_bgra(&img, w, h, 0).expect("trim near full");
        assert_eq!(got.width, w);
        assert_eq!(got.height, h);
        assert_eq!(got.pixels, img);
    }

    #[test]
    fn subrect_crop_and_trim_works_accurately() {
        let (w, h) = (50u32, 40u32);
        let mut img = white_bgra(w, h);
        // Distractor ink outside sub-rect
        set_px(&mut img, w, 2, 2, [0, 0, 0, 255]);
        // Target ink inside sub-rect (10, 10, 30, 20) at global (22, 18) -> local (12, 8)
        set_px(&mut img, w, 22, 18, [42, 84, 126, 255]);

        let cropped_only =
            crop_and_trim_bgra(&img, w, h, 10, 10, 30, 20, false, 6).expect("crop only");
        assert_eq!(cropped_only.width, 30);
        assert_eq!(cropped_only.height, 20);
        let off = (8 * 30 + 12) * 4;
        assert_eq!(&cropped_only.pixels[off..off + 4], &[42, 84, 126, 255]);

        let trimmed = crop_and_trim_bgra(&img, w, h, 10, 10, 30, 20, true, 3).expect("crop+trim");
        // Local (12, 8) +/- 3 => x in [9..=15] (w=7), y in [5..=11] (h=7)
        assert_eq!(trimmed.width, 7);
        assert_eq!(trimmed.height, 7);
        let center_off = (3 * 7 + 3) * 4;
        assert_eq!(&trimmed.pixels[center_off..center_off + 4], &[42, 84, 126, 255]);

        // Zero crop_w/crop_h means full image
        let full = crop_and_trim_bgra(&img, w, h, 0, 0, 0, 0, false, 6).expect("full");
        assert_eq!(full.width, w);
        assert_eq!(full.height, h);
        assert_eq!(full.pixels, img);
    }

    #[test]
    fn validates_bounds_and_buffer_length() {
        let img = white_bgra(10, 10);
        // Out of bounds X
        assert!(crop_and_trim_bgra(&img, 10, 10, 6, 0, 5, 5, false, 0).is_err());
        // Out of bounds Y
        assert!(crop_and_trim_bgra(&img, 10, 10, 0, 8, 5, 3, false, 0).is_err());
        // Overflow
        assert!(crop_and_trim_bgra(&img, 10, 10, u32::MAX, 0, 1, 1, false, 0).is_err());
        // Zero source dimensions
        assert!(crop_and_trim_bgra(&img, 0, 10, 0, 0, 0, 0, false, 0).is_err());
        // Short buffer
        assert!(crop_and_trim_bgra(&img[..100], 10, 10, 0, 0, 5, 5, false, 0).is_err());
    }

    fn assert_row_scan_eq(
        row: &[u8],
        expected_first: Option<usize>,
        expected_last: Option<usize>,
    ) {
        let expected_has = expected_first.is_some();
        assert_eq!(row_has_ink_scalar(row), expected_has);
        assert_eq!(row_first_ink_scalar(row), expected_first);
        assert_eq!(row_last_ink_scalar(row), expected_last);
        assert_eq!(row_has_ink(row), expected_has);
        assert_eq!(row_first_ink(row), expected_first);
        assert_eq!(row_last_ink(row), expected_last);
    }

    fn fill_white_zero_alpha(row: &mut [u8]) {
        for px in row.chunks_exact_mut(4) {
            px.copy_from_slice(&[255, 255, 255, 0]);
        }
    }

    fn extract_subrect(
        bgra: &[u8],
        img_w: u32,
        crop_x: u32,
        crop_y: u32,
        crop_w: u32,
        crop_h: u32,
    ) -> Vec<u8> {
        let rw = crop_w as usize;
        let rh = crop_h as usize;
        let sw = img_w as usize;
        let mut out = Vec::with_capacity(rw * rh * 4);
        for ly in 0..rh {
            let start = (((crop_y as usize) + ly) * sw + (crop_x as usize)) * 4;
            out.extend_from_slice(&bgra[start..start + rw * 4]);
        }
        out
    }

    #[test]
    fn proof_simd_ink_scan_exhaustive_widths_alignments_alpha_and_threshold() {
        // 0. Empty row
        assert_row_scan_eq(&[], None, None);

        // 1. Every byte alignment offset 0..32 with 0x00 (ink) canary bytes before and after
        //    proves unaligned loads stay strictly within slice bounds (Miri Tree Borrows).
        let canary_pad = 32usize;
        let align_widths: &[usize] = if cfg!(miri) {
            &[1, 7, 8, 9, 16, 17, 33]
        } else {
            &[1, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 64, 73]
        };
        let align_offsets: &[usize] = if cfg!(miri) {
            &[0, 1, 3, 4, 7, 15, 16, 31]
        } else {
            &[
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
                23, 24, 25, 26, 27, 28, 29, 30, 31,
            ]
        };
        for &w in align_widths {
            let row_bytes = w * 4;
            let mut backing = vec![0u8; canary_pad + row_bytes + canary_pad];
            for &align_off in align_offsets {
                backing.fill(0u8);
                let end = align_off + row_bytes;
                fill_white_zero_alpha(&mut backing[align_off..end]);
                assert_row_scan_eq(&backing[align_off..end], None, None);

                // First pixel ink
                backing[align_off..align_off + 4].copy_from_slice(&[244, 255, 255, 255]);
                assert_row_scan_eq(&backing[align_off..end], Some(0), Some(0));

                // First and last pixel ink
                backing[end - 4..end].copy_from_slice(&[255, 244, 255, 0]);
                assert_row_scan_eq(&backing[align_off..end], Some(0), Some(w - 1));

                // Only last pixel ink (first pixel set to threshold boundary 245, alpha 0)
                if w > 1 {
                    backing[align_off..align_off + 4].copy_from_slice(&[245, 245, 245, 0]);
                    assert_row_scan_eq(&backing[align_off..end], Some(w - 1), Some(w - 1));
                }

                // Only middle pixel ink
                backing[end - 4..end].copy_from_slice(&[255, 255, 255, 0]);
                let mid = w / 2;
                let mid_off = align_off + mid * 4;
                backing[mid_off..mid_off + 4].copy_from_slice(&[255, 255, 244, 127]);
                assert_row_scan_eq(&backing[align_off..end], Some(mid), Some(mid));

                // Canary bytes outside the slice must remain untouched
                assert!(backing[..align_off].iter().all(|&b| b == 0));
                assert!(backing[end..].iter().all(|&b| b == 0));
            }
        }

        // 2. Exhaustive widths 1..=73 on native (representative SIMD boundary widths under Miri):
        //    blank, single-ink columns, and multi-ink pairs.
        let sweep_widths: Vec<usize> = if cfg!(miri) {
            vec![1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33]
        } else {
            (1..=73).collect()
        };
        for w in sweep_widths {
            let align_off = w % 32;
            let row_bytes = w * 4;
            let mut backing = vec![0u8; align_off + row_bytes + 32];
            let end = align_off + row_bytes;
            fill_white_zero_alpha(&mut backing[align_off..end]);

            assert_row_scan_eq(&backing[align_off..end], None, None);

            for x in 0..w {
                let off = align_off + x * 4;
                backing[off..off + 4].copy_from_slice(&[244, 255, 255, 0]);
                assert_row_scan_eq(&backing[align_off..end], Some(x), Some(x));
                backing[off..off + 4].copy_from_slice(&[245, 245, 245, 0]);
            }

            if w >= 2 {
                let pairs = [
                    (0usize, w - 1),
                    (0, 1),
                    (w - 2, w - 1),
                    (w / 3, (2 * w) / 3),
                ];
                for (a, b) in pairs {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    let lo_off = align_off + lo * 4;
                    let hi_off = align_off + hi * 4;
                    backing[lo_off..lo_off + 4].copy_from_slice(&[255, 244, 255, 0]);
                    backing[hi_off..hi_off + 4].copy_from_slice(&[255, 255, 244, 1]);
                    assert_row_scan_eq(&backing[align_off..end], Some(lo), Some(hi));
                    backing[lo_off..lo_off + 4].copy_from_slice(&[255, 255, 255, 0]);
                    backing[hi_off..hi_off + 4].copy_from_slice(&[255, 255, 255, 0]);
                }
            }
        }

        // 3. Exhaustive threshold boundary values in each BGR channel x adversarial alpha
        //    across all 8 SIMD lanes and 3 scalar tail lanes (width = 11, unaligned offset = 3).
        let boundary_vals = [0u8, 1, 243, 244, 245, 246, 254, 255];
        let alpha_vals: &[u8] = if cfg!(miri) {
            &[0, 244, 255]
        } else {
            &[0, 1, 127, 244, 245, 255]
        };
        let lane_count = 11usize;
        let align_off = 3usize;
        let mut backing = vec![0u8; align_off + lane_count * 4 + 32];
        let end = align_off + lane_count * 4;
        fill_white_zero_alpha(&mut backing[align_off..end]);

        for &val in &boundary_vals {
            let expected_ink = val < INK_THRESHOLD;
            assert_eq!(expected_ink, val <= 244);
            for channel in 0..3usize {
                for &alpha in &alpha_vals {
                    let mut px = [255u8, 255, 255, alpha];
                    px[channel] = val;
                    for lane in 0..lane_count {
                        let off = align_off + lane * 4;
                        backing[off..off + 4].copy_from_slice(&px);
                        let exp = expected_ink.then_some(lane);
                        assert_row_scan_eq(&backing[align_off..end], exp, exp);
                        backing[off..off + 4].copy_from_slice(&[255, 255, 255, 0]);
                    }
                }
            }
        }

        // Explicitly confirm white & threshold-245 pixels with alpha=0 never register as ink.
        for &alpha in &alpha_vals {
            for px in backing[align_off..end].chunks_exact_mut(4) {
                px.copy_from_slice(&[245, 245, 245, alpha]);
            }
            assert_row_scan_eq(&backing[align_off..end], None, None);
        }

        // 4. Multi-row full-image crop_and_trim_bgra equivalence at every column x in 0..w.
        let multi_widths: &[u32] = if cfg!(miri) { &[9, 17] } else { &[9, 16, 25, 33] };
        for &w in multi_widths {
            let h = 5u32;
            let mut img = vec![0u8; (w as usize) * (h as usize) * 4];
            fill_white_zero_alpha(&mut img);
            set_px(&mut img, w, 0, 0, [245, 245, 245, 0]);

            for x in 0..w {
                // Single ink pixel at (x, 2)
                set_px(&mut img, w, x, 2, [244, 255, 255, 0]);
                for margin in [0u32, 1, 6] {
                    let got = crop_and_trim_bgra(&img, w, h, 0, 0, w, h, true, margin)
                        .expect("full trim single px");
                    let (rw, rh, rpx) =
                        reference_trim_white(&img, w as usize, h as usize, margin as usize);
                    assert_eq!(got.width as usize, rw);
                    assert_eq!(got.height as usize, rh);
                    assert_eq!(got.pixels, rpx);
                }
                set_px(&mut img, w, x, 2, [255, 255, 255, 0]);

                // Two-row diagonal ink at (x, 1) and (w - 1 - x, 3) to exercise min_x/max_x refinement
                let opp_x = w - 1 - x;
                set_px(&mut img, w, x, 1, [255, 244, 255, 0]);
                set_px(&mut img, w, opp_x, 3, [255, 255, 244, 127]);
                for margin in [0u32, 1, 6] {
                    let got = crop_and_trim_bgra(&img, w, h, 0, 0, w, h, true, margin)
                        .expect("full trim diag px");
                    let (rw, rh, rpx) =
                        reference_trim_white(&img, w as usize, h as usize, margin as usize);
                    assert_eq!(got.width as usize, rw);
                    assert_eq!(got.height as usize, rh);
                    assert_eq!(got.pixels, rpx);
                }
                set_px(&mut img, w, x, 1, [255, 255, 255, 0]);
                set_px(&mut img, w, opp_x, 3, [255, 255, 255, 0]);
            }
        }

        // 5. Multi-row sub-rect crop_and_trim_bgra equivalence at every column lx in 0..crop_w
        //    with distractor ink outside the sub-rect and unaligned row starts.
        let (img_w, img_h) = (45u32, 11u32);
        let (crop_x, crop_y, crop_w, crop_h) = (5u32, 2u32, 33u32, 7u32);
        let mut img = vec![0u8; (img_w as usize) * (img_h as usize) * 4];
        for px in img.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        for ly in 0..crop_h {
            let subrect_cols: Vec<u32> = if cfg!(miri) {
            vec![0, 1, 7, 8, 15, 16, 31, 32]
        } else {
            (0..crop_w).collect()
        };
        for lx in subrect_cols {
                set_px(&mut img, img_w, crop_x + lx, crop_y + ly, [255, 255, 255, 0]);
            }
        }
        set_px(&mut img, img_w, crop_x, crop_y, [245, 245, 245, 1]);
        set_px(
            &mut img,
            img_w,
            crop_x + crop_w - 1,
            crop_y + crop_h - 1,
            [245, 245, 245, 0],
        );

        let subrect_cols: Vec<u32> = if cfg!(miri) {
            vec![0, 1, 7, 8, 15, 16, 31, 32]
        } else {
            (0..crop_w).collect()
        };
        for lx in subrect_cols {
            // Single ink pixel inside sub-rect at local (lx, 3)
            set_px(&mut img, img_w, crop_x + lx, crop_y + 3, [255, 244, 255, 0]);
            let sub = extract_subrect(&img, img_w, crop_x, crop_y, crop_w, crop_h);
            for margin in [0u32, 1, 6] {
                let got = crop_and_trim_bgra(
                    &img, img_w, img_h, crop_x, crop_y, crop_w, crop_h, true, margin,
                )
                .expect("subrect trim single px");
                let (rw, rh, rpx) =
                    reference_trim_white(&sub, crop_w as usize, crop_h as usize, margin as usize);
                assert_eq!(got.width as usize, rw);
                assert_eq!(got.height as usize, rh);
                assert_eq!(got.pixels, rpx);
            }
            set_px(&mut img, img_w, crop_x + lx, crop_y + 3, [255, 255, 255, 0]);

            // Two-row ink inside sub-rect at local (lx, 1) and (crop_w - 1 - lx, 5)
            let opp_lx = crop_w - 1 - lx;
            set_px(&mut img, img_w, crop_x + lx, crop_y + 1, [255, 255, 244, 0]);
            set_px(
                &mut img,
                img_w,
                crop_x + opp_lx,
                crop_y + 5,
                [244, 255, 255, 127],
            );
            let sub = extract_subrect(&img, img_w, crop_x, crop_y, crop_w, crop_h);
            for margin in [0u32, 1, 6] {
                let got = crop_and_trim_bgra(
                    &img, img_w, img_h, crop_x, crop_y, crop_w, crop_h, true, margin,
                )
                .expect("subrect trim diag px");
                let (rw, rh, rpx) =
                    reference_trim_white(&sub, crop_w as usize, crop_h as usize, margin as usize);
                assert_eq!(got.width as usize, rw);
                assert_eq!(got.height as usize, rh);
                assert_eq!(got.pixels, rpx);
            }
            set_px(&mut img, img_w, crop_x + lx, crop_y + 1, [255, 255, 255, 0]);
            set_px(
                &mut img,
                img_w,
                crop_x + opp_lx,
                crop_y + 5,
                [255, 255, 255, 0],
            );
        }
    }
}
