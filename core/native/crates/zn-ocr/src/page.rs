//! One page of a PDF for text recognition: whether it is a scan, what it looks like, and what
//! recognising it adds. The reader and the `pdf_edit` tool both go through here.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use hayro::hayro_interpret::{InterpreterCache, InterpreterSettings, RenderContent};
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::page::Page;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use zn_base::error::{CoreError, CoreResult};
use zn_pdf::pdf_hayro::{PdfExtractOptions, extract_structured_pages};
use zn_pdf::scan::{EDGE_BAND, PageLayout, page_layout};
use zn_pdf_annot::{OcrFontSpec, OcrPageLayerSpec};

use crate::{
    OcrImageRef, OcrOptions, OcrPageResult, OcrWord, RasterPixelFormat, build_type3_ocr_layer,
    format_reading_text,
};

/// Resolution pages are drawn at for recognition unless a caller asks for another.
pub const RECOGNITION_DPI: f32 = 200.0;
/// Longest side of a drawn page, in pixels.
pub const MAX_RASTER_SIDE: u32 = 4096;
/// Resolution of the blank-page check: enough to see print, cheap to draw.
const CHECK_DPI: f32 = 40.0;

/// A page drawn as straight-alpha RGBA8.
pub struct PageRaster {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Pixels per inch actually used, after the size limits.
    pub dpi: f32,
    /// Size of the page as displayed, in points.
    pub width_pt: f32,
    pub height_pt: f32,
}

/// Draw `page` on white at `dpi`, or smaller so that neither side passes `max_width` (width only)
/// or [`MAX_RASTER_SIDE`].
pub fn render_page(
    page: &Page<'_>,
    dpi: f32,
    max_width: Option<u32>,
    content: RenderContent,
) -> CoreResult<PageRaster> {
    let (w_pt, h_pt) = page.render_dimensions();
    let width_pt = w_pt.max(1.0);
    let height_pt = h_pt.max(1.0);
    let mut scale = dpi / 72.0;
    if let Some(limit) = max_width
        && width_pt * scale > limit as f32
    {
        scale = (limit as f32 / width_pt).max(0.05);
    }
    let max_side = MAX_RASTER_SIDE as f32;
    if width_pt * scale > max_side {
        scale = (max_side / width_pt).max(0.05);
    }
    if height_pt * scale > max_side {
        scale = (max_side / height_pt).max(0.05);
    }

    let pixmap = catch_unwind(AssertUnwindSafe(|| {
        let cache = RenderCache::new();
        let interpreter = InterpreterSettings {
            render_content: content,
            ..InterpreterSettings::default()
        };
        let pixmap = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        render(page, &cache, &interpreter, &RenderSettings::default(), &pixmap)
    }))
    .map_err(|_| CoreError::InvalidInput("PDF renderer panicked".into()))?;

    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    if width == 0 || height == 0 {
        return Err(CoreError::InvalidInput("rendered page is empty".into()));
    }
    // The renderer premultiplies; undo that only if a pixel is translucent.
    let source = pixmap.data_as_u8_slice();
    let mut rgba = source.to_vec();
    if source.as_chunks::<4>().0.iter().any(|px| px[3] != 255 && px[3] != 0) {
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = u32::from(px[3]);
            if a != 0 && a != 255 {
                for channel in &mut px[..3] {
                    *channel = ((u32::from(*channel) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }

    Ok(PageRaster {
        width,
        height,
        rgba,
        dpi: scale * 72.0,
        width_pt,
        height_pt,
    })
}

fn layout_of(page: &Page<'_>) -> PageLayout {
    catch_unwind(AssertUnwindSafe(|| page_layout(page, &InterpreterCache::new()))).unwrap_or_default()
}

/// Whether `page`, laid out as `layout`, is a scanned page: a picture of a page without its text,
/// and not a blank one.
pub fn is_scanned_page(page: &Page<'_>, layout: &PageLayout) -> bool {
    layout.is_scan()
        && render_page(page, CHECK_DPI, None, RenderContent::PAGE)
            .is_ok_and(|raster| has_print(&raster, &layout.text_boxes))
}

/// Whether there is something to read besides the page's own text: enough pixels well off the
/// paper's colour, away from the edges (where scanners leave shadows).
fn has_print(raster: &PageRaster, own_text: &[[f32; 4]]) -> bool {
    let (w, h) = (raster.width as usize, raster.height as usize);
    let at = |share: f32, side: usize| ((share * side as f32) as usize).min(side);
    let mut covered = vec![false; w * h];
    for b in own_text {
        for y in at(b[1], h)..at(b[3] + 0.005, h) {
            covered[y * w + at(b[0], w)..y * w + at(b[2] + 0.005, w)].fill(true);
        }
    }
    let inner = || {
        (at(EDGE_BAND, h)..at(1.0 - EDGE_BAND, h))
            .flat_map(|y| (at(EDGE_BAND, w)..at(1.0 - EDGE_BAND, w)).map(move |x| y * w + x))
            .filter(|&i| !covered[i])
            .map(|i| {
                let px = &raster.rgba[i * 4..i * 4 + 3];
                ((299 * u32::from(px[0]) + 587 * u32::from(px[1]) + 114 * u32::from(px[2])) / 1000) as u8
            })
    };
    let mut histogram = [0u32; 256];
    for luma in inner() {
        histogram[usize::from(luma)] += 1;
    }
    let total: u32 = histogram.iter().sum();
    let mut seen = 0;
    let paper = histogram
        .iter()
        .position(|&count| {
            seen += count;
            seen * 2 >= total
        })
        .unwrap_or(255);
    let print: u32 = histogram
        .iter()
        .enumerate()
        .filter(|(luma, _)| luma.abs_diff(paper) > 40)
        .map(|(_, &count)| count)
        .sum();
    // One pixel in a thousand: dust stays below it, a line of print does not.
    print > total / 1000
}

/// The pages of `pdf` that are scanned pages.
pub fn scanned_pages(pdf: &Pdf) -> Vec<usize> {
    let cache = InterpreterCache::new();
    pdf.pages()
        .iter()
        .enumerate()
        .filter(|(_, page)| {
            catch_unwind(AssertUnwindSafe(|| is_scanned_page(page, &page_layout(page, &cache))))
                .unwrap_or(false)
        })
        .map(|(index, _)| index)
        .collect()
}

/// A PDF opened for recognition: without any text layer Zinc put on it before, so that such a
/// page is read afresh and the new layer replaces the old one whole.
pub struct Recognisable {
    pub pdf: Pdf,
    /// The file as opened.
    pub bytes: Arc<Vec<u8>>,
}

pub fn open_for_recognition(bytes: &Arc<Vec<u8>>, password: Option<&str>) -> CoreResult<Recognisable> {
    let bytes = match zn_pdf_annot::without_ocr_layers(bytes, password) {
        Ok(Some(stripped)) => Arc::new(stripped),
        _ => Arc::clone(bytes),
    };
    let opened = Arc::clone(&bytes);
    let password = password.unwrap_or("");
    match catch_unwind(AssertUnwindSafe(|| Pdf::new_with_password(opened, password))) {
        Ok(Ok(pdf)) => Ok(Recognisable { pdf, bytes }),
        Ok(Err(e)) => Err(CoreError::InvalidInput(format!("failed to open PDF: {e:?}"))),
        Err(_) => Err(CoreError::InvalidInput("PDF parser panicked".into())),
    }
}

/// The text the file itself has on each page, for the search index. On the pages in `read`, which
/// were just recognised from `clean`, Zinc's earlier text layers do not count.
pub fn own_page_texts(
    file: &Arc<Vec<u8>>,
    clean: &Arc<Vec<u8>>,
    password: Option<&str>,
    read: &[usize],
) -> CoreResult<Vec<String>> {
    let texts = |bytes: &[u8]| -> CoreResult<Vec<String>> {
        let options = PdfExtractOptions {
            password: password.map(str::to_owned),
            page_range: None,
            dehyphenate: true,
            skip_artifacts: false,
        };
        Ok(extract_structured_pages(bytes, &options)?.into_iter().map(|page| page.text).collect())
    };
    let mut pages = texts(file)?;
    if !Arc::ptr_eq(file, clean) {
        let mut without = texts(clean)?;
        for &index in read {
            if let (Some(page), Some(text)) = (pages.get_mut(index), without.get_mut(index)) {
                *page = std::mem::take(text);
            }
        }
    }
    Ok(pages)
}

/// What recognising one page found that the page did not have.
#[derive(Debug, Clone)]
pub struct RecognisedPage {
    pub page_index: usize,
    /// Words in reading order, without those the page already has as text.
    pub words: Vec<OcrWord>,
    pub text: String,
    pub backend_used: String,
    pub skew_degrees: f32,
    /// The invisible text layer for the words, `None` when there are none.
    pub layer: Option<OcrPageLayerSpec>,
}

/// Draw page `page_index` of `pdf`, run `recognise` on it, and drop the words that lie over the
/// page's own text (a download stamp must not be read a second time).
pub fn recognise_page(
    pdf: &Pdf,
    page_index: usize,
    dpi: f32,
    options: &OcrOptions,
    recognise: impl Fn(OcrImageRef<'_>, &OcrOptions) -> CoreResult<OcrPageResult>,
) -> CoreResult<RecognisedPage> {
    let pages = pdf.pages();
    let page = pages.get(page_index).ok_or_else(|| {
        CoreError::InvalidInput(format!("page {} out of range (1..={})", page_index + 1, pages.len()))
    })?;
    let raster = render_page(page, dpi, None, RenderContent::PAGE)?;
    let result = recognise(
        OcrImageRef {
            data: &raster.rgba,
            width: raster.width,
            height: raster.height,
            format: RasterPixelFormat::Rgba8,
            dpi: raster.dpi,
        },
        options,
    )?;

    let own_text = layout_of(page).text_boxes;
    let mut words = result.words;
    let found = words.len();
    words.retain(|word| !lies_over(word.norm_rect, &own_text));
    let text = if words.len() == found {
        result.text
    } else {
        format_reading_text(&words, raster.height)
    };
    let layer = (!words.is_empty()).then(|| {
        let layer = build_type3_ocr_layer(
            f64::from(raster.width_pt),
            f64::from(raster.height_pt),
            raster.width,
            raster.height,
            &words,
        );
        OcrPageLayerSpec {
            page_index,
            fonts: layer
                .fonts
                .into_iter()
                .map(|font| OcrFontSpec {
                    resource_name: font.resource_name,
                    glyph_count: font.glyph_count,
                    to_unicode_cmap: font.to_unicode_cmap,
                })
                .collect(),
            content_stream: layer.content_stream,
        }
    });
    Ok(RecognisedPage {
        page_index,
        words,
        text,
        backend_used: result.backend_used,
        skew_degrees: result.skew_degrees,
        layer,
    })
}

/// Whether at least a third of the word `[x, y, w, h]` is under the `[left, top, right, bottom]`
/// boxes of the page's own characters.
fn lies_over(word: [f32; 4], own_text: &[[f32; 4]]) -> bool {
    let [x, y, w, h] = word;
    let covered: f32 = own_text
        .iter()
        .map(|b| (b[2].min(x + w) - b[0].max(x)).max(0.0) * (b[3].min(y + h) - b[1].max(y)).max(0.0))
        .sum();
    covered * 3.0 >= w * h && covered > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(mark: impl Fn(u32, u32) -> bool) -> PageRaster {
        let (width, height) = (340, 440);
        let rgba = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| if mark(x, y) { [20, 20, 20, 255] } else { [235, 232, 220, 255] })
            .collect();
        PageRaster { width, height, rgba, dpi: CHECK_DPI, width_pt: 612.0, height_pt: 792.0 }
    }

    #[test]
    fn a_blank_scan_has_no_print_whatever_its_edges_and_dust() {
        assert!(!has_print(&raster(|_, _| false), &[]));
        // The dark strip a scanner leaves along an edge, and a few specks.
        assert!(!has_print(&raster(|x, y| x < 12 || (x % 97 == 0 && y % 89 == 0)), &[]));
        // A line of print.
        assert!(has_print(&raster(|x, y| (200..205).contains(&y) && (60..280).contains(&x) && x % 3 != 0), &[]));
    }

    #[test]
    fn the_stamp_alone_is_not_print() {
        let stamped = raster(|x, y| (60..64).contains(&y) && (50..300).contains(&x));
        assert!(has_print(&stamped, &[]));
        assert!(!has_print(&stamped, &[[0.1, 0.12, 0.9, 0.16]]));
    }

    #[test]
    fn words_over_the_pages_own_text_are_left_out() {
        let own = [[0.10, 0.95, 0.15, 0.97], [0.15, 0.95, 0.20, 0.97]];
        assert!(lies_over([0.10, 0.949, 0.10, 0.022], &own));
        assert!(!lies_over([0.10, 0.50, 0.10, 0.022], &own));
        // Mostly beside it.
        assert!(!lies_over([0.18, 0.95, 0.20, 0.02], &own));
        assert!(!lies_over([0.10, 0.95, 0.0, 0.0], &own));
    }
}
