//! The DjVu side of the plugin, with plain types so it builds and tests natively (`cargo test`), without the
//! component bindings. `lib.rs` maps these types to the `document-format` records.
//!
//! Geometry: a DjVu page is `width x height` pixels at `dpi`, and its INFO chunk may rotate it. Zinc wants the page
//! as shown (after that rotation), sizes in points, and boxes as fractions of the shown page from its top-left
//! corner. Text zones from djvu-rs are already top-left; map areas (links) are bottom-left, as in the file.

use djvu_rs::djvu_render::{RenderOptions, render_pixmap};
use djvu_rs::text::{Rect as TopLeftRect, TextZone, TextZoneKind};
use djvu_rs::{DjVuBookmark, DjVuDocument, Rotation};

/// Points per inch.
const PT_PER_INCH: f32 = 72.0;
/// Resolution assumed when the INFO chunk says 0 (or nonsense).
const FALLBACK_DPI: u16 = 300;
/// Largest render the plugin makes, whatever it is asked (the host asks for at most 16 megapixels).
const MAX_RENDER_PIXELS: u64 = 40 * 1024 * 1024;
/// Deepest outline level kept.
const MAX_OUTLINE_DEPTH: u32 = 16;
/// Most outline rows kept.
const MAX_OUTLINE_ITEMS: usize = 5_000;

/// Why a call failed, mapped to the WIT `error` cases in `lib.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The bytes are not a DjVu file this plugin can read, or an argument is out of range.
    Invalid(String),
    /// A DjVu variant the plugin does not read (an indirect document split over several files).
    Unsupported(String),
    /// The file is DjVu but this page could not be decoded.
    Decode(String),
}

/// A page's geometry.
#[derive(Debug, Clone, Copy)]
struct Geom {
    /// Size in pixels before the INFO rotation.
    native_w: u32,
    native_h: u32,
    dpi: u16,
    rotation: Rotation,
}

impl Geom {
    fn quarter_turn(&self) -> bool {
        matches!(self.rotation, Rotation::Cw90 | Rotation::Ccw90)
    }
    /// Size in pixels as shown.
    fn shown_px(&self) -> (u32, u32) {
        if self.quarter_turn() {
            (self.native_h, self.native_w)
        } else {
            (self.native_w, self.native_h)
        }
    }
    /// Size in points as shown.
    fn shown_pt(&self) -> (f32, f32) {
        let (w, h) = self.shown_px();
        let dpi = f32::from(self.dpi);
        (w as f32 * PT_PER_INCH / dpi, h as f32 * PT_PER_INCH / dpi)
    }
    /// A top-left pixel rectangle on the unrotated page, as a fraction box on the shown page.
    fn frac(&self, r: &TopLeftRect) -> Frac {
        let rotated = r.rotate(self.native_w, self.native_h, self.rotation);
        let (sw, sh) = self.shown_px();
        Frac::new(rotated.x as f32, rotated.y as f32, rotated.width as f32, rotated.height as f32, sw as f32, sh as f32)
    }
}

/// A box in fractions of the shown page, from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frac {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Frac {
    fn new(x: f32, y: f32, w: f32, h: f32, page_w: f32, page_h: f32) -> Self {
        let pw = page_w.max(1.0);
        let ph = page_h.max(1.0);
        let x0 = (x / pw).clamp(0.0, 1.0);
        let y0 = (y / ph).clamp(0.0, 1.0);
        let x1 = ((x + w) / pw).clamp(x0, 1.0);
        let y1 = ((y + h) / ph).clamp(y0, 1.0);
        Self { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
    }
    fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

/// One word of a page's text layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub frac: Frac,
    pub line: u32,
}

/// One outline row.
#[derive(Debug, Clone, PartialEq)]
pub struct OutlineRow {
    pub title: String,
    pub level: u32,
    pub page: u32,
}

/// Where a link goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Uri(String),
    Page(u32),
}

/// A link area.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLink {
    pub frac: Frac,
    pub target: Target,
}

/// An open DjVu document.
pub struct Doc {
    doc: DjVuDocument,
    pages: Vec<Geom>,
    names: PageNames,
    title: Option<String>,
}

impl Doc {
    /// Parse a whole DjVu file (single page or bundled multi-page).
    pub fn open(bytes: &[u8]) -> Result<Self, Failure> {
        if bytes.len() < 16 || &bytes[..8] != b"AT&TFORM" {
            return Err(Failure::Invalid("this is not a DjVu file".into()));
        }
        let doc = DjVuDocument::parse(bytes).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("resolver") || msg.contains("indirect") || msg.contains("INCL") {
                Failure::Unsupported(
                    "this DjVu document is split over several files; open a bundled copy instead".into(),
                )
            } else {
                Failure::Invalid(format!("cannot read this DjVu file: {msg}"))
            }
        })?;
        let count = doc.page_count();
        if count == 0 {
            return Err(Failure::Invalid("this DjVu file has no pages".into()));
        }
        let mut pages = Vec::with_capacity(count);
        for i in 0..count {
            // A page whose header cannot be read still gets a slot (US Letter at 300 dpi), so page numbers stay
            // right; it renders as an error.
            let geom = match doc.page(i) {
                Ok(p) => Geom {
                    native_w: u32::from(p.width()).max(1),
                    native_h: u32::from(p.height()).max(1),
                    dpi: if (25..=6000).contains(&p.dpi()) { p.dpi() } else { FALLBACK_DPI },
                    rotation: p.rotation(),
                },
                Err(_) => Geom { native_w: 2550, native_h: 3300, dpi: FALLBACK_DPI, rotation: Rotation::None },
            };
            pages.push(geom);
        }
        let names = PageNames::from_document(&doc);
        let title = doc
            .metadata()
            .ok()
            .flatten()
            .and_then(|m| m.title)
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        Ok(Self { doc, pages, names, title })
    }

    /// Number of pages.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Size in points of every page, as shown.
    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        self.pages.iter().map(Geom::shown_pt).collect()
    }

    /// The title in the file's metadata, if any.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn geom(&self, page: u32) -> Result<Geom, Failure> {
        self.pages
            .get(page as usize)
            .copied()
            .ok_or_else(|| Failure::Invalid(format!("page {page} is past the end ({} pages)", self.pages.len())))
    }

    /// Render `page` as shown to exactly `width` x `height` RGBA pixels.
    pub fn render(&self, page: u32, width: u32, height: u32) -> Result<Vec<u8>, Failure> {
        let geom = self.geom(page)?;
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS {
            return Err(Failure::Invalid(format!("cannot render {width} x {height} pixels")));
        }
        let p = self.doc.page(page as usize).map_err(|e| Failure::Decode(e.to_string()))?;
        // djvu-rs takes the size before the page's own rotation and returns the page rotated.
        let (native_w, native_h) = if geom.quarter_turn() { (height, width) } else { (width, height) };
        // Shrinking a scan: composite at twice the size and average each 2x2 block (djvu-rs `aa`), which keeps
        // thin strokes of text instead of dropping them. Enlarging: composite at the size asked and smooth the
        // edges of the text mask.
        let shrinking = native_w < geom.native_w && native_h < geom.native_h;
        let opts = if shrinking {
            RenderOptions::new(native_w * 2, native_h * 2).with_aa(true)
        } else {
            RenderOptions::new(native_w, native_h).with_mask_aa(true)
        }
        .with_permissive(true);
        let pixmap = render_pixmap(p, &opts).map_err(|e| Failure::Decode(e.to_string()))?;
        if pixmap.width == width && pixmap.height == height && pixmap.data.len() == (width * height * 4) as usize {
            return Ok(pixmap.data);
        }
        Ok(resize_nearest(&pixmap.data, pixmap.width, pixmap.height, width, height))
    }

    /// The words of `page`, in reading order, with their line numbers.
    pub fn words(&self, page: u32) -> Result<Vec<Word>, Failure> {
        let geom = self.geom(page)?;
        let p = self.doc.page(page as usize).map_err(|e| Failure::Decode(e.to_string()))?;
        let Some(layer) = p.text_layer().map_err(|e| Failure::Decode(e.to_string()))? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut lines = LineCounter::default();
        for zone in &layer.zones {
            collect_words(zone, &geom, &mut lines, &mut out);
        }
        Ok(out)
    }

    /// The outline (NAVM bookmarks), flattened in reading order.
    pub fn outline(&self) -> Vec<OutlineRow> {
        let mut out = Vec::new();
        for b in self.doc.bookmarks() {
            self.walk_bookmark(b, 0, &mut out);
        }
        out
    }

    fn walk_bookmark(&self, b: &DjVuBookmark, level: u32, out: &mut Vec<OutlineRow>) {
        if level > MAX_OUTLINE_DEPTH || out.len() >= MAX_OUTLINE_ITEMS {
            return;
        }
        let title = clean_text(&b.title);
        // A bookmark that points outside the document (or nowhere) keeps its place but opens nothing: point it at
        // the page of the row before it, as viewers do.
        let page = self
            .names
            .resolve(&b.url, None)
            .filter(|&p| p < self.pages.len())
            .map(|p| p as u32)
            .or_else(|| out.last().map(|r| r.page))
            .unwrap_or(0);
        if !title.is_empty() {
            out.push(OutlineRow { title, level, page });
        }
        for c in &b.children {
            self.walk_bookmark(c, level + 1, out);
        }
    }

    /// The links on `page`.
    pub fn links(&self, page: u32) -> Result<Vec<PageLink>, Failure> {
        let geom = self.geom(page)?;
        let p = self.doc.page(page as usize).map_err(|e| Failure::Decode(e.to_string()))?;
        // A broken annotation chunk only loses the links.
        let areas = p.hyperlinks().unwrap_or_default();
        let mut out = Vec::new();
        for area in areas {
            let url = area.url.trim();
            if url.is_empty() {
                continue;
            }
            let Some(native) = bottom_left_bounds(&area.shape) else { continue };
            // Map areas are bottom-left; flip to top-left on the unrotated page, then rotate as shown.
            let top_left = TopLeftRect {
                x: native.0.min(geom.native_w),
                y: geom.native_h.saturating_sub(native.1.saturating_add(native.3)),
                width: native.2,
                height: native.3,
            };
            let frac = geom.frac(&top_left);
            if frac.is_empty() {
                continue;
            }
            let target = if url.starts_with('#') {
                match self.names.resolve(url, Some(page as usize)) {
                    Some(p) if p < self.pages.len() => Target::Page(p as u32),
                    _ => continue,
                }
            } else {
                Target::Uri(url.to_owned())
            };
            out.push(PageLink { frac, target });
        }
        Ok(out)
    }
}

/// Bounding box `(x, y, width, height)` of a map area shape, bottom-left origin. Lines have no area.
fn bottom_left_bounds(shape: &djvu_rs::annotation::Shape) -> Option<(u32, u32, u32, u32)> {
    use djvu_rs::annotation::Shape;
    match shape {
        Shape::Rect(r) | Shape::Oval(r) | Shape::Text(r) => Some((r.x, r.y, r.width, r.height)),
        Shape::Poly(points) if !points.is_empty() => {
            let x0 = points.iter().map(|p| p.0).min()?;
            let x1 = points.iter().map(|p| p.0).max()?;
            let y0 = points.iter().map(|p| p.1).min()?;
            let y1 = points.iter().map(|p| p.1).max()?;
            Some((x0, y0, x1 - x0, y1 - y0))
        }
        _ => None,
    }
}

/// Numbers lines: one per `Line` zone, or, in a text layer that has words but no lines, a new line whenever a word
/// starts left of the previous one or below it.
#[derive(Default)]
struct LineCounter {
    next: u32,
    current: Option<u32>,
    last_word: Option<Frac>,
}

impl LineCounter {
    fn start_line(&mut self) {
        self.current = Some(self.next);
        self.next += 1;
        self.last_word = None;
    }
    fn end_line(&mut self) {
        self.current = None;
    }
    fn line_for(&mut self, w: Frac) -> u32 {
        if let Some(line) = self.current {
            self.last_word = Some(w);
            return line;
        }
        let new_line = match self.last_word {
            None => true,
            Some(prev) => {
                let prev_mid = prev.y + prev.height / 2.0;
                let mid = w.y + w.height / 2.0;
                (mid - prev_mid).abs() > prev.height.max(w.height) * 0.5 || w.x + 1e-4 < prev.x
            }
        };
        if new_line || self.next == 0 {
            self.next += 1;
        }
        self.last_word = Some(w);
        self.next - 1
    }
}

fn collect_words(zone: &TextZone, geom: &Geom, lines: &mut LineCounter, out: &mut Vec<Word>) {
    match zone.kind {
        TextZoneKind::Word | TextZoneKind::Character => {
            let text = clean_text(&zone.text);
            if text.is_empty() {
                return;
            }
            let frac = geom.frac(&zone.rect);
            if frac.is_empty() {
                return;
            }
            let line = lines.line_for(frac);
            out.push(Word { text, frac, line });
        }
        TextZoneKind::Line => {
            lines.start_line();
            if zone.children.is_empty() {
                // A line with no word zones: split its text on spaces and share the box out by length.
                split_line(zone, geom, lines, out);
            } else {
                for c in &zone.children {
                    collect_words(c, geom, lines, out);
                }
            }
            lines.end_line();
        }
        _ => {
            for c in &zone.children {
                collect_words(c, geom, lines, out);
            }
        }
    }
}

fn split_line(zone: &TextZone, geom: &Geom, lines: &mut LineCounter, out: &mut Vec<Word>) {
    let text = clean_text(&zone.text);
    let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    let total: usize = words.iter().map(|w| w.chars().count() + 1).sum();
    if words.is_empty() || total == 0 {
        return;
    }
    let mut offset = 0usize;
    for w in words {
        let n = w.chars().count();
        let x = zone.rect.x + (zone.rect.width as u64 * offset as u64 / total as u64) as u32;
        let width = (zone.rect.width as u64 * n as u64 / total as u64).max(1) as u32;
        let r = TopLeftRect { x, y: zone.rect.y, width, height: zone.rect.height };
        let frac = geom.frac(&r);
        if !frac.is_empty() {
            let line = lines.line_for(frac);
            out.push(Word { text: w.to_owned(), frac, line });
        }
        offset += n + 1;
    }
}

/// Text as shown: DjVu separators (NUL, VT, GS, US, LF) and runs of whitespace become one space, ends trimmed.
fn clean_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for ch in s.chars() {
        if ch.is_whitespace() || ch.is_control() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Nearest-neighbour resize, used only if djvu-rs returns a size off by a pixel.
fn resize_nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![255u8; (dw as usize) * (dh as usize) * 4];
    if sw == 0 || sh == 0 || src.len() < (sw as usize) * (sh as usize) * 4 {
        return out;
    }
    for y in 0..dh {
        let sy = ((u64::from(y) * u64::from(sh)) / u64::from(dh)).min(u64::from(sh - 1)) as usize;
        for x in 0..dw {
            let sx = ((u64::from(x) * u64::from(sw)) / u64::from(dw)).min(u64::from(sw - 1)) as usize;
            let s = (sy * sw as usize + sx) * 4;
            let d = (y as usize * dw as usize + x as usize) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

/// The names a `#name` link can refer to a page by: its component id or its title in the DIRM directory (scanned
/// books often title pages with the printed page number), or a page number. Same order as the djview viewer.
#[derive(Debug, Default)]
struct PageNames {
    ids: Vec<String>,
    titles: Vec<String>,
}

impl PageNames {
    fn from_document(doc: &DjVuDocument) -> Self {
        let (ids, titles) = doc
            .component_directory()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.kind == 'P')
            .map(|e| (e.id, e.title))
            .unzip();
        Self { ids, titles }
    }

    /// Resolve an internal link to a page index. `from` is the page the link is on: `#+N` and `#-N` count from
    /// it (from the start when there is no page, as for bookmarks).
    fn resolve(&self, url: &str, from: Option<usize>) -> Option<usize> {
        let name = url.trim().strip_prefix('#')?;
        if name.is_empty() {
            return None;
        }
        if let Some(i) = self.ids.iter().position(|id| id == name) {
            return Some(i);
        }
        let relative = name.len() > 1 && name.starts_with(['+', '-']) && name[1..].bytes().all(|b| b.is_ascii_digit());
        if relative {
            let n: i64 = name[1..].parse().ok()?;
            let base = from.map_or(0, |p| p as i64);
            let target = if name.starts_with('+') { base + n } else { base - n };
            return (target >= 0).then_some(target as usize);
        }
        if let Some(i) = self.titles.iter().position(|t| t == name) {
            return Some(i);
        }
        if let Some(rest) = name.strip_prefix("page") {
            let digits = rest.strip_prefix('=').or_else(|| rest.strip_prefix('_')).unwrap_or(rest).trim();
            if let Ok(n) = digits.parse::<usize>() {
                return Some(n.saturating_sub(1));
            }
        }
        if let Ok(n) = name.trim().parse::<usize>() {
            return Some(n.saturating_sub(1));
        }
        if name.contains(' ') {
            return self.resolve(&url.replace(' ', ""), from);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_djvu_bytes() {
        assert!(matches!(Doc::open(b"%PDF-1.7 not a djvu file"), Err(Failure::Invalid(_))));
        assert!(matches!(Doc::open(b"AT&TFORM\0\0\0\x04DJVU"), Err(Failure::Invalid(_))));
    }

    #[test]
    fn cleans_separators_and_spaces() {
        assert_eq!(clean_text("  Hello\u{1f}\n world\u{0b} "), "Hello world");
        assert_eq!(clean_text("\u{0}"), "");
    }

    #[test]
    fn resolves_internal_links_like_djview() {
        let names = PageNames {
            ids: vec!["p0001.djvu".into(), "p0002.djvu".into(), "p0003.djvu".into()],
            titles: vec!["i".into(), "1".into(), "2".into()],
        };
        assert_eq!(names.resolve("#p0002.djvu", None), Some(1));
        assert_eq!(names.resolve("#2", None), Some(2), "a title wins over a page number");
        assert_eq!(names.resolve("#+1", Some(1)), Some(2));
        assert_eq!(names.resolve("#-1", Some(1)), Some(0));
        assert_eq!(names.resolve("#-5", Some(1)), None);
        assert_eq!(names.resolve("#page=3", None), Some(2));
        assert_eq!(names.resolve("https://example.org", None), None);
        assert_eq!(names.resolve("#", None), None);
    }

    #[test]
    fn rotates_boxes_to_the_shown_page() {
        let g = Geom { native_w: 100, native_h: 200, dpi: 100, rotation: Rotation::None };
        let f = g.frac(&TopLeftRect { x: 10, y: 20, width: 30, height: 40 });
        let near = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert!(near(f.x, 0.1) && near(f.y, 0.1) && near(f.width, 0.3) && near(f.height, 0.2), "{f:?}");
        assert_eq!(g.shown_pt(), (72.0, 144.0));
        let r = Geom { rotation: Rotation::Cw90, ..g };
        assert_eq!(r.shown_px(), (200, 100));
        let f = r.frac(&TopLeftRect { x: 0, y: 0, width: 10, height: 10 });
        // The top-left corner of the scan ends up at the top right after a clockwise quarter turn.
        assert!((f.x - 0.95).abs() < 1e-6 && f.y == 0.0);
    }

    #[test]
    fn numbers_lines_without_line_zones() {
        let mut c = LineCounter::default();
        let w = |x: f32, y: f32| Frac { x, y, width: 0.1, height: 0.02 };
        assert_eq!(c.line_for(w(0.1, 0.1)), 0);
        assert_eq!(c.line_for(w(0.3, 0.1)), 0);
        assert_eq!(c.line_for(w(0.1, 0.13)), 1);
        c.start_line();
        assert_eq!(c.line_for(w(0.5, 0.5)), 2);
        assert_eq!(c.line_for(w(0.1, 0.9)), 2);
    }

    #[test]
    fn nearest_resize_keeps_size() {
        let src = vec![0u8; 3 * 2 * 4];
        assert_eq!(resize_nearest(&src, 3, 2, 4, 4).len(), 64);
    }
}
