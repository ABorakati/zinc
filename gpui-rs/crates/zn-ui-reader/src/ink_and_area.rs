//! Freehand ink drawing, vector GPUI canvas rendering, area-crop PNG export,
//! and incremental PDF annotation write-back via `zn-pdf-annot`.

use std::path::Path;
use std::sync::Arc;
#[cfg(all(test, not(target_arch = "wasm32")))]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context as _;
use anyhow::{Result, bail};
use gpui::{Hsla, IntoElement, PathBuilder, Styled, canvas, point, px};
#[cfg(not(target_arch = "wasm32"))]
use image::{ImageFormat, RgbaImage};
use zn_pdf_annot::{AnnotationPosition, PdfAnnotation};

use crate::annotation_model::PageSpace;
use crate::pdf_engine::{NormalizedRect, ReaderAnnotation};

/// Minimum normalized Euclidean distance between consecutive ink sample points.
const INK_MIN_POINT_DIST: f32 = 0.0025;
/// Default PDF stroke width (in points) when writing ink annotations back to PDF.
const DEFAULT_PDF_INK_WIDTH_PT: f64 = 2.0;

// ------------------------------------------------------------------------------------------------
// 1. Freehand Ink Engine & GPUI Vector Canvas Renderer
// ------------------------------------------------------------------------------------------------

/// Live in-progress freehand ink stroke in unrotated top-left normalized `[0.0, 1.0]` page space.
#[derive(Debug, Clone)]
pub struct InkDraft {
    pub page_index: usize,
    pub points: Vec<(f32, f32)>,
    pub color: String,
    pub width: f32,
}

/// Append a normalized `(nx, ny)` point to `draft`, deduplicating points closer than `0.0025`
/// normalized distance from the previous sample for smooth, compact polylines.
pub fn append_ink_point(draft: &mut InkDraft, nx: f32, ny: f32) {
    if !nx.is_finite() || !ny.is_finite() {
        return;
    }
    let nx = nx.clamp(0.0, 1.0);
    let ny = ny.clamp(0.0, 1.0);

    if let Some(&(px_prev, py_prev)) = draft.points.last() {
        let dx = nx - px_prev;
        let dy = ny - py_prev;
        if dx * dx + dy * dy < INK_MIN_POINT_DIST * INK_MIN_POINT_DIST {
            return;
        }
    }

    draft.points.push((nx, ny));
}

/// Compute the tight top-left normalized bounding box enclosing all ink strokes.
pub fn ink_bounding_rect(paths: &[Vec<(f32, f32)>]) -> NormalizedRect {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for path in paths {
        for &(x, y) in path {
            if x.is_finite() && y.is_finite() {
                let cx = x.clamp(0.0, 1.0);
                let cy = y.clamp(0.0, 1.0);
                min_x = min_x.min(cx);
                min_y = min_y.min(cy);
                max_x = max_x.max(cx);
                max_y = max_y.max(cy);
            }
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() {
        return NormalizedRect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
    }

    NormalizedRect {
        x: min_x,
        y: min_y,
        w: (max_x - min_x).max(0.002).min(1.0 - min_x),
        h: (max_y - min_y).max(0.002).min(1.0 - min_y),
    }
}

/// Exact Euclidean distance from point `(px, py)` to line segment `(ax, ay)-(bx, by)`.
fn point_to_segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq <= f32::EPSILON {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0)
    };
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    (px - cx).hypot(py - cy)
}

/// Returns `true` if any point or segment of `stroke` comes within `radius_norm` of `(nx, ny)`.
fn stroke_hit_by_eraser(stroke: &[(f32, f32)], nx: f32, ny: f32, radius_norm: f32) -> bool {
    match stroke.len() {
        0 => false,
        1 => {
            let (sx, sy) = stroke[0];
            (nx - sx).hypot(ny - sy) <= radius_norm
        }
        _ => stroke.windows(2).any(|seg| {
            let (ax, ay) = seg[0];
            let (bx, by) = seg[1];
            point_to_segment_distance(nx, ny, ax, ay, bx, by) <= radius_norm
        }),
    }
}

/// Erase any freehand `"ink"` stroke on `page_index` intersecting the eraser circle centered at
/// normalized `(nx, ny)` with radius `radius_norm`.
///
/// Uses an exact point-to-segment distance check across every stroke of every `"ink"` annotation
/// on `page_index`. Removes any hit stroke, updates the annotation's bounding rect if strokes
/// remain, and drops the annotation completely if no strokes remain. Returns `true` if anything
/// was erased. An annotation that `may_erase` rules out stays as it is.
pub fn erase_ink_near(
    annotations: &mut Vec<ReaderAnnotation>,
    page_index: usize,
    nx: f32,
    ny: f32,
    radius_norm: f32,
    may_erase: impl Fn(&ReaderAnnotation) -> bool,
) -> bool {
    if !nx.is_finite() || !ny.is_finite() || !radius_norm.is_finite() {
        return false;
    }
    let radius = radius_norm.max(0.0);
    let mut erased_any = false;

    annotations.retain_mut(|ann| {
        if ann.page_index != page_index || !ann.annotation_type.eq_ignore_ascii_case("ink") || !may_erase(ann) {
            return true;
        }

        let before = ann.ink_paths.len();
        ann.ink_paths
            .retain(|stroke| !stroke_hit_by_eraser(stroke, nx, ny, radius));

        if ann.ink_paths.len() != before {
            erased_any = true;
            if ann.ink_paths.is_empty() {
                return false;
            }
            ann.rects = vec![ink_bounding_rect(&ann.ink_paths)];
        }
        true
    });

    erased_any
}

/// Rotate an unrotated top-left normalized page point `(nx, ny)` clockwise by `rot` degrees
/// (`0`, `90`, `180`, `270`), matching `NormalizedRect::rotate`.
fn rotate_norm_point(nx: f32, ny: f32, rot: u16) -> (f32, f32) {
    let x = nx.clamp(0.0, 1.0);
    let y = ny.clamp(0.0, 1.0);
    match rot % 360 {
        90 => ((1.0 - y).clamp(0.0, 1.0), x),
        180 => ((1.0 - x).clamp(0.0, 1.0), (1.0 - y).clamp(0.0, 1.0)),
        270 => (y, (1.0 - x).clamp(0.0, 1.0)),
        _ => (x, y),
    }
}

/// Render crisp, hardware-accelerated vector ink strokes over a PDF page at any zoom and rotation
/// (`0`/`90`/`180`/`270`) using `gpui::canvas` and `gpui::PathBuilder::stroke`.
///
/// Each entry in `strokes` is `(normalized_points, color, stroke_width_px)`.
pub fn render_ink_canvas(
    strokes: Vec<(Vec<(f32, f32)>, Hsla, f32)>,
    disp_w: f32,
    disp_h: f32,
    rot: u16,
) -> impl IntoElement {
    let safe_w = disp_w.max(1.0);
    let safe_h = disp_h.max(1.0);

    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, _, window, _cx| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let w = if bw > 0.0 { bw } else { safe_w };
            let h = if bh > 0.0 { bh } else { safe_h };

            let to_window_pt = |nx: f32, ny: f32| {
                let (rx, ry) = rotate_norm_point(nx, ny, rot);
                point(bounds.origin.x + px(rx * w), bounds.origin.y + px(ry * h))
            };

            for (pts, color, width) in &strokes {
                if pts.is_empty() {
                    continue;
                }
                let stroke_w = width.max(0.5);
                let mut builder = PathBuilder::stroke(px(stroke_w));

                if pts.len() == 1 {
                    let p0 = to_window_pt(pts[0].0, pts[0].1);
                    builder.move_to(p0);
                    builder.line_to(point(p0.x + px(0.5), p0.y + px(0.5)));
                } else if pts.len() == 2 {
                    builder.move_to(to_window_pt(pts[0].0, pts[0].1));
                    builder.line_to(to_window_pt(pts[1].0, pts[1].1));
                } else {
                    let p0 = to_window_pt(pts[0].0, pts[0].1);
                    builder.move_to(p0);
                    for i in 1..pts.len() - 1 {
                        let ctrl = to_window_pt(pts[i].0, pts[i].1);
                        let next = to_window_pt(pts[i + 1].0, pts[i + 1].1);
                        let mid = point(
                            px((f32::from(ctrl.x) + f32::from(next.x)) * 0.5),
                            px((f32::from(ctrl.y) + f32::from(next.y)) * 0.5),
                        );
                        builder.curve_to(mid, ctrl);
                    }
                    let last = pts[pts.len() - 1];
                    builder.line_to(to_window_pt(last.0, last.1));
                }

                if let Ok(path) = builder.build() {
                    window.paint_path(path, *color);
                }
            }
        },
    )
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .w(px(safe_w))
    .h(px(safe_h))
}

// ------------------------------------------------------------------------------------------------
// 2. Area / Image Crop Annotations & PNG Export
// ------------------------------------------------------------------------------------------------

/// Live in-progress rectangular area/image selection in top-left normalized `[0.0, 1.0]` page space.
#[derive(Debug, Clone)]
pub struct AreaDraft {
    pub page_index: usize,
    pub start_x: f32,
    pub start_y: f32,
    pub cur_x: f32,
    pub cur_y: f32,
    pub color: String,
}

impl AreaDraft {
    /// Returns the normalized top-left rectangle regardless of drag direction.
    pub fn normalized_rect(&self) -> NormalizedRect {
        let x0 = self.start_x.clamp(0.0, 1.0);
        let y0 = self.start_y.clamp(0.0, 1.0);
        let x1 = self.cur_x.clamp(0.0, 1.0);
        let y1 = self.cur_y.clamp(0.0, 1.0);
        let x = x0.min(x1);
        let y = y0.min(y1);
        NormalizedRect {
            x,
            y,
            w: (x1 - x0).abs(),
            h: (y1 - y0).abs(),
        }
    }
}

/// Sanitize an arbitrary string into a safe single-segment ASCII filename.
///
/// Strips path separators (`/`, `\`), drive colons, `..` traversal sequences, leading dots,
/// control characters, and non-ASCII/unsafe symbols while keeping ASCII alphanumerics, `-`, `_`,
/// and `.` and collapsing whitespace runs into `_`. Always returns a non-empty safe filename.
pub fn sanitize_export_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(128));
    let mut prev_was_sep = false;

    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_was_sep = false;
        } else if ch == '.' {
            // Only keep dots that follow an ASCII alphanumeric (preserves extensions like `.png`
            // and labels like `S1.2` while eliminating `..`, `/.`, and leading hidden-file dots).
            if out.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric) {
                out.push('.');
                prev_was_sep = false;
            }
        } else if ch == '_' || ch.is_whitespace() || ch == '/' || ch == '\\' {
            if !out.is_empty() && !prev_was_sep {
                out.push('_');
                prev_was_sep = true;
            }
        }
        // All other characters (`:`, `*`, `?`, `"`, `<`, `>`, `|`, control, non-ASCII) are stripped.
    }

    // Remove any `._` or `_.` edge artifacts and trim leading/trailing dots/underscores.
    let cleaned = out.trim_matches(|c| c == '.' || c == '_');
    if cleaned.is_empty() {
        return "area_crop".to_owned();
    }

    // Cap length to 120 ASCII characters while preserving a short file extension like `.png`.
    const MAX_LEN: usize = 120;
    if cleaned.len() <= MAX_LEN {
        return cleaned.to_owned();
    }
    if let Some(dot) = cleaned.rfind('.') {
        let ext = &cleaned[dot..];
        if ext.len() >= 2 && ext.len() <= 10 && dot > 0 {
            let keep = MAX_LEN.saturating_sub(ext.len());
            let prefix = cleaned[..keep].trim_end_matches(['.', '_']);
            if !prefix.is_empty() {
                return format!("{prefix}{ext}");
            }
        }
    }
    cleaned[..MAX_LEN].trim_end_matches(['.', '_']).to_owned()
}

/// Build a safe default PNG filename for an exported Area annotation on `page_index`.
pub fn default_area_export_filename(page_index: usize, ann_id: &str) -> String {
    let stem = sanitize_export_filename(&format!("zinc_area_p{}_{ann_id}", page_index + 1));
    let stem = stem.strip_suffix(".png").unwrap_or(&stem);
    format!("{stem}.png")
}

/// Crop `rect` (top-left normalized `[0.0, 1.0]`) from a rendered BGRA8 page bitmap,
/// swizzle BGRA -> RGBA, and export a PNG to `out_path`.
///
/// Returns the exported `(crop_width, crop_height)` in pixels.
#[cfg(not(target_arch = "wasm32"))]
pub fn export_area_crop_png(
    page_bgra: &[u8],
    img_w: u32,
    img_h: u32,
    rect: NormalizedRect,
    out_path: &Path,
) -> Result<(u32, u32)> {
    if img_w == 0 || img_h == 0 {
        bail!("cannot crop empty page bitmap ({img_w}x{img_h})");
    }

    let expected_len = (img_w as usize)
        .checked_mul(img_h as usize)
        .and_then(|px_count| px_count.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("page bitmap dimensions overflow ({img_w}x{img_h})"))?;

    if page_bgra.len() < expected_len {
        bail!(
            "page BGRA buffer too small: got {} bytes, expected at least {}",
            page_bgra.len(),
            expected_len
        );
    }

    let nx0 = rect.x.clamp(0.0, 1.0);
    let ny0 = rect.y.clamp(0.0, 1.0);
    let nx1 = (rect.x + rect.w.max(0.0)).clamp(0.0, 1.0);
    let ny1 = (rect.y + rect.h.max(0.0)).clamp(0.0, 1.0);

    let px0 = ((nx0 * img_w as f32).floor() as u32).min(img_w - 1);
    let py0 = ((ny0 * img_h as f32).floor() as u32).min(img_h - 1);
    let px1 = ((nx1 * img_w as f32).ceil() as u32).clamp(px0 + 1, img_w);
    let py1 = ((ny1 * img_h as f32).ceil() as u32).clamp(py0 + 1, img_h);

    let crop_w = px1 - px0;
    let crop_h = py1 - py0;

    let mut rgba = vec![0u8; (crop_w as usize) * (crop_h as usize) * 4];
    for row in 0..crop_h {
        let src_row_start = ((py0 + row) as usize) * (img_w as usize) + (px0 as usize);
        let dst_row_start = (row as usize) * (crop_w as usize);
        for col in 0..crop_w {
            let s = (src_row_start + col as usize) * 4;
            let d = (dst_row_start + col as usize) * 4;
            // BGRA -> RGBA
            rgba[d] = page_bgra[s + 2];
            rgba[d + 1] = page_bgra[s + 1];
            rgba[d + 2] = page_bgra[s];
            rgba[d + 3] = page_bgra[s + 3];
        }
    }

    let img = RgbaImage::from_raw(crop_w, crop_h, rgba)
        .ok_or_else(|| anyhow::anyhow!("failed to construct {crop_w}x{crop_h} RGBA image"))?;

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating parent directory {}", parent.display()))?;
        }
    }

    img.save_with_format(out_path, ImageFormat::Png)
        .with_context(|| format!("writing area crop PNG to {}", out_path.display()))?;

    Ok((crop_w, crop_h))
}

/// Browser/WASM stub: writing PNG files to local disk is unavailable on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn export_area_crop_png(
    _page_bgra: &[u8],
    _img_w: u32,
    _img_h: u32,
    _rect: NormalizedRect,
    _out_path: &Path,
) -> Result<(u32, u32)> {
    bail!("Exporting PNG files to disk is not supported in the browser")
}

// ------------------------------------------------------------------------------------------------
// 3. Incremental PDF Annotation Write-Back via `zn-pdf-annot`
// ------------------------------------------------------------------------------------------------

/// The type an annotation of `kind` is written into a PDF as, or `None` for one the reader
/// cannot write back without turning it into something else.
pub(crate) fn writable_annotation_type(kind: &str) -> Option<&'static str> {
    Some(match kind.trim().to_ascii_lowercase().as_str() {
        "highlight" => "highlight",
        "underline" => "underline",
        "squiggly" => "squiggly",
        "strikeout" => "strikeout",
        "note" => "note",
        "image" | "area" => "image",
        "ink" => "ink",
        "text" | "freetext" => "text",
        _ => return None,
    })
}

/// Convert a reader annotation (fractions of the shown page) into a
/// `zn_pdf_annot::PdfAnnotation` (PDF coordinates); `None` for a type that cannot be written.
fn reader_annotation_to_pdf_annot(
    ann: &ReaderAnnotation,
    space: &PageSpace,
) -> Option<PdfAnnotation> {
    let annotation_type = writable_annotation_type(&ann.annotation_type)?.to_owned();

    let (rects, paths, width) = if annotation_type == "ink" {
        let converted_paths: Vec<Vec<f64>> = ann
            .ink_paths
            .iter()
            .filter(|stroke| !stroke.is_empty())
            .map(|stroke| {
                stroke
                    .iter()
                    .flat_map(|&(nx, ny)| {
                        <[f64; 2]>::from(space.user_point(nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)))
                    })
                    .collect()
            })
            .collect();
        let paths_opt = if converted_paths.is_empty() {
            None
        } else {
            Some(converted_paths)
        };
        (None, paths_opt, Some(DEFAULT_PDF_INK_WIDTH_PT))
    } else {
        let converted_rects: Vec<[f64; 4]> = ann
            .rects
            .iter()
            .map(|r| {
                let x = r.x.clamp(0.0, 1.0);
                let y = r.y.clamp(0.0, 1.0);
                space.user_rect(NormalizedRect {
                    x,
                    y,
                    w: (r.x + r.w.max(0.0)).clamp(0.0, 1.0) - x,
                    h: (r.y + r.h.max(0.0)).clamp(0.0, 1.0) - y,
                })
            })
            .collect();
        let rects_opt = if converted_rects.is_empty() {
            None
        } else {
            Some(converted_rects)
        };
        (rects_opt, None, None)
    };

    let color = if ann.color.trim().is_empty() {
        "#ffd400".to_owned()
    } else {
        ann.color.trim().to_owned()
    };

    Some(PdfAnnotation {
        id: ann.id.clone(),
        annotation_type,
        text: ann.text.clone(),
        comment: ann.comment.clone(),
        color,
        page_label: None,
        sort_index: None,
        position: AnnotationPosition {
            page_index: ann.page_index,
            rects,
            paths,
            width,
            rotation: None,
            font_size: None,
        },
        author_name: ann.author_name.clone(),
        date_modified: String::new(),
        tags: ann.tags.clone(),
        transferable: None,
    })
}

/// Write `annotations` into `pdf_path` and remove `deleted_ids` from it, via
/// [`zn_pdf_annot::sync_pdf_annotations`] (with `/AP` appearance streams, signature-safe
/// incremental updates, and crash-safe verified atomic replacement). Annotations of a type the
/// reader cannot write stay as the file has them.
///
/// On `wasm32`, updates an in-memory PDF registered via `register_memory_pdf`.
/// Returns the number of annotations written.
pub fn save_annotations_to_pdf(
    pdf_path: &Path,
    annotations: &[ReaderAnnotation],
    deleted_ids: &[String],
    password: Option<&str>,
) -> Result<usize> {
    let key_str = pdf_path.to_str();
    let in_memory = key_str.and_then(crate::pdf_engine::lookup_memory_pdf);

    #[cfg(not(target_arch = "wasm32"))]
    let (orig_bytes, write_to_memory) = match in_memory {
        Some(bytes) => (bytes, true),
        None => (
            std::fs::read(pdf_path)
                .with_context(|| format!("reading PDF {}", pdf_path.display()))?,
            false,
        ),
    };
    #[cfg(target_arch = "wasm32")]
    let orig_bytes = match in_memory {
        Some(bytes) => bytes,
        None => bail!("Saving PDF annotations to local disk is not supported in the browser"),
    };

    let orig_bytes = Arc::new(orig_bytes);
    let spaces = crate::pdf_engine::page_spaces_from_bytes(&orig_bytes, password)
        .ok_or_else(|| anyhow::anyhow!("the PDF's pages could not be read"))?;
    let pdf_annots: Vec<PdfAnnotation> = annotations
        .iter()
        .filter_map(|ann| {
            let converted = reader_annotation_to_pdf_annot(ann, spaces.get(ann.page_index)?)?;
            let has_geometry = if converted.annotation_type == "ink" {
                converted
                    .position
                    .paths
                    .as_ref()
                    .is_some_and(|p| !p.is_empty())
            } else {
                converted
                    .position
                    .rects
                    .as_ref()
                    .is_some_and(|r| !r.is_empty())
            };
            has_geometry.then_some(converted)
        })
        .collect();

    let count = pdf_annots.len();
    if count == 0 && deleted_ids.is_empty() {
        return Ok(0);
    }
    let opts = zn_pdf_annot::WriteAnnotationsOptions {
        password: password.map(str::to_owned),
        deleted_ids: deleted_ids.to_vec(),
        generate_appearances: true,
        compact_if_unsigned: false,
    };
    let updated_bytes = zn_pdf_annot::sync_pdf_annotations(&orig_bytes, &pdf_annots, &opts)
        .map_err(|e| anyhow::anyhow!("PDF annotation sync failed: {e}"))?;

    #[cfg(target_arch = "wasm32")]
    {
        zn_pdf_annot::atomic::verify_pdf_bytes(&updated_bytes)
            .map_err(|e| anyhow::anyhow!("verifying updated PDF bytes failed: {e}"))?;
        if let Some(key) = key_str {
            crate::pdf_engine::register_memory_pdf(key, updated_bytes);
        }
        return Ok(count);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        if write_to_memory {
            zn_pdf_annot::atomic::verify_pdf_bytes(&updated_bytes)
                .map_err(|e| anyhow::anyhow!("verifying updated PDF bytes failed: {e}"))?;
            if let Some(key) = key_str {
                crate::pdf_engine::register_memory_pdf(key, updated_bytes);
            }
            return Ok(count);
        }

        zn_pdf_annot::atomic_write_verified_pdf(pdf_path, &updated_bytes)
            .map_err(|e| anyhow::anyhow!("atomic PDF save failed: {e}"))?;
        Ok(count)
    }
}

// ------------------------------------------------------------------------------------------------
// Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_engine::PdfDocumentData;

    fn unique_temp_path(name: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "zn_ui_reader_{}_{}_{}",
            std::process::id(),
            nonce,
            name
        ))
    }

    #[test]
    fn append_ink_point_deduplicates_and_area_draft_normalizes() {
        let mut draft = InkDraft {
            page_index: 0,
            points: Vec::new(),
            color: "#ff6666".to_owned(),
            width: 2.5,
        };
        append_ink_point(&mut draft, 0.20, 0.30);
        // Closer than 0.0025 -> dropped.
        append_ink_point(&mut draft, 0.201, 0.301);
        // Farther than 0.0025 -> kept.
        append_ink_point(&mut draft, 0.25, 0.35);
        assert_eq!(draft.points.len(), 2);

        let bbox = ink_bounding_rect(&[draft.points.clone()]);
        assert!((bbox.x - 0.20).abs() < 1e-5);
        assert!((bbox.y - 0.30).abs() < 1e-5);
        assert!((bbox.w - 0.05).abs() < 1e-5);
        assert!((bbox.h - 0.05).abs() < 1e-5);

        // Reverse drag (bottom-right to top-left) normalizes cleanly.
        let area = AreaDraft {
            page_index: 0,
            start_x: 0.75,
            start_y: 0.65,
            cur_x: 0.25,
            cur_y: 0.15,
            color: "#a28ae5".to_owned(),
        };
        let r = area.normalized_rect();
        assert!((r.x - 0.25).abs() < 1e-5);
        assert!((r.y - 0.15).abs() < 1e-5);
        assert!((r.w - 0.50).abs() < 1e-5);
        assert!((r.h - 0.50).abs() < 1e-5);
    }

    #[test]
    fn erase_ink_near_hits_segment_and_leaves_distant_strokes() {
        let near_stroke = vec![(0.10, 0.50), (0.50, 0.50)];
        let far_stroke = vec![(0.80, 0.80), (0.90, 0.90)];
        let other_page_stroke = vec![(0.10, 0.50), (0.50, 0.50)];

        let mut annotations = vec![
            ReaderAnnotation {
                id: "INK_MULTI".to_owned(),
                annotation_type: "ink".to_owned(),
                text: None,
                comment: String::new(),
                color: "#ff6666".to_owned(),
                page_index: 0,
                rects: vec![ink_bounding_rect(&[
                    near_stroke.clone(),
                    far_stroke.clone(),
                ])],
                author_name: "Tester".to_owned(),
                tags: vec![],
                ink_paths: vec![near_stroke, far_stroke.clone()],
            },
            ReaderAnnotation {
                id: "INK_PAGE1".to_owned(),
                annotation_type: "ink".to_owned(),
                text: None,
                comment: String::new(),
                color: "#2ea8e5".to_owned(),
                page_index: 1,
                rects: vec![ink_bounding_rect(&[other_page_stroke.clone()])],
                author_name: "Tester".to_owned(),
                tags: vec![],
                ink_paths: vec![other_page_stroke],
            },
        ];

        // Erase near the middle of `near_stroke` (far from both endpoints) -> hits segment.
        assert!(erase_ink_near(&mut annotations, 0, 0.30, 0.51, 0.02, |_| true));
        assert_eq!(annotations.len(), 2);
        assert_eq!(annotations[0].ink_paths, vec![far_stroke]);
        assert!((annotations[0].rects[0].x - 0.80).abs() < 1e-5);
        // Page 1 stroke must remain completely untouched.
        assert_eq!(annotations[1].ink_paths.len(), 1);

        // Missing every stroke on page 0 returns false.
        assert!(!erase_ink_near(&mut annotations, 0, 0.15, 0.15, 0.02, |_| true));

        // Erasing the last remaining stroke on `INK_MULTI` drops the annotation entirely.
        assert!(erase_ink_near(&mut annotations, 0, 0.85, 0.85, 0.02, |_| true));
        assert_eq!(annotations.len(), 1);
        assert_eq!(annotations[0].id, "INK_PAGE1");
    }

    #[test]
    fn export_area_crop_png_crops_bgra_and_writes_readable_png() {
        let img_w = 100u32;
        let img_h = 80u32;
        let mut bgra = vec![0u8; (img_w * img_h * 4) as usize];

        // Fill target crop region [25..75, 20..60] with BGRA = (10, 120, 240, 255)
        // which must swizzle to RGBA = (240, 120, 10, 255).
        for y in 20..60 {
            for x in 25..75 {
                let idx = ((y * img_w + x) * 4) as usize;
                bgra[idx] = 10; // B
                bgra[idx + 1] = 120; // G
                bgra[idx + 2] = 240; // R
                bgra[idx + 3] = 255; // A
            }
        }

        let out_path = unique_temp_path("area_crop.png");
        let rect = NormalizedRect {
            x: 0.25,
            y: 0.25,
            w: 0.50,
            h: 0.50,
        };

        let (cw, ch) = export_area_crop_png(&bgra, img_w, img_h, rect, &out_path)
            .expect("export_area_crop_png should succeed");
        assert_eq!((cw, ch), (50, 40));

        let decoded = image::open(&out_path)
            .expect("exported PNG should be readable by image::open")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (50, 40));
        assert_eq!(*decoded.get_pixel(0, 0), image::Rgba([240, 120, 10, 255]));
        assert_eq!(*decoded.get_pixel(25, 20), image::Rgba([240, 120, 10, 255]));

        let _ = std::fs::remove_file(&out_path);
    }

    #[test]
    fn incremental_pdf_write_back_roundtrips_highlight_and_ink() {
        let doc = PdfDocumentData::load(None, "Incremental Writeback Test");
        assert!(
            !doc.bytes.is_empty(),
            "demo PDF bytes must be non-empty for incremental write-back"
        );

        let pdf_path = unique_temp_path("annotated.pdf");
        std::fs::write(&pdf_path, doc.bytes.as_slice()).expect("write base demo PDF");

        let (pw, ph) = doc.page_dims[0];
        let annotations = vec![
            ReaderAnnotation {
                id: "HL_TEST_01".to_owned(),
                annotation_type: "highlight".to_owned(),
                text: Some("Important claim".to_owned()),
                comment: "Verify methodology".to_owned(),
                color: "#ffd400".to_owned(),
                page_index: 0,
                rects: vec![NormalizedRect {
                    x: 0.12,
                    y: 0.20,
                    w: 0.45,
                    h: 0.03,
                }],
                author_name: "Ada Lovelace".to_owned(),
                tags: vec!["methods".to_owned(), "key".to_owned()],
                ink_paths: vec![],
            },
            ReaderAnnotation {
                id: "INK_TEST_01".to_owned(),
                annotation_type: "ink".to_owned(),
                text: None,
                comment: "Margin sketch".to_owned(),
                color: "#ff6666".to_owned(),
                page_index: 0,
                rects: vec![],
                author_name: "Grace Hopper".to_owned(),
                tags: vec!["sketch".to_owned()],
                ink_paths: vec![vec![(0.15, 0.40), (0.25, 0.45), (0.35, 0.40)]],
            },
        ];

        let written = save_annotations_to_pdf(&pdf_path, &annotations, &[], None)
            .expect("save_annotations_to_pdf should succeed");
        assert_eq!(written, 2);

        let updated_bytes = std::fs::read(&pdf_path).expect("read updated PDF");
        // Incremental update must preserve 100% of original PDF bytes verbatim.
        assert!(updated_bytes.len() > doc.bytes.len());
        assert_eq!(&updated_bytes[..doc.bytes.len()], doc.bytes.as_slice());

        let read_back = zn_pdf_annot::read_pdf_annotations(&updated_bytes)
            .expect("zn_pdf_annot::read_pdf_annotations should parse updated PDF");

        let hl = read_back
            .iter()
            .find(|a| a.id == "HL_TEST_01")
            .expect("highlight annotation should roundtrip");
        assert_eq!(hl.annotation_type, "highlight");
        assert_eq!(hl.comment, "Verify methodology");
        assert_eq!(hl.color, "#ffd400");
        assert_eq!(hl.author_name, "Ada Lovelace");
        assert_eq!(hl.tags, vec!["methods".to_owned(), "key".to_owned()]);
        let hl_rect = hl.position.rects.as_ref().expect("highlight rects")[0];
        assert!((hl_rect[0] - 0.12 * pw as f64).abs() < 0.05);
        assert!((hl_rect[1] - (1.0 - 0.23) * ph as f64).abs() < 0.05);
        assert!((hl_rect[2] - 0.57 * pw as f64).abs() < 0.05);
        assert!((hl_rect[3] - (1.0 - 0.20) * ph as f64).abs() < 0.05);

        let ink = read_back
            .iter()
            .find(|a| a.id == "INK_TEST_01")
            .expect("ink annotation should roundtrip");
        assert_eq!(ink.annotation_type, "ink");
        assert_eq!(ink.comment, "Margin sketch");
        assert_eq!(ink.color, "#ff6666");
        assert_eq!(ink.author_name, "Grace Hopper");
        assert_eq!(ink.tags, vec!["sketch".to_owned()]);
        let ink_paths = ink.position.paths.as_ref().expect("ink paths");
        assert_eq!(ink_paths.len(), 1);
        assert_eq!(ink_paths[0].len(), 6);
        assert!((ink_paths[0][0] - 0.15 * pw as f64).abs() < 0.05);
        assert!((ink_paths[0][1] - (1.0 - 0.40) * ph as f64).abs() < 0.05);

        let _ = std::fs::remove_file(&pdf_path);
    }

    #[test]
    fn saving_keeps_types_it_cannot_write_and_removes_deleted_annotations() {
        let annotation = |id: &str, kind: &str, y: f32| ReaderAnnotation {
            id: id.to_owned(),
            annotation_type: kind.to_owned(),
            text: None,
            comment: String::new(),
            color: "#ffd400".to_owned(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.1,
                y,
                w: 0.3,
                h: 0.05,
            }],
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let doc = PdfDocumentData::load(None, "Writeback Types");
        let space = PageSpace::upright(doc.page_dims[0].0, doc.page_dims[0].1);
        let mut stamp = reader_annotation_to_pdf_annot(
            &annotation("STAMP001", "highlight", 0.2),
            &space,
        )
        .expect("writable");
        stamp.annotation_type = "stamp".to_owned();
        let doomed =
            reader_annotation_to_pdf_annot(&annotation("GONE0001", "highlight", 0.4), &space)
                .expect("writable");
        let base = zn_pdf_annot::write_pdf_annotations(&doc.bytes, &[stamp, doomed])
            .expect("seed the file");
        let pdf_path = unique_temp_path("types.pdf");
        std::fs::write(&pdf_path, base).expect("write seeded PDF");

        let written = save_annotations_to_pdf(
            &pdf_path,
            &[annotation("STAMP001", "stamp", 0.2)],
            &["GONE0001".to_owned()],
            None,
        )
        .expect("save");
        assert_eq!(written, 0);

        let read_back = zn_pdf_annot::read_pdf_annotations(
            &std::fs::read(&pdf_path).expect("read updated PDF"),
        )
        .expect("parse updated PDF");
        let kinds: Vec<(&str, &str)> = read_back
            .iter()
            .map(|a| (a.id.as_str(), a.annotation_type.as_str()))
            .collect();
        assert_eq!(kinds, [("STAMP001", "stamp")]);

        let _ = std::fs::remove_file(&pdf_path);
    }

    #[test]
    fn sanitize_export_filename_strips_separators_and_unsafe_chars() {
        assert_eq!(
            sanitize_export_filename("zinc_area_p2_ANN-01.png"),
            "zinc_area_p2_ANN-01.png"
        );
        assert_eq!(
            sanitize_export_filename("  my   area   crop.png  "),
            "my_area_crop.png"
        );

        // Path traversal, drive letters, null bytes, and bidi overrides cannot escape the folder.
        for bad in [
            "../../etc/passwd",
            "..\\..\\windows\\evil.png",
            "C:\\Users\\evil:file*?\"<>|.png",
            "...hidden...",
            "a\0b/c",
            "\u{202e}gnp.live",
        ] {
            let safe = sanitize_export_filename(bad);
            assert!(!safe.is_empty());
            assert!(!safe.contains('/'));
            assert!(!safe.contains('\\'));
            assert!(!safe.contains(':'));
            assert!(!safe.contains(".."));
            assert!(!safe.starts_with('.'));
            assert!(safe.is_ascii());
        }

        assert_eq!(sanitize_export_filename("   /\\::***   "), "area_crop");
        assert_eq!(
            default_area_export_filename(2, "../../evil:id"),
            "zinc_area_p3_evilid.png"
        );
        let long_name = default_area_export_filename(0, &"A".repeat(300));
        assert!(long_name.ends_with(".png"));
        assert!(long_name.len() <= 124);
    }
}
