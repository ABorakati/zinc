//! Fast native BGRA8 region cropping and white-margin trimming.
//!
//! Mirrors the exact pixel semantics of `gpui-ui/src/reader/structure/regions.ts`
//! (`trimWhite`) in pure Rust with single-pass scanline copies and zero `unsafe`.

use zn_base::error::{CoreError, CoreResult};

/// Default white-margin padding (in pixels) preserved around detected ink.
pub const DEFAULT_TRIM_MARGIN: u32 = 6;

/// Pixel luminance channel threshold below which a BGRA pixel counts as ink.
const INK_THRESHOLD: u8 = 245;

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
#[allow(clippy::too_many_arguments)]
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
        #[inline]
        fn is_ink(px: &[u8]) -> bool {
            px[0] < INK_THRESHOLD || px[1] < INK_THRESHOLD || px[2] < INK_THRESHOLD
        }

        let row_slice = |ly: usize| -> &[u8] {
            let start = ((ry + ly) * src_w + rx) * 4;
            &bgra[start..start + rw * 4]
        };

        // 1. Scan inward from top and bottom edges to skip blank margins without visiting interior pixels.
        let min_y = (0..rh).find(|&ly| row_slice(ly).chunks_exact(4).any(is_ink));

        if let Some(min_y) = min_y {
            let max_y = (min_y..rh)
                .rev()
                .find(|&ly| row_slice(ly).chunks_exact(4).any(is_ink))
                .unwrap_or(min_y);

            // Seed left/right bounds from the first ink row (guaranteed to contain ink),
            // then only inspect pixels outside [min_x..=max_x] on subsequent rows.
            let first_row = row_slice(min_y);
            let mut min_x = first_row
                .chunks_exact(4)
                .position(is_ink)
                .unwrap_or(0);
            let mut max_x = first_row[min_x * 4..]
                .chunks_exact(4)
                .rposition(is_ink)
                .map_or(min_x, |off| min_x + off);

            for ly in (min_y + 1)..=max_y {
                if min_x == 0 && max_x + 1 == rw {
                    break;
                }
                let row = row_slice(ly);
                if min_x > 0
                    && let Some(lx) = row[..min_x * 4].chunks_exact(4).position(is_ink)
                {
                    min_x = lx;
                }
                if max_x + 1 < rw
                    && let Some(off) = row[(max_x + 1) * 4..].chunks_exact(4).rposition(is_ink)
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
}
