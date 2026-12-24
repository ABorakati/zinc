//! Which pages of a PDF are pictures of text without the text: scanned pages.
//!
//! A page is judged by what it draws and where, not by how many characters it has. A scan with a
//! download stamp has plenty of characters, all of them along an edge. A slide with a background
//! picture has few, in the middle.

use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, RenderContent, SoftMask, TransformExt, interpret_page,
};
use hayro_interpret::hayro_cmap::BfString;
use hayro_syntax::page::Page;
use kurbo::{Affine, BezPath, Point, Rect, Shape};

/// Picture coverage is measured on a grid of this many cells each way.
const GRID: usize = 64;
/// Width of the band along each edge where download stamps, running footers and page numbers sit,
/// as a share of the page.
pub const EDGE_BAND: f32 = 0.08;
/// A picture over at least this share of the page covers most of it.
const MOSTLY: f32 = 0.5;
/// A picture over at least this share of the page is the page itself, margins and all.
const WHOLE_PAGE: f32 = 0.85;
/// Text over less than this share of the page is a mark on it, not its content.
const TINY_TEXT: f32 = 0.01;
/// Text over at least this share of the page is a body of text, such as an earlier text layer.
const BODY_TEXT: f32 = 0.08;

/// What one page draws, as far as telling a scanned page from any other needs it. Boxes are
/// `[left, top, right, bottom]` as shares of the page as displayed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageLayout {
    /// Share of the page under pictures.
    pub picture_cover: f32,
    /// Share of the page under the page's own characters.
    pub text_cover: f32,
    /// Characters the page draws itself, spaces aside.
    pub chars: usize,
    /// Those of them away from the edges.
    pub inner_chars: usize,
    /// One box for each of the characters.
    pub text_boxes: Vec<[f32; 4]>,
}

impl PageLayout {
    /// A picture of a page without that page's text. A blank picture passes too: only its pixels
    /// can tell.
    pub fn is_scan(&self) -> bool {
        // All the page's own text lies along an edge (or there is none), give or take a stray
        // character.
        let only_edge_text = self.inner_chars.saturating_mul(50) <= self.chars;
        (self.picture_cover >= MOSTLY && only_edge_text)
            || (self.picture_cover >= WHOLE_PAGE && self.text_cover < TINY_TEXT)
    }

    /// Mostly a picture, without a body of text over it: worth reading when the user asks.
    pub fn is_mostly_picture(&self) -> bool {
        self.picture_cover >= MOSTLY && self.text_cover < BODY_TEXT
    }
}

/// Interpret `page` (its content, not its annotations) without drawing it.
pub fn page_layout<'a>(page: &Page<'a>, cache: &InterpreterCache<'a>) -> PageLayout {
    let (width, height) = page.render_dimensions();
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return PageLayout::default();
    }
    let settings = InterpreterSettings {
        render_content: RenderContent::PAGE,
        ..InterpreterSettings::default()
    };
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        cache,
        page.xref(),
        settings,
    );
    let mut device = LayoutDevice {
        width: f64::from(width),
        height: f64::from(height),
        clips: Vec::new(),
        picture: [0; GRID],
        text_area: 0.0,
        layout: PageLayout::default(),
    };
    interpret_page(page, &mut context, &mut device);

    let cells: u32 = device.picture.iter().map(|row| row.count_ones()).sum();
    let mut layout = device.layout;
    layout.picture_cover = cells as f32 / (GRID * GRID) as f32;
    layout.text_cover = device.text_area.min(1.0);
    layout
}

struct LayoutDevice {
    width: f64,
    height: f64,
    clips: Vec<Rect>,
    /// One bit for each cell whose middle a picture covers.
    picture: [u64; GRID],
    text_area: f32,
    layout: PageLayout,
}

/// The first and one past the last grid cell whose middle lies in `from..to` (shares of a side).
fn cells(from: f64, to: f64) -> (usize, usize) {
    let edge = |share: f64| (share * GRID as f64 - 0.5).ceil().clamp(0.0, GRID as f64) as usize;
    (edge(from), edge(to))
}

impl LayoutDevice {
    fn add_picture(&mut self, bounds: Rect) {
        let bounds = self.clips.last().map_or(bounds, |clip| clip.intersect(bounds));
        if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let (left, right) = cells(bounds.x0 / self.width, bounds.x1 / self.width);
        let (top, bottom) = cells(bounds.y0 / self.height, bounds.y1 / self.height);
        if left >= right {
            return;
        }
        let mask = (u64::MAX >> (GRID - (right - left))) << left;
        for row in &mut self.picture[top.min(bottom)..bottom] {
            *row |= mask;
        }
    }

    fn add_glyph(&mut self, glyph: &Glyph<'_>, transform: Affine) {
        let blank = match glyph.as_unicode() {
            Some(BfString::Char(c)) => c.is_whitespace() || c == '\0',
            Some(BfString::String(s)) => s.chars().all(|c| c.is_whitespace() || c == '\0'),
            // No known character, but something is drawn there.
            None => false,
        };
        if blank {
            return;
        }
        // In glyph units, 1000 to the em.
        let advance = match glyph {
            Glyph::Outline(outline) => outline.advance_width().filter(|a| *a > 0.0).map(f64::from),
            Glyph::Type3(_) => None,
        }
        .unwrap_or(500.0);
        let corners = [(0.0, -200.0), (advance, -200.0), (advance, 800.0), (0.0, 800.0)]
            .map(|(x, y)| transform * Point::new(x, y));
        let bounds = Rect::from_points(corners[0], corners[2])
            .union_pt(corners[1])
            .union_pt(corners[3]);
        let share = |v: f64, side: f64| (v / side).clamp(0.0, 1.0) as f32;
        let b = [
            share(bounds.x0, self.width),
            share(bounds.y0, self.height),
            share(bounds.x1, self.width),
            share(bounds.y1, self.height),
        ];
        // Off the page, or not a number.
        if !(b[2] > b[0] && b[3] > b[1]) {
            return;
        }
        let inner = EDGE_BAND..=1.0 - EDGE_BAND;
        self.layout.chars += 1;
        if inner.contains(&((b[0] + b[2]) * 0.5)) && inner.contains(&((b[1] + b[3]) * 0.5)) {
            self.layout.inner_chars += 1;
        }
        self.text_area += (b[2] - b[0]) * (b[3] - b[1]);
        self.layout.text_boxes.push(b);
    }
}

impl<'a> Device<'a> for LayoutDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}

    fn push_clip_path(&mut self, clip: &ClipPath) {
        let bounds = clip.path.bounding_box();
        let inside = self.clips.last().map_or(bounds, |c| c.intersect(bounds));
        self.clips.push(inside);
    }

    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            self.add_glyph(glyph, props.transform * glyph.transform());
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| props.transform * Point::new(x, y));
        self.add_picture(
            Rect::from_points(corners[0], corners[2])
                .union_pt(corners[1])
                .union_pt(corners[3]),
        );
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro_syntax::Pdf;

    const W: f32 = 612.0;
    const H: f32 = 792.0;

    /// A one-page letter PDF drawing `content`, with a one-pixel grey picture as `/Im` and
    /// Helvetica as `/F`.
    fn page(content: &str) -> PageLayout {
        let objects: [Vec<u8>; 6] = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /Im 5 0 R >> /Font << /F 6 0 R >> >> >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
            b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x80\nendstream".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        let pdf = Pdf::new(out).expect("test PDF");
        page_layout(&pdf.pages()[0], &InterpreterCache::new())
    }

    /// The picture over `[x, y, w, h]`, in points from the bottom left.
    fn picture(x: f32, y: f32, w: f32, h: f32) -> String {
        format!("q {w} 0 0 {h} {x} {y} cm /Im Do Q\n")
    }

    fn text(x: f32, y: f32, size: f32, words: &str) -> String {
        format!("BT /F {size} Tf {x} {y} Td ({words}) Tj ET\n")
    }

    fn body_text(lines: usize) -> String {
        (0..lines)
            .map(|i| text(72.0, 700.0 - 14.0 * i as f32, 11.0, "The quick brown fox jumps over the lazy dog and runs on and on across"))
            .collect()
    }

    const STAMP: &str = "Downloaded from 129.67.1.2 on Mon, 4 Mar 2024 10:11:12 UTC. All use subject to the terms";

    #[test]
    fn a_picture_of_a_page_is_a_scan() {
        let layout = page(&picture(0.0, 0.0, W, H));
        assert!(layout.is_scan() && layout.is_mostly_picture(), "{layout:?}");
    }

    #[test]
    fn a_scan_stays_one_under_a_stamp_along_any_edge() {
        let foot = picture(0.0, 0.0, W, H) + &text(72.0, 20.0, 8.0, STAMP);
        let head = picture(0.0, 0.0, W, H) + &text(72.0, 772.0, 8.0, STAMP);
        // Run up the right-hand margin, as some publishers do.
        let side = picture(0.0, 0.0, W, H) + &format!("BT /F 7 Tf 0 1 -1 0 600 100 Tm ({STAMP}) Tj ET");
        // Margins around the picture, the stamp below it.
        let framed = picture(40.0, 60.0, 530.0, 690.0) + &text(72.0, 24.0, 8.0, STAMP) + &text(300.0, 40.0, 9.0, "17");
        for content in [foot, head, side, framed] {
            let layout = page(&content);
            assert!(layout.chars > 25 || layout.chars == 2, "the stamp is text: {layout:?}");
            assert!(layout.is_scan(), "{content}: {layout:?}");
        }
    }

    #[test]
    fn a_stamp_across_the_middle_of_a_scan_does_not_hide_it() {
        let layout = page(&(picture(0.0, 0.0, W, H) + &text(180.0, 400.0, 8.0, "Library copy, do not redistribute")));
        assert!(layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn strips_that_make_up_a_page_count_as_one_picture() {
        let strips: String = (0..24).map(|i| picture(0.0, i as f32 * 33.0, W, 33.0)).collect();
        let layout = page(&(strips + &text(72.0, 12.0, 8.0, STAMP)));
        assert!(layout.picture_cover > 0.95 && layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn a_page_with_a_large_figure_is_not_a_scan() {
        let layout = page(&(picture(56.0, 60.0, 500.0, 500.0) + &body_text(8)));
        assert!(!layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn a_full_page_figure_with_its_caption_is_not_a_scan() {
        let caption = text(72.0, 96.0, 9.0, "Figure 3. Survival of the two groups over five years of follow-up, by dose.")
            + &text(72.0, 84.0, 9.0, "Shaded bands give the 95% confidence intervals.");
        let layout = page(&(picture(54.0, 110.0, 504.0, 624.0) + &caption));
        assert!(!layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn a_slide_with_a_background_picture_is_not_a_scan() {
        let slide = picture(0.0, 0.0, W, H)
            + &text(60.0, 600.0, 32.0, "Why it matters")
            + &text(60.0, 520.0, 18.0, "Costs fall by a third")
            + &text(60.0, 490.0, 18.0, "Nothing else changes");
        let layout = page(&slide);
        assert!(!layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn a_cover_with_a_title_over_its_picture_is_not_a_scan() {
        let layout = page(&(picture(0.0, 0.0, W, H) + &text(90.0, 560.0, 44.0, "Marine Ecology") + &text(90.0, 500.0, 20.0, "Volume 12")));
        assert!(!layout.is_scan(), "{layout:?}");
    }

    #[test]
    fn a_scan_with_a_text_layer_is_not_one_again() {
        let layer: String = (0..40)
            .map(|i| format!("BT 3 Tr /F 11 Tf 72 {} Td (The quick brown fox jumps over the lazy dog and runs on and on across) Tj ET\n", 720 - 16 * i))
            .collect();
        let layout = page(&(picture(0.0, 0.0, W, H) + &layer));
        assert!(!layout.is_scan() && !layout.is_mostly_picture(), "{layout:?}");
    }

    #[test]
    fn text_pages_and_empty_pages_are_not_scans() {
        for content in [body_text(40), String::new(), picture(200.0, 300.0, 100.0, 100.0)] {
            let layout = page(&content);
            assert!(!layout.is_scan() && !layout.is_mostly_picture(), "{layout:?}");
        }
    }

    #[test]
    fn a_clipped_picture_covers_only_what_shows() {
        let layout = page("q 100 100 200 200 re W n 612 0 0 792 0 0 cm /Im Do Q");
        assert!(layout.picture_cover < 0.12, "{layout:?}");
    }
}
