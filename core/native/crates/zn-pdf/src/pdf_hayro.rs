//! Pure-Rust PDF text-layer extraction via `hayro-syntax` and `hayro-interpret`.
//!
//! Uses a custom `hayro_interpret::Device` that captures glyph runs without any
//! rasterization, discards occluded glyphs covered by subsequent opaque fills or
//! images (`cover()` 24pt spatial grid), groups glyphs into words with TeX
//! justified `even_word_gap()` and German `Sperrsatz` recovery, detects bold
//! text (font metadata, `2 Tr` faux-bold, and double-struck glyphs), tracks
//! tagged-PDF `/Artifact` and heading MCIDs, sorts lines/columns into reading
//! order, and cleans up line-break hyphens and whitespace. Works on native
//! targets and `wasm32-unknown-unknown`.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::pattern::Pattern;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, SoftMask, TransformExt, interpret_page,
};
use hayro_syntax::Pdf;
use hayro_syntax::page::{Page, Rotation};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use serde::{Deserialize, Serialize};

use zn_base::error::{CoreError, CoreResult};

use crate::structure::{
    MarkedContentState, PageStructure, finalize_page_headings, page_structure, typographic_headings,
};

/// Result of extracting text from a PDF document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PdfTextResult {
    pub text: String,
    pub total_pages: u32,
    pub indexed_pages: u32,
}

/// Result of extracting normalized text per page from a PDF document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfPagesResult {
    pub pages: Vec<String>,
    pub total_pages: u32,
    pub indexed_pages: u32,
}

/// Options controlling PDF text and structured page extraction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PdfExtractOptions {
    pub password: Option<String>,
    /// Inclusive 1-based `(start_page, end_page)`, or `None` for all pages.
    pub page_range: Option<(u32, u32)>,
    /// Join end-of-line hyphenated words (default `true` for FTS, configurable for page text).
    pub dehyphenate: bool,
    /// Filter out marked-content `/Artifact` headers/footers/watermarks when tagged (default `true`).
    pub skip_artifacts: bool,
}

impl Default for PdfExtractOptions {
    fn default() -> Self {
        Self {
            password: None,
            page_range: None,
            dehyphenate: true,
            skip_artifacts: true,
        }
    }
}

/// A word extracted from a PDF page with normalized display coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedWord {
    pub text: String,
    /// Top-left normalized `[0.0, 1.0]` bounding box `[x, y, w, h]` on the displayed (rotated) page.
    pub rect: [f32; 4],
    pub line: u32,
    pub bold: bool,
    pub vertical: bool,
}

/// Structured extraction result for a single PDF page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedPage {
    /// 1-based page number.
    pub page_number: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub rotation: u16,
    pub text: String,
    pub words: Vec<ExtractedWord>,
    /// Tagged-PDF `/H1..H6` / `/Title` or typographically detected section headings on this page.
    pub headings: Vec<String>,
}

/// Axis-aligned horizontal or vertical rule captured for `tables.rs`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawRule {
    pub(crate) at: f32,
    pub(crate) a: f32,
    pub(crate) b: f32,
    pub(crate) is_horizontal: bool,
}

/// Internal word box in display-space points, used by both `pdf_hayro` and `tables`.
#[derive(Clone, Debug)]
pub(crate) struct RawWord {
    pub(crate) text: String,
    pub(crate) x0: f32,
    pub(crate) y0: f32,
    pub(crate) x1: f32,
    pub(crate) y1: f32,
    pub(crate) line: u32,
    pub(crate) bold: bool,
    pub(crate) vertical: bool,
}

/// Glyph bounding box and styling metadata captured during page interpretation.
#[derive(Clone, Debug)]
struct GlyphBox {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    space: bool,
    vertical: bool,
    bold: bool,
    font: u128,
    adv: f32,
    run: u32,
    draw_seq: u32,
    covered: bool,
    mcid: Option<i32>,
}

impl GlyphBox {
    #[inline]
    fn cy(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }

    #[inline]
    fn h(&self) -> f32 {
        (self.y1 - self.y0).max(0.5)
    }
}

/// Subsequent opaque rectangle, path, or image recorded for occluded-glyph filtering.
struct Occluder {
    rect: Rect,
    path: Option<BezPath>,
    draw_seq: u32,
}

const UNITS_PER_EM: f64 = 1000.0;
const COVER_CELL: f64 = 24.0;
const COVER_THRESHOLD: f64 = 0.80;
const OPAQUE_ALPHA_MIN: f32 = 0.95;
const MAX_OCCLUDERS: usize = 20_000;
const MAX_RULES: usize = 20_000;
const THIN_RULE_MAX: f64 = 3.0;
const MIN_RULE_LEN: f64 = 4.0;
const MAX_NON_RECT_ELS: usize = 64;

const BOLD_NAME_TOKENS: [&str; 5] = ["bold", "black", "heavy", "semibold", "demibold"];

fn is_bold_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    BOLD_NAME_TOKENS.iter().any(|tok| lower.contains(tok))
}

fn is_axis_aligned_rect(els: &[PathEl]) -> bool {
    if els.len() > 6 {
        return false;
    }
    let mut pts = Vec::with_capacity(5);
    for el in els {
        match *el {
            PathEl::MoveTo(p) | PathEl::LineTo(p) => pts.push(p),
            PathEl::ClosePath => {
                if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
                    if first != last {
                        pts.push(first);
                    }
                }
            }
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => return false,
        }
    }
    (4..=5).contains(&pts.len())
        && pts
            .windows(2)
            .all(|w| (w[0].y - w[1].y).abs() < 0.3 || (w[0].x - w[1].x).abs() < 0.3)
}

struct TextCollector {
    glyphs: Vec<GlyphBox>,
    occluders: Vec<Occluder>,
    rules: Vec<RawRule>,
    clips: Vec<Rect>,
    transparent_groups: Vec<bool>,
    marked: MarkedContentState,
    run: u32,
    draw_seq: u32,
    skip_artifacts: bool,
    collect_rules: bool,
}

impl TextCollector {
    fn new(skip_artifacts: bool, collect_rules: bool) -> Self {
        Self {
            glyphs: Vec::new(),
            occluders: Vec::new(),
            rules: Vec::new(),
            clips: Vec::new(),
            transparent_groups: Vec::new(),
            marked: MarkedContentState::default(),
            run: 0,
            draw_seq: 0,
            skip_artifacts,
            collect_rules,
        }
    }

    fn is_opaque_paint(&self, props: &DrawProps<'_>, mode: &DrawMode) -> bool {
        if !matches!(mode, DrawMode::Fill(_) | DrawMode::FillAndStroke(..)) {
            return false;
        }
        if props.soft_mask.is_some()
            || matches!(props.blend_mode, BlendMode::Multiply)
            || self.transparent_groups.iter().any(|&t| t)
        {
            return false;
        }
        match &props.paint {
            Paint::Color(c) => c.to_rgba().components()[3] >= OPAQUE_ALPHA_MIN,
            Paint::Pattern(p) => {
                matches!(&**p, Pattern::Shading(s) if s.opacity >= OPAQUE_ALPHA_MIN)
            }
        }
    }

    fn clip_rect(&self, b: Rect) -> Rect {
        self.clips.last().map_or(b, |c| c.intersect(b))
    }

    fn record_rect_occluder(&mut self, rect: Rect, seq: u32) {
        if self.occluders.len() >= MAX_OCCLUDERS || self.glyphs.is_empty() {
            return;
        }
        let clipped = self.clip_rect(rect);
        if clipped.width() > 0.0
            && clipped.height() > 0.0
            && clipped.x0.is_finite()
            && clipped.y0.is_finite()
            && clipped.x1.is_finite()
            && clipped.y1.is_finite()
        {
            self.occluders.push(Occluder {
                rect: clipped,
                path: None,
                draw_seq: seq,
            });
        }
    }

    fn record_path_occluder(&mut self, path: &BezPath, transform: Affine, seq: u32) {
        if self.occluders.len() >= MAX_OCCLUDERS || self.glyphs.is_empty() {
            return;
        }
        let mut shape = path.clone();
        shape.apply_affine(transform);
        let els = shape.elements();
        let rect = self.clip_rect(shape.bounding_box());
        if rect.width() <= 0.0
            || rect.height() <= 0.0
            || !rect.x0.is_finite()
            || !rect.y0.is_finite()
            || !rect.x1.is_finite()
            || !rect.y1.is_finite()
        {
            return;
        }
        if is_axis_aligned_rect(els) {
            self.occluders.push(Occluder {
                rect,
                path: None,
                draw_seq: seq,
            });
        } else if els.len() <= MAX_NON_RECT_ELS {
            self.occluders.push(Occluder {
                rect,
                path: Some(shape),
                draw_seq: seq,
            });
        }
    }

    fn push_rule(&mut self, p0: Point, p1: Point) {
        if self.rules.len() >= MAX_RULES {
            return;
        }
        if !p0.x.is_finite() || !p0.y.is_finite() || !p1.x.is_finite() || !p1.y.is_finite() {
            return;
        }
        let dx = (p1.x - p0.x).abs();
        let dy = (p1.y - p0.y).abs();
        if dy < 0.6 && dx >= MIN_RULE_LEN {
            self.rules.push(RawRule {
                at: ((p0.y + p1.y) * 0.5) as f32,
                a: p0.x.min(p1.x) as f32,
                b: p0.x.max(p1.x) as f32,
                is_horizontal: true,
            });
        } else if dx < 0.6 && dy >= MIN_RULE_LEN {
            self.rules.push(RawRule {
                at: ((p0.x + p1.x) * 0.5) as f32,
                a: p0.y.min(p1.y) as f32,
                b: p0.y.max(p1.y) as f32,
                is_horizontal: false,
            });
        }
    }

    fn record_rect_rules(&mut self, rect: &Rect, transform: Affine, mode: &DrawMode) {
        if !self.collect_rules || self.rules.len() >= MAX_RULES {
            return;
        }
        let p0 = transform * Point::new(rect.x0, rect.y0);
        let p1 = transform * Point::new(rect.x1, rect.y0);
        let p2 = transform * Point::new(rect.x1, rect.y1);
        let p3 = transform * Point::new(rect.x0, rect.y1);
        let r = Rect::from_points(p0, p2);
        let is_fill = matches!(mode, DrawMode::Fill(_) | DrawMode::FillAndStroke(..));
        let is_stroke = matches!(mode, DrawMode::Stroke(_) | DrawMode::FillAndStroke(..));

        if is_fill {
            let w = r.width();
            let h = r.height();
            if w.min(h) <= THIN_RULE_MAX && w.max(h) >= MIN_RULE_LEN {
                if w >= h {
                    let y = (r.y0 + r.y1) * 0.5;
                    self.push_rule(Point::new(r.x0, y), Point::new(r.x1, y));
                } else {
                    let x = (r.x0 + r.x1) * 0.5;
                    self.push_rule(Point::new(x, r.y0), Point::new(x, r.y1));
                }
            }
        }
        if is_stroke {
            self.push_rule(p0, p1);
            self.push_rule(p1, p2);
            self.push_rule(p2, p3);
            self.push_rule(p3, p0);
        }
    }

    fn record_path_rules(&mut self, path: &BezPath, transform: Affine, mode: &DrawMode) {
        if !self.collect_rules || self.rules.len() >= MAX_RULES {
            return;
        }
        let els = path.elements();
        if els.len() > 4096 {
            return;
        }
        let is_stroke = matches!(mode, DrawMode::Stroke(_) | DrawMode::FillAndStroke(..));
        let is_fill = matches!(mode, DrawMode::Fill(_) | DrawMode::FillAndStroke(..));
        let mut sub: Vec<Point> = Vec::new();

        let mut flush = |sub: &mut Vec<Point>| {
            if sub.len() < 2 {
                sub.clear();
                return;
            }
            let pts: Vec<Point> = sub.drain(..).map(|p| transform * p).collect();
            if is_stroke {
                for seg in pts.windows(2) {
                    self.push_rule(seg[0], seg[1]);
                }
            }
            if is_fill && (4..=5).contains(&pts.len()) {
                let axis_ok = pts
                    .windows(2)
                    .all(|w| (w[0].y - w[1].y).abs() < 0.6 || (w[0].x - w[1].x).abs() < 0.6);
                if axis_ok {
                    let r = pts
                        .iter()
                        .fold(Rect::from_points(pts[0], pts[0]), |acc, &p| acc.union_pt(p));
                    let w = r.width();
                    let h = r.height();
                    if w.min(h) <= THIN_RULE_MAX && w.max(h) >= MIN_RULE_LEN {
                        if w >= h {
                            let y = (r.y0 + r.y1) * 0.5;
                            self.push_rule(Point::new(r.x0, y), Point::new(r.x1, y));
                        } else {
                            let x = (r.x0 + r.x1) * 0.5;
                            self.push_rule(Point::new(x, r.y0), Point::new(x, r.y1));
                        }
                    }
                }
            }
        };

        for el in els {
            match *el {
                PathEl::MoveTo(p) => {
                    flush(&mut sub);
                    sub.push(p);
                }
                PathEl::LineTo(p) => sub.push(p),
                PathEl::ClosePath => {
                    if let (Some(&first), Some(&last)) = (sub.first(), sub.last()) {
                        if first != last {
                            sub.push(first);
                        }
                    }
                    flush(&mut sub);
                }
                PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                    flush(&mut sub);
                }
            }
        }
        flush(&mut sub);
    }

    fn push_glyph(&mut self, glyph: &Glyph<'_>, m: Affine, faux_bold: bool, seq: u32) {
        let mut text = match glyph.as_unicode() {
            Some(BfString::Char(c)) => c.to_string(),
            Some(BfString::String(s)) => s,
            None => return,
        };
        if text.contains('\0') {
            text.retain(|c| c != '\0');
            if text.is_empty() {
                return;
            }
        }

        let (font, raw_adv, font_bold) = match glyph {
            Glyph::Outline(o) => {
                let data = o.font_data();
                let is_bold = data.as_ref().is_some_and(|d| {
                    d.weight.is_some_and(|w| w >= 600)
                        || d.postscript_name.as_deref().is_some_and(is_bold_name)
                });
                (o.identifier().font_key(), o.advance_width(), is_bold)
            }
            Glyph::Type3(_) => (0, None, false),
        };
        let adv = raw_adv.filter(|a| *a > 0.0).map(f64::from);
        let adv_em = adv.map_or(0.0, |a| (a / UNITS_PER_EM) as f32);

        let origin = m * Point::new(0.0, 0.0);
        let x_tip = m * Point::new(1.0, 0.0);
        let vertical = (x_tip.y - origin.y).abs() > (x_tip.x - origin.x).abs() * 1.5;
        let mcid = self.marked.current_mcid();

        if text.chars().all(char::is_whitespace) {
            let p = m.translation();
            if p.x.is_finite() && p.y.is_finite() {
                self.glyphs.push(GlyphBox {
                    text: " ".into(),
                    x0: p.x as f32,
                    y0: p.y as f32,
                    x1: p.x as f32,
                    y1: p.y as f32,
                    space: true,
                    vertical,
                    bold: false,
                    font,
                    adv: adv_em,
                    run: self.run,
                    draw_seq: seq,
                    covered: false,
                    mcid,
                });
            }
            return;
        }

        let (gx0, gx1) = match (adv, glyph) {
            (Some(a), _) => (0.0, a),
            (None, Glyph::Outline(o)) => {
                let b = o.outline().bounding_box();
                (b.x0, b.x1)
            }
            _ => (0.0, UNITS_PER_EM * 0.5),
        };
        let corners = [
            m * Point::new(gx0, -0.2 * UNITS_PER_EM),
            m * Point::new(gx1, -0.2 * UNITS_PER_EM),
            m * Point::new(gx1, 0.8 * UNITS_PER_EM),
            m * Point::new(gx0, 0.8 * UNITS_PER_EM),
        ];
        let r = corners.iter().fold(
            Rect::new(f64::MAX, f64::MAX, f64::MIN, f64::MIN),
            |acc, c| {
                Rect::new(
                    acc.x0.min(c.x),
                    acc.y0.min(c.y),
                    acc.x1.max(c.x),
                    acc.y1.max(c.y),
                )
            },
        );
        let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return;
        }
        self.glyphs.push(GlyphBox {
            text,
            x0,
            y0,
            x1,
            y1,
            space: false,
            vertical,
            bold: font_bold || faux_bold,
            font,
            adv: adv_em,
            run: self.run,
            draw_seq: seq,
            covered: false,
            mcid,
        });
    }

    /// Discard glyphs occluded `>= 80%` by subsequent opaque rects, paths, or images.
    fn apply_occlusion_filter(&mut self) {
        if self.occluders.is_empty() || self.glyphs.is_empty() {
            return;
        }
        let cell_idx = |v: f64| (v / COVER_CELL).floor() as i32;
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (i, g) in self.glyphs.iter().enumerate() {
            if g.space || g.covered {
                continue;
            }
            let cx0 = cell_idx(g.x0 as f64);
            let cx1 = cell_idx(g.x1 as f64).min(cx0.saturating_add(4));
            let cy0 = cell_idx(g.y0 as f64);
            let cy1 = cell_idx(g.y1 as f64).min(cy0.saturating_add(4));
            for cx in cx0..=cx1 {
                for cy in cy0..=cy1 {
                    grid.entry((cx, cy)).or_default().push(i);
                }
            }
        }

        let mut painted = vec![0.0f64; self.glyphs.len()];
        let mut stamp = vec![0u32; self.glyphs.len()];
        let mut visit_id = 0u32;

        for occ in &self.occluders {
            visit_id = visit_id.wrapping_add(1).max(1);
            let cx0 = cell_idx(occ.rect.x0);
            let cx1 = cell_idx(occ.rect.x1);
            let cy0 = cell_idx(occ.rect.y0);
            let cy1 = cell_idx(occ.rect.y1);
            for cx in cx0..=cx1 {
                for cy in cy0..=cy1 {
                    let Some(ids) = grid.get(&(cx, cy)) else {
                        continue;
                    };
                    for &i in ids {
                        if stamp[i] == visit_id {
                            continue;
                        }
                        stamp[i] = visit_id;
                        let g = &mut self.glyphs[i];
                        if g.covered || occ.draw_seq <= g.draw_seq {
                            continue;
                        }
                        let gb = Rect::new(g.x0 as f64, g.y0 as f64, g.x1 as f64, g.y1 as f64);
                        let area = gb.area().max(1e-6);
                        let over = match &occ.path {
                            None => occ.rect.intersect(gb).area(),
                            Some(shape) => {
                                if occ.rect.contains(Point::new(gb.x0, gb.y0))
                                    && occ.rect.contains(Point::new(gb.x1, gb.y1))
                                    && shape.winding(gb.center()) != 0
                                {
                                    area
                                } else {
                                    0.0
                                }
                            }
                        };
                        if over > 0.0 {
                            painted[i] += over;
                            if painted[i] >= COVER_THRESHOLD * area {
                                g.covered = true;
                            }
                        }
                    }
                }
            }
        }
        self.glyphs.retain(|g| !g.covered);
    }
}

impl<'a> Device<'a> for TextCollector {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        self.draw_seq = self.draw_seq.saturating_add(1);
        let seq = self.draw_seq;
        if self.collect_rules {
            self.record_path_rules(path, props.transform, mode);
        }
        if self.is_opaque_paint(&props, mode) {
            self.record_path_occluder(path, props.transform, seq);
        }
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, mode: &DrawMode) {
        self.draw_seq = self.draw_seq.saturating_add(1);
        let seq = self.draw_seq;
        if self.collect_rules {
            self.record_rect_rules(rect, props.transform, mode);
        }
        if self.is_opaque_paint(&props, mode) {
            let p0 = props.transform * Point::new(rect.x0, rect.y0);
            let p1 = props.transform * Point::new(rect.x1, rect.y0);
            let p2 = props.transform * Point::new(rect.x1, rect.y1);
            let p3 = props.transform * Point::new(rect.x0, rect.y1);
            // If rotated/skewed, use general path occluder; otherwise axis-aligned rect.
            let is_axis_rect = ((p0.y - p1.y).abs() < 0.3 && (p1.x - p2.x).abs() < 0.3)
                || ((p0.x - p1.x).abs() < 0.3 && (p1.y - p2.y).abs() < 0.3);
            if is_axis_rect {
                let bounds = Rect::from_points(p0, p2)
                    .union_pt(p1)
                    .union_pt(p3);
                self.record_rect_occluder(bounds, seq);
            } else {
                self.record_path_occluder(&rect.to_path(0.1), props.transform, seq);
            }
        }
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        let b = clip.path.bounding_box();
        let inside = self.clips.last().map_or(b, |c| c.intersect(b));
        self.clips.push(inside);
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        _isolated: bool,
        _knockout: bool,
    ) {
        let is_transparent =
            opacity < OPAQUE_ALPHA_MIN || mask.is_some() || matches!(blend_mode, BlendMode::Multiply);
        self.transparent_groups.push(is_transparent);
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.draw_seq = self.draw_seq.saturating_add(1);
        let seq = self.draw_seq;
        if let Image::Raster(r) = image {
            let has_mask =
                r.stream().dict().contains_key(b"SMask") || r.stream().dict().contains_key(b"Mask");
            let opaque = !has_mask
                && props.soft_mask.is_none()
                && !matches!(props.blend_mode, BlendMode::Multiply)
                && !self.transparent_groups.iter().any(|&t| t);
            if opaque {
                let (w, h) = (r.width() as f64, r.height() as f64);
                let p0 = props.transform * Point::new(0.0, 0.0);
                let p1 = props.transform * Point::new(w, 0.0);
                let p2 = props.transform * Point::new(w, h);
                let p3 = props.transform * Point::new(0.0, h);
                let bounds = Rect::from_points(p0, p2).union_pt(p1).union_pt(p3);
                self.record_rect_occluder(bounds, seq);
            }
        }
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn pop_transparency_group(&mut self) {
        self.transparent_groups.pop();
    }

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        self.draw_seq = self.draw_seq.saturating_add(1);
        let seq = self.draw_seq;
        if self.skip_artifacts && self.marked.in_artifact() {
            return;
        }
        let faux_bold = matches!(mode, DrawMode::FillAndStroke(..));
        self.run += 1;
        for glyph in run.glyphs() {
            self.push_glyph(glyph, props.transform * glyph.transform(), faux_bold, seq);
        }
    }

    fn begin_marked_content(
        &mut self,
        tag: &[u8],
        properties: Option<&hayro_syntax::object::Dict<'_>>,
    ) {
        self.marked.begin(tag, properties);
    }

    fn end_marked_content(&mut self) {
        self.marked.end();
    }
}

fn median(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

/// Detect double-struck faux-bold glyphs (same text repeated within `< 0.12 em`
/// horizontally on the same line), marking the kept glyph `bold = true` and
/// removing the overlapping duplicate.
fn deduplicate_double_struck(glyphs: &mut Vec<GlyphBox>) {
    if glyphs.len() < 2 {
        return;
    }
    let mut keep = vec![true; glyphs.len()];
    for i in 1..glyphs.len() {
        if glyphs[i].space {
            continue;
        }
        // Look back a short window in case a whole word was drawn twice in sequence.
        let win_start = i.saturating_sub(24);
        for j in (win_start..i).rev() {
            if !keep[j] || glyphs[j].space {
                continue;
            }
            if glyphs[j].text != glyphs[i].text || glyphs[j].vertical != glyphs[i].vertical {
                continue;
            }
            let lh = glyphs[i].h().max(glyphs[j].h());
            let dy = (glyphs[i].cy() - glyphs[j].cy()).abs();
            let dx = (glyphs[i].x0 - glyphs[j].x0).abs();
            if dy <= lh * 0.15 && dx < lh * 0.12 {
                glyphs[j].bold = true;
                keep[i] = false;
                break;
            }
        }
    }
    let mut idx = 0usize;
    glyphs.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

fn font_thresholds(glyphs: &[GlyphBox]) -> HashMap<u128, f32> {
    let mut letters: HashMap<u128, Vec<f32>> = HashMap::new();
    let mut spaces: HashMap<u128, Vec<f32>> = HashMap::new();
    for g in glyphs.iter().filter(|g| g.font != 0 && g.adv > 0.0) {
        (if g.space { &mut spaces } else { &mut letters })
            .entry(g.font)
            .or_default()
            .push(g.adv);
    }
    let mut out = HashMap::new();
    for (font, mut l) in letters {
        let space = spaces
            .get_mut(&font)
            .and_then(|s| median(s))
            .or_else(|| median(&mut l).map(|m| m * 0.55));
        if let Some(sp) = space {
            out.insert(font, (sp * 0.33).clamp(0.05, 0.25));
        }
    }
    out
}

/// Bimodal intra-word vs inter-word gap detector for TeX justified lines.
///
/// In Computer Modern / TeX justified text where spaces are omitted and word gaps
/// shrink uniformly (`~0.16..0.22 em`), three or more gaps cluster tightly above
/// `0.08 em` and below `threshold` while the line's median intra-word gap is less
/// than one third of that cluster. Returns a tighter word-break threshold just
/// under the cluster floor.
fn even_word_gap(gaps: &[f32], threshold: f32) -> Option<f32> {
    let mut wide: Vec<f32> = gaps
        .iter()
        .copied()
        .filter(|&g| g >= 0.08 && g <= threshold)
        .collect();
    if wide.len() < 3 {
        return None;
    }
    wide.sort_by(f32::total_cmp);
    let (n, low) = (0..wide.len())
        .map(|i| {
            let count = wide[i..]
                .iter()
                .take_while(|&&g| g - wide[i] <= 0.012)
                .count();
            (count, wide[i])
        })
        .max_by_key(|&(count, _)| count)?;
    let mut all = gaps.to_vec();
    let med = median(&mut all)?;
    (n >= 3 && med < low / 3.0).then_some(low - 0.015)
}

fn is_cjk(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF
    ) && !matches!(u, 0x3130..=0x318F)
}

/// Identify German `Sperrsatz` (uniformly letter-spaced emphasis words of `>= 4`
/// single letters with `0.18..=0.45 em` inner gaps flanked by `>= 1.8×` wider
/// outer word gaps, explicit spaces, or line boundaries).
///
/// Returns `join_with_prev[i] == true` for glyphs that belong inside the same
/// emphasized word as glyph `i - 1`.
fn detect_sperrsatz(glyphs: &[GlyphBox]) -> Vec<bool> {
    let mut join = vec![false; glyphs.len()];
    if glyphs.len() < 4 {
        return join;
    }

    let is_single_letter = |g: &GlyphBox| -> bool {
        !g.space
            && !g.vertical
            && g.text.chars().count() == 1
            && g.text
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() && !is_cjk(c))
    };

    let same_line = |a: &GlyphBox, b: &GlyphBox| -> bool {
        let lh = a.h().max(b.h());
        (a.cy() - b.cy()).abs() <= lh * 0.5 && b.x0 >= a.x0 - lh * 0.05
    };

    let gap_em = |a: &GlyphBox, b: &GlyphBox| -> f32 {
        let lh = a.h().max(b.h());
        (b.x0 - a.x1) / lh
    };

    let mut i = 0usize;
    while i < glyphs.len() {
        if !is_single_letter(&glyphs[i]) {
            i += 1;
            continue;
        }
        // Try to extend a run of single-letter glyphs with uniform 0.18..=0.45 em gaps.
        let mut end = i;
        let mut gaps: Vec<f32> = Vec::new();
        while end + 1 < glyphs.len()
            && is_single_letter(&glyphs[end + 1])
            && same_line(&glyphs[end], &glyphs[end + 1])
        {
            let g = gap_em(&glyphs[end], &glyphs[end + 1]);
            if !(0.18..=0.45).contains(&g) {
                break;
            }
            if let Some(&first) = gaps.first() {
                if (g - first).abs() > 0.05 {
                    break;
                }
            }
            gaps.push(g);
            end += 1;
        }

        // Require >= 4 letters (i.e. >= 3 uniform gaps).
        if gaps.len() >= 3 {
            let mut sorted = gaps.clone();
            let inner = median(&mut sorted).unwrap_or(gaps[0]);
            let outer_min = inner * 1.8;

            // Left flank: line start, explicit space, different line, or gap >= 1.8 * inner.
            let left_ok = i == 0
                || glyphs[i - 1].space
                || !same_line(&glyphs[i - 1], &glyphs[i])
                || gap_em(&glyphs[i - 1], &glyphs[i]) >= outer_min;

            // Right flank: line end, explicit space, different line, or gap >= 1.8 * inner.
            let right_ok = end + 1 == glyphs.len()
                || glyphs[end + 1].space
                || !same_line(&glyphs[end], &glyphs[end + 1])
                || gap_em(&glyphs[end], &glyphs[end + 1]) >= outer_min;

            if left_ok && right_ok {
                for slot in join.iter_mut().take(end + 1).skip(i + 1) {
                    *slot = true;
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    join
}

/// Compute per-glyph line-break threshold override using `even_word_gap()`.
fn line_word_gap_overrides(glyphs: &[GlyphBox], thr: &HashMap<u128, f32>) -> Vec<Option<f32>> {
    const DEFAULT_THR: f32 = 0.12;
    let mut overrides = vec![None; glyphs.len()];
    let mut start = 0usize;
    while start < glyphs.len() {
        if glyphs[start].space {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        let mut gaps: Vec<f32> = Vec::new();
        while end < glyphs.len() && !glyphs[end].space {
            let p = &glyphs[end - 1];
            let g = &glyphs[end];
            let lh = g.h().max(p.h());
            if g.vertical != p.vertical || (g.cy() - p.cy()).abs() > lh * 0.6 || g.x0 < p.x0 - lh * 0.1
            {
                break;
            }
            gaps.push((g.x0 - p.x1) / lh);
            end += 1;
        }
        // Only apply when the line has no explicit spaces separating its glyphs.
        let has_prev_space = start > 0 && glyphs[start - 1].space;
        let has_next_space = end < glyphs.len() && glyphs[end].space;
        if !has_prev_space && !has_next_space && gaps.len() >= 5 {
            let max_thr = glyphs[start..end]
                .iter()
                .map(|g| thr.get(&g.font).copied().unwrap_or(DEFAULT_THR))
                .fold(DEFAULT_THR, f32::max);
            if let Some(even_thr) = even_word_gap(&gaps, max_thr.max(0.25)) {
                for slot in overrides.iter_mut().take(end).skip(start) {
                    *slot = Some(even_thr);
                }
            }
        }
        start = end;
    }
    overrides
}

#[derive(Clone)]
struct Word {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    bold: bool,
    vertical: bool,
    seq: usize,
}

impl Word {
    #[inline]
    fn cy(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }

    #[inline]
    fn h(&self) -> f32 {
        (self.y1 - self.y0).max(0.5)
    }
}

fn group_words(glyphs: &[GlyphBox]) -> Vec<Word> {
    const DEFAULT_THR: f32 = 0.12;
    let thr = font_thresholds(glyphs);
    let sperrsatz_join = detect_sperrsatz(glyphs);
    let even_overrides = line_word_gap_overrides(glyphs, &thr);

    let mut run_gaps: HashMap<u32, Vec<f32>> = HashMap::new();
    {
        let mut prev: Option<&GlyphBox> = None;
        for g in glyphs {
            if g.space {
                prev = None;
                continue;
            }
            if let Some(p) = prev.filter(|p| p.run == g.run) {
                let lh = g.h().max(p.h());
                if (g.cy() - p.cy()).abs() <= lh * 0.6 && g.x0 >= p.x0 {
                    run_gaps.entry(g.run).or_default().push((g.x0 - p.x1) / lh);
                }
            }
            prev = Some(g);
        }
    }
    let tracking: HashMap<u32, f32> = run_gaps
        .into_iter()
        .filter_map(|(r, mut v)| (v.len() >= 4).then(|| median(&mut v).map(|m| (r, m))).flatten())
        .collect();

    let mut words: Vec<Word> = Vec::new();
    let mut cur: Option<Word> = None;
    let mut prev: Option<(f32, f32, f32, f32, bool)> = None;
    let mut seq = 0usize;

    for (idx, g) in glyphs.iter().enumerate() {
        if g.space {
            if let Some(w) = cur.take() {
                words.push(w);
            }
            prev = None;
            continue;
        }
        let h = g.h();
        let mut brk = false;
        if let Some((px0, py0, px1, py1, p_vert)) = prev {
            let ph_ = (py1 - py0).max(0.5);
            let lh = h.max(ph_);
            let cy_diff = (g.cy() - (py0 + py1) * 0.5).abs();
            let new_line = cy_diff > lh * 0.6;
            // Split superscript/subscript spans while keeping same-baseline small-caps intact.
            let size_jump = h < ph_ * 0.78 || ph_ < h * 0.78;
            let script_break =
                size_jump && (cy_diff >= lh * 0.18 || (py1 - g.y1).abs() >= lh * 0.22);
            let gap = g.x0 - px1;
            let base = thr.get(&g.font).copied().unwrap_or(DEFAULT_THR);
            let eff_base = even_overrides[idx].map_or(base, |ov| base.min(ov));
            let track = if even_overrides[idx].is_some() {
                0.0
            } else {
                tracking
                    .get(&g.run)
                    .copied()
                    .filter(|t| *t > base * 0.6)
                    .unwrap_or(0.0)
            };
            let gap_break = !sperrsatz_join[idx] && gap > lh * (eff_base + track);
            if new_line || g.vertical != p_vert || script_break || gap_break || g.x0 < px0 - lh * 0.1
            {
                brk = true;
            }
        }
        if brk {
            if let Some(w) = cur.take() {
                words.push(w);
            }
        }
        match cur.as_mut() {
            Some(w) => {
                w.text.push_str(&g.text);
                w.x0 = w.x0.min(g.x0);
                w.y0 = w.y0.min(g.y0);
                w.x1 = w.x1.max(g.x1);
                w.y1 = w.y1.max(g.y1);
                w.bold |= g.bold;
            }
            None => {
                cur = Some(Word {
                    text: g.text.clone(),
                    x0: g.x0,
                    y0: g.y0,
                    x1: g.x1,
                    y1: g.y1,
                    bold: g.bold,
                    vertical: g.vertical,
                    seq,
                });
                seq += 1;
            }
        }
        prev = Some((g.x0, g.y0, g.x1, g.y1, g.vertical));
    }
    if let Some(w) = cur.take() {
        words.push(w);
    }
    words
}

struct Line {
    cy: f32,
    h: f32,
    x0: f32,
    x1: f32,
    bold: bool,
    text: String,
    words: Vec<Word>,
}

/// Group words into visual lines sorted top-to-bottom, left-to-right.
fn build_lines(mut words: Vec<Word>) -> Vec<Line> {
    if words.is_empty() {
        return Vec::new();
    }
    words.sort_by(|a, b| {
        a.cy()
            .total_cmp(&b.cy())
            .then_with(|| a.x0.total_cmp(&b.x0))
            .then_with(|| a.seq.cmp(&b.seq))
    });

    let mut groups: Vec<Vec<Word>> = Vec::new();
    let mut cur_sum = 0f32;
    let mut cur_max_h = 0.5f32;
    for w in words {
        let w_cy = w.cy();
        let w_h = w.h();
        let belongs = groups.last().is_some_and(|line| {
            let line_cy = cur_sum / line.len() as f32;
            (w_cy - line_cy).abs() <= cur_max_h.max(w_h) * 0.5
        });
        if belongs {
            cur_sum += w_cy;
            cur_max_h = cur_max_h.max(w_h);
            groups.last_mut().unwrap().push(w);
        } else {
            cur_sum = w_cy;
            cur_max_h = 0.5f32.max(w_h);
            groups.push(vec![w]);
        }
    }

    let mut lines = Vec::with_capacity(groups.len());
    for mut g in groups {
        g.sort_by(|a, b| a.x0.total_cmp(&b.x0).then_with(|| a.seq.cmp(&b.seq)));
        let cy = g.iter().map(Word::cy).sum::<f32>() / g.len() as f32;
        let h = g.iter().map(Word::h).fold(0.5f32, f32::max);
        let x0 = g.iter().map(|w| w.x0).fold(f32::INFINITY, f32::min);
        let x1 = g.iter().map(|w| w.x1).fold(f32::NEG_INFINITY, f32::max);
        let mut text = String::new();
        let mut non_empty_words = Vec::with_capacity(g.len());
        let mut bold_count = 0usize;
        for mut w in g {
            let trimmed = w.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.len() != w.text.len() {
                w.text = trimmed.to_owned();
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&w.text);
            if w.bold {
                bold_count += 1;
            }
            non_empty_words.push(w);
        }
        if !text.is_empty() {
            let bold = bold_count * 2 >= non_empty_words.len();
            lines.push(Line {
                cy,
                h,
                x0,
                x1,
                bold,
                text,
                words: non_empty_words,
            });
        }
    }
    lines
}

/// Find a clean vertical column or sidebar gutter across `[0.18..0.82] * page_width`.
fn detect_column_split(words: &[Word], page_width: f32) -> Option<f32> {
    if words.len() < 12 || !page_width.is_finite() || page_width <= 0.0 {
        return None;
    }
    let mut hs: Vec<f32> = words.iter().map(Word::h).collect();
    let body_h = median(&mut hs).unwrap_or(10.0).max(4.0);
    let min_gap = (body_h * 1.25).max(page_width * 0.018);
    let mid = page_width * 0.5;

    let mut by_y: Vec<&Word> = words.iter().collect();
    by_y.sort_by(|a, b| a.cy().total_cmp(&b.cy()).then_with(|| a.x0.total_cmp(&b.x0)));
    let mut rows: Vec<(f32, Vec<&Word>)> = Vec::new();
    for w in by_y {
        if let Some((rcy, rwords)) = rows.last_mut() {
            if (w.cy() - *rcy).abs() <= body_h * 0.65 {
                rwords.push(w);
                continue;
            }
        }
        rows.push((w.cy(), vec![w]));
    }

    let mut best: Option<(usize, f32, f32)> = None;
    for step in 0..=32 {
        let candidate = page_width * (0.18 + step as f32 * 0.02);
        let crossings = words
            .iter()
            .filter(|w| w.x0 < candidate && w.x1 > candidate)
            .count();
        let mut left_count = 0usize;
        let mut right_count = 0usize;
        for w in words {
            if w.x1 <= candidate {
                left_count += 1;
            } else if w.x0 >= candidate {
                right_count += 1;
            }
        }
        if left_count < 4 || right_count < 4 {
            continue;
        }
        let mut dual_gaps: Vec<f32> = Vec::new();
        for (_, rwords) in &rows {
            if rwords.iter().any(|w| w.x0 < candidate && w.x1 > candidate) {
                continue;
            }
            let max_l = rwords
                .iter()
                .filter(|w| w.x1 <= candidate)
                .map(|w| w.x1)
                .fold(f32::NEG_INFINITY, f32::max);
            let min_r = rwords
                .iter()
                .filter(|w| w.x0 >= candidate)
                .map(|w| w.x0)
                .fold(f32::INFINITY, f32::min);
            if max_l.is_finite() && min_r.is_finite() {
                dual_gaps.push(min_r - max_l);
            }
        }
        if dual_gaps.len() < 3 {
            continue;
        }
        let clean_duals = dual_gaps.iter().filter(|&&g| g >= min_gap).count();
        if clean_duals * 10 < dual_gaps.len() * 8 {
            continue;
        }
        let med_gap = median(&mut dual_gaps).unwrap_or(0.0);
        if med_gap < min_gap {
            continue;
        }
        let center_bias = 1.0 - ((candidate - mid).abs() / page_width).min(0.4);
        let score = (clean_duals as f32) * med_gap.min(page_width * 0.12) * center_bias;
        let better = match best {
            None => true,
            Some((b_cross, b_score, _)) => {
                crossings < b_cross || (crossings == b_cross && score > b_score)
            }
        };
        if better {
            best = Some((crossings, score, candidate));
        }
    }
    best.map(|(_, _, x)| x)
}

/// Emit lines in reading order into `text_out` and `raw_words_out`, optionally
/// joining line-break hyphenated words.
fn append_lines(
    lines: Vec<Line>,
    dehyphenate: bool,
    text_out: &mut String,
    raw_words_out: &mut Vec<RawWord>,
    line_headings_out: &mut Vec<(String, f32, bool)>,
    next_line_idx: &mut u32,
) {
    for line in lines {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line_idx = *next_line_idx;
        *next_line_idx = next_line_idx.saturating_add(1);
        line_headings_out.push((trimmed.to_owned(), line.h, line.bold));
        for w in line.words {
            raw_words_out.push(RawWord {
                text: w.text,
                x0: w.x0,
                y0: w.y0,
                x1: w.x1,
                y1: w.y1,
                line: line_idx,
                bold: w.bold,
                vertical: w.vertical,
            });
        }

        if text_out.is_empty() {
            text_out.push_str(trimmed);
            continue;
        }

        let should_dehyphenate = if dehyphenate {
            let next_first = trimmed.chars().next();
            let last_ch = text_out.chars().last();
            match (last_ch, next_first) {
                (Some('\u{00AD}'), Some(next)) if next.is_alphabetic() => true,
                (Some('-' | '\u{2010}'), Some(next)) if next.is_lowercase() => {
                    let ch_len = last_ch.unwrap().len_utf8();
                    let before_hyphen = text_out[..text_out.len() - ch_len].chars().last();
                    before_hyphen.is_some_and(char::is_alphabetic)
                }
                _ => false,
            }
        } else {
            false
        };

        if should_dehyphenate {
            text_out.pop();
            text_out.push_str(trimmed);
        } else {
            if !text_out.ends_with('\n') {
                text_out.push('\n');
            }
            text_out.push_str(trimmed);
        }
    }
}

/// Order words by reading order (detecting two-column bands when present while
/// keeping full-width headers/abstracts intact).
fn format_page_words(
    words: Vec<Word>,
    page_width: f32,
    dehyphenate: bool,
) -> (String, Vec<RawWord>, Vec<(String, f32, bool)>) {
    let mut text = String::new();
    let mut ordered_words = Vec::new();
    let mut line_meta = Vec::new();
    let mut line_idx = 0u32;

    if words.is_empty() {
        return (text, ordered_words, line_meta);
    }

    let Some(split_x) = detect_column_split(&words, page_width) else {
        let lines = build_lines(words);
        append_lines(
            lines,
            dehyphenate,
            &mut text,
            &mut ordered_words,
            &mut line_meta,
            &mut line_idx,
        );
        return (text, ordered_words, line_meta);
    };

    let all_lines = build_lines(words.clone());
    let spanning_ys: Vec<(f32, f32)> = all_lines
        .iter()
        .filter(|l| l.x0 < split_x && l.x1 > split_x)
        .filter(|l| {
            words
                .iter()
                .any(|w| (w.cy() - l.cy).abs() <= l.h && w.x0 < split_x && w.x1 > split_x)
        })
        .map(|l| (l.cy - l.h, l.cy + l.h))
        .collect();

    if spanning_ys.is_empty() {
        let (left, right): (Vec<Word>, Vec<Word>) = words
            .into_iter()
            .partition(|w| (w.x0 + w.x1) * 0.5 < split_x);
        let left_lines = build_lines(left);
        let right_lines = build_lines(right);
        if left_lines.len() >= 3 && right_lines.len() >= 3 {
            append_lines(
                left_lines,
                dehyphenate,
                &mut text,
                &mut ordered_words,
                &mut line_meta,
                &mut line_idx,
            );
            if !text.is_empty() && !right_lines.is_empty() {
                text.push('\n');
            }
            append_lines(
                right_lines,
                dehyphenate,
                &mut text,
                &mut ordered_words,
                &mut line_meta,
                &mut line_idx,
            );
            return (text, ordered_words, line_meta);
        }
        append_lines(
            all_lines,
            dehyphenate,
            &mut text,
            &mut ordered_words,
            &mut line_meta,
            &mut line_idx,
        );
        return (text, ordered_words, line_meta);
    }

    let mut cuts = spanning_ys;
    cuts.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut prev_y = f32::NEG_INFINITY;
    for (band_top, band_bot) in cuts
        .into_iter()
        .chain(std::iter::once((f32::INFINITY, f32::INFINITY)))
    {
        let between: Vec<Word> = words
            .iter()
            .filter(|w| w.cy() > prev_y && w.cy() < band_top)
            .cloned()
            .collect();
        if !between.is_empty() {
            let (left, right): (Vec<Word>, Vec<Word>) = between
                .iter()
                .cloned()
                .partition(|w| (w.x0 + w.x1) * 0.5 < split_x);
            let left_lines = build_lines(left);
            let right_lines = build_lines(right);
            if !text.is_empty() {
                text.push('\n');
            }
            if left_lines.len() >= 3 && right_lines.len() >= 3 {
                append_lines(
                    left_lines,
                    dehyphenate,
                    &mut text,
                    &mut ordered_words,
                    &mut line_meta,
                    &mut line_idx,
                );
                if !text.is_empty() {
                    text.push('\n');
                }
                append_lines(
                    right_lines,
                    dehyphenate,
                    &mut text,
                    &mut ordered_words,
                    &mut line_meta,
                    &mut line_idx,
                );
            } else {
                let merged = build_lines(between);
                append_lines(
                    merged,
                    dehyphenate,
                    &mut text,
                    &mut ordered_words,
                    &mut line_meta,
                    &mut line_idx,
                );
            }
        }

        if band_top.is_finite() {
            let on_band: Vec<Word> = words
                .iter()
                .filter(|w| w.cy() >= band_top && w.cy() <= band_bot)
                .cloned()
                .collect();
            if !on_band.is_empty() {
                let band_lines = build_lines(on_band);
                if !text.is_empty() {
                    text.push('\n');
                }
                append_lines(
                    band_lines,
                    dehyphenate,
                    &mut text,
                    &mut ordered_words,
                    &mut line_meta,
                    &mut line_idx,
                );
            }
            prev_y = band_bot;
        }
    }
    (text, ordered_words, line_meta)
}

fn rotation_degrees(rot: Rotation) -> u16 {
    match rot {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    }
}

fn normalize_rect(x0: f32, y0: f32, x1: f32, y1: f32, pw: f32, ph: f32) -> [f32; 4] {
    let nx = (x0 / pw).clamp(0.0, 1.0);
    let ny = (y0 / ph).clamp(0.0, 1.0);
    let nw = ((x1 - x0).max(0.0) / pw).clamp(0.0, 1.0 - nx);
    let nh = ((y1 - y0).max(0.0) / ph).clamp(0.0, 1.0 - ny);
    [nx, ny, nw, nh]
}

fn collect_page<'a>(
    page: &Page<'a>,
    cache: &InterpreterCache<'a>,
    skip_artifacts: bool,
    collect_rules: bool,
) -> (f32, f32, u16, Vec<GlyphBox>, Vec<RawRule>) {
    let (pw, ph) = page.render_dimensions();
    let rotation = rotation_degrees(page.rotation());
    if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
        return (0.0, 0.0, rotation, Vec::new(), Vec::new());
    }
    let initial = page.initial_transform(true).to_kurbo();
    let mut ctx = Context::new(
        initial,
        Rect::new(0.0, 0.0, pw as f64, ph as f64),
        cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut collector = TextCollector::new(skip_artifacts, collect_rules);
    interpret_page(page, &mut ctx, &mut collector);
    collector.apply_occlusion_filter();
    deduplicate_double_struck(&mut collector.glyphs);
    // Drop 90°/270°-rotated vertical margin stamps (e.g. publisher download timestamps).
    collector.glyphs.retain(|g| {
        if !g.vertical {
            return true;
        }
        let cx = (g.x0 + g.x1) * 0.5;
        cx >= pw * 0.085 && cx <= pw * 0.915
    });
    (pw, ph, rotation, collector.glyphs, collector.rules)
}

fn collect_mcid_heading_text(glyphs: &[GlyphBox], structure: &PageStructure) -> HashMap<i32, Vec<String>> {
    let mut mcid_glyphs: HashMap<i32, Vec<GlyphBox>> = HashMap::new();
    for g in glyphs {
        if let Some(mcid) = g.mcid {
            if structure.heading_index_for_mcid(mcid).is_some() {
                mcid_glyphs.entry(mcid).or_default().push(g.clone());
            }
        }
    }
    let mut out = HashMap::new();
    for (mcid, gs) in mcid_glyphs {
        let words = group_words(&gs);
        let parts: Vec<String> = words
            .into_iter()
            .map(|w| w.text.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        if !parts.is_empty() {
            out.insert(mcid, parts);
        }
    }
    out
}

fn extract_structured_page<'a>(
    pdf: &Pdf,
    page_index: usize,
    page: &Page<'a>,
    cache: &InterpreterCache<'a>,
    opts: &PdfExtractOptions,
) -> ExtractedPage {
    let (pw, ph, rotation, glyphs, _) = collect_page(page, cache, opts.skip_artifacts, false);
    let page_number = u32::try_from(page_index.saturating_add(1)).unwrap_or(u32::MAX);
    if pw <= 0.0 || ph <= 0.0 {
        return ExtractedPage {
            page_number,
            width_pt: pw.max(0.0),
            height_pt: ph.max(0.0),
            rotation,
            text: String::new(),
            words: Vec::new(),
            headings: Vec::new(),
        };
    }

    let structure = page_structure(pdf, page_index);
    let mcid_text = if structure.is_empty() {
        HashMap::new()
    } else {
        collect_mcid_heading_text(&glyphs, &structure)
    };

    let words = group_words(&glyphs);
    let (raw_text, raw_words, line_meta) = format_page_words(words, pw, opts.dehyphenate);
    let text = normalize_fulltext(&raw_text);

    let headings = if !structure.is_empty() {
        let tagged = finalize_page_headings(&structure, &mcid_text);
        if !tagged.is_empty() {
            tagged
        } else {
            let mut heights: Vec<f32> = line_meta.iter().map(|(_, h, _)| *h).collect();
            let body_h = median(&mut heights).unwrap_or(0.0);
            typographic_headings(&line_meta, body_h)
        }
    } else {
        let mut heights: Vec<f32> = line_meta.iter().map(|(_, h, _)| *h).collect();
        let body_h = median(&mut heights).unwrap_or(0.0);
        typographic_headings(&line_meta, body_h)
    };

    let extracted_words = raw_words
        .into_iter()
        .map(|w| ExtractedWord {
            text: w.text,
            rect: normalize_rect(w.x0, w.y0, w.x1, w.y1, pw, ph),
            line: w.line,
            bold: w.bold,
            vertical: w.vertical,
        })
        .collect();

    ExtractedPage {
        page_number,
        width_pt: pw,
        height_pt: ph,
        rotation,
        text,
        words: extracted_words,
        headings,
    }
}

/// Extract display-space rules and words on a single page for table detection.
pub(crate) fn extract_page_rules_and_words<'a>(
    page: &Page<'a>,
    cache: &InterpreterCache<'a>,
    skip_artifacts: bool,
) -> (f32, f32, Vec<RawRule>, Vec<RawWord>) {
    let (pw, ph, _, glyphs, rules) = collect_page(page, cache, skip_artifacts, true);
    if pw <= 0.0 || ph <= 0.0 {
        return (0.0, 0.0, Vec::new(), Vec::new());
    }
    let words = group_words(&glyphs);
    // Keep visual line numbers assigned in point space without column re-ordering so
    // tables spanning across the page midline stay intact.
    let lines = build_lines(words);
    let mut raw_words = Vec::new();
    for (line_idx, line) in lines.into_iter().enumerate() {
        let l = u32::try_from(line_idx).unwrap_or(u32::MAX);
        for w in line.words {
            raw_words.push(RawWord {
                text: w.text,
                x0: w.x0,
                y0: w.y0,
                x1: w.x1,
                y1: w.y1,
                line: l,
                bold: w.bold,
                vertical: w.vertical,
            });
        }
    }
    (pw, ph, rules, raw_words)
}

fn extract_page_text<'a>(page: &Page<'a>, cache: &InterpreterCache<'a>) -> String {
    let (pw, ph, _, glyphs, _) = collect_page(page, cache, true, false);
    if pw <= 0.0 || ph <= 0.0 {
        return String::new();
    }
    let words = group_words(&glyphs);
    let (text, _, _) = format_page_words(words, pw, true);
    text
}

fn normalize_fulltext(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split('\n') {
        if !out.is_empty() {
            out.push('\n');
        }
        let cleaned = line.trim_end_matches([' ', '\t']);
        for ch in cleaned.chars() {
            if ch != '\0' {
                out.push(ch);
            }
        }
    }
    out.trim().to_owned()
}

fn truncate_chars(s: &mut String, max_chars: usize) {
    if let Some((byte_idx, _)) = s.char_indices().nth(max_chars) {
        s.truncate(byte_idx);
    }
}

pub(crate) fn load_pdf(bytes: &[u8], password: Option<&str>) -> CoreResult<Pdf> {
    if bytes.is_empty() {
        return Err(CoreError::InvalidInput("empty PDF input".to_owned()));
    }
    let owned = bytes.to_vec();
    let pw = password.map(str::to_owned);
    match catch_unwind(AssertUnwindSafe(move || match pw.as_deref() {
        Some(p) => Pdf::new_with_password(owned, p),
        None => Pdf::new(owned),
    })) {
        Ok(Ok(pdf)) => Ok(pdf),
        Ok(Err(hayro_syntax::LoadPdfError::Decryption(e))) => {
            Err(CoreError::InvalidInput(format!("encrypted PDF: {e:?}")))
        }
        Ok(Err(hayro_syntax::LoadPdfError::Invalid)) => {
            Err(CoreError::InvalidInput("invalid or corrupt PDF".to_owned()))
        }
        Err(_) => Err(CoreError::InvalidInput(
            "corrupt PDF caused parser panic".to_owned(),
        )),
    }
}

/// Extract plain text from PDF bytes using `hayro-syntax` + `hayro-interpret`.
///
/// Never rasterizes pages; guards against corrupt, truncated, or encrypted PDFs
/// by returning `CoreError::InvalidInput`.
pub fn extract_pdf_text(
    bytes: &[u8],
    max_pages: Option<usize>,
    max_chars: Option<usize>,
) -> CoreResult<PdfTextResult> {
    extract_pdf_text_inner(bytes, max_pages, max_chars, None)
}

/// Extract normalized plain text for each page from PDF bytes using `hayro-syntax` +
/// `hayro-interpret`, preserving per-page boundaries (including empty pages) while respecting
/// `max_pages` and the cumulative `max_chars` budget across pages.
pub fn extract_pdf_pages(
    bytes: &[u8],
    max_pages: Option<usize>,
    max_chars: Option<usize>,
) -> CoreResult<PdfPagesResult> {
    let pdf = load_pdf(bytes, None)?;

    let pages = pdf.pages();
    let total_pages = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let page_limit = max_pages.unwrap_or(pages.len()).min(pages.len());

    if page_limit == 0 || max_chars == Some(0) {
        return Ok(PdfPagesResult {
            pages: Vec::new(),
            total_pages,
            indexed_pages: 0,
        });
    }

    let mut cache = InterpreterCache::new();
    let mut out_pages = Vec::with_capacity(page_limit);
    let mut used_chars = 0usize;
    let mut indexed_pages = 0u32;

    for page in pages.iter().take(page_limit) {
        let raw_page_text =
            match catch_unwind(AssertUnwindSafe(|| extract_page_text(page, &cache))) {
                Ok(t) => t,
                Err(_) => {
                    // Reset cache in case a RefCell borrow was active during panic.
                    cache = InterpreterCache::new();
                    String::new()
                }
            };
        let mut page_text = normalize_fulltext(&raw_page_text);
        if page_text.contains('\u{000C}') {
            page_text = page_text.replace('\u{000C}', " ");
        }
        indexed_pages = indexed_pages.saturating_add(1);

        let sep = usize::from(!out_pages.is_empty());
        if let Some(limit) = max_chars {
            let remaining = limit.saturating_sub(used_chars.saturating_add(sep));
            if remaining == 0 {
                break;
            }
            let page_chars = page_text.chars().count();
            if page_chars > remaining {
                truncate_chars(&mut page_text, remaining);
                used_chars = limit;
            } else {
                used_chars = used_chars.saturating_add(sep).saturating_add(page_chars);
            }
        }
        out_pages.push(page_text);
        if let Some(limit) = max_chars {
            if used_chars >= limit {
                break;
            }
        }
    }

    Ok(PdfPagesResult {
        pages: out_pages,
        total_pages,
        indexed_pages,
    })
}

/// Backward-compatible wrapper extracting all pages without limits.
pub fn extract_text(bytes: &[u8]) -> CoreResult<PdfTextResult> {
    extract_pdf_text(bytes, None, None)
}

/// Backward-compatible cancellable wrapper extracting all pages.
pub fn extract_text_cancellable(
    bytes: &[u8],
    should_cancel: &dyn Fn() -> bool,
) -> CoreResult<PdfTextResult> {
    extract_pdf_text_inner(bytes, None, None, Some(should_cancel))
}

fn extract_pdf_text_inner(
    bytes: &[u8],
    max_pages: Option<usize>,
    max_chars: Option<usize>,
    should_cancel: Option<&dyn Fn() -> bool>,
) -> CoreResult<PdfTextResult> {
    let pdf = load_pdf(bytes, None)?;

    let pages = pdf.pages();
    let total_pages = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let page_limit = max_pages.unwrap_or(pages.len()).min(pages.len());

    if page_limit == 0 || max_chars == Some(0) {
        return Ok(PdfTextResult {
            text: String::new(),
            total_pages,
            indexed_pages: 0,
        });
    }

    let mut cache = InterpreterCache::new();
    let mut combined = String::new();
    let mut combined_chars = 0usize;
    let mut indexed_pages = 0u32;

    for page in pages.iter().take(page_limit) {
        if should_cancel.is_some_and(|f| f()) {
            break;
        }
        let page_text = match catch_unwind(AssertUnwindSafe(|| extract_page_text(page, &cache))) {
            Ok(t) => t,
            Err(_) => {
                // Reset cache in case a RefCell borrow was active during panic.
                cache = InterpreterCache::new();
                String::new()
            }
        };
        indexed_pages = indexed_pages.saturating_add(1);
        if !page_text.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
                combined_chars += 1;
            }
            combined.push_str(&page_text);
            combined_chars += page_text.chars().count();
        }
        if let Some(limit) = max_chars {
            if combined_chars >= limit {
                break;
            }
        }
    }

    let mut text = normalize_fulltext(&combined);
    if let Some(limit) = max_chars {
        truncate_chars(&mut text, limit);
    }

    Ok(PdfTextResult {
        text,
        total_pages,
        indexed_pages,
    })
}

/// Extract plain text using password, page range, dehyphenation, and artifact options.
pub fn extract_text_with_options(
    bytes: &[u8],
    opts: &PdfExtractOptions,
) -> CoreResult<PdfTextResult> {
    let pdf = load_pdf(bytes, opts.password.as_deref())?;
    let pages = pdf.pages();
    let total_pages = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let (start_idx, end_idx) = page_range_indices(pages.len(), opts.page_range);
    if start_idx >= end_idx {
        return Ok(PdfTextResult {
            text: String::new(),
            total_pages,
            indexed_pages: 0,
        });
    }

    let mut cache = InterpreterCache::new();
    let mut combined = String::new();
    let mut indexed_pages = 0u32;

    for idx in start_idx..end_idx {
        let page = &pages[idx];
        let page_text = match catch_unwind(AssertUnwindSafe(|| {
            let (pw, ph, _, glyphs, _) = collect_page(page, &cache, opts.skip_artifacts, false);
            if pw <= 0.0 || ph <= 0.0 {
                return String::new();
            }
            let words = group_words(&glyphs);
            let (t, _, _) = format_page_words(words, pw, opts.dehyphenate);
            t
        })) {
            Ok(t) => t,
            Err(_) => {
                cache = InterpreterCache::new();
                String::new()
            }
        };
        indexed_pages = indexed_pages.saturating_add(1);
        if !page_text.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&page_text);
        }
    }

    Ok(PdfTextResult {
        text: normalize_fulltext(&combined),
        total_pages,
        indexed_pages,
    })
}

/// Extract structured pages with normalized word boxes, bold flags, and headings.
pub fn extract_structured_pages(
    bytes: &[u8],
    opts: &PdfExtractOptions,
) -> CoreResult<Vec<ExtractedPage>> {
    let pdf = load_pdf(bytes, opts.password.as_deref())?;
    let pages = pdf.pages();
    let (start_idx, end_idx) = page_range_indices(pages.len(), opts.page_range);
    if start_idx >= end_idx {
        return Ok(Vec::new());
    }

    let mut cache = InterpreterCache::new();
    let mut out = Vec::with_capacity(end_idx - start_idx);

    for idx in start_idx..end_idx {
        let page = &pages[idx];
        let extracted = match catch_unwind(AssertUnwindSafe(|| {
            extract_structured_page(&pdf, idx, page, &cache, opts)
        })) {
            Ok(p) => p,
            Err(_) => {
                cache = InterpreterCache::new();
                let (pw, ph) = page.render_dimensions();
                ExtractedPage {
                    page_number: u32::try_from(idx.saturating_add(1)).unwrap_or(u32::MAX),
                    width_pt: pw.max(0.0),
                    height_pt: ph.max(0.0),
                    rotation: rotation_degrees(page.rotation()),
                    text: String::new(),
                    words: Vec::new(),
                    headings: Vec::new(),
                }
            }
        };
        out.push(extracted);
    }

    Ok(out)
}

pub(crate) fn page_range_indices(total: usize, range: Option<(u32, u32)>) -> (usize, usize) {
    match range {
        None => (0, total),
        Some((start, end)) => {
            if start == 0 && end == 0 {
                return (0, 0);
            }
            let s = start.saturating_sub(1) as usize;
            let e = (end as usize).min(total);
            if s >= e { (0, 0) } else { (s, e) }
        }
    }
}

/// JSON wrapper for `extract_pdf_text`, serializing `PdfTextResult` as JSON.
pub fn extract_pdf_text_json(
    bytes: &[u8],
    max_pages: Option<usize>,
    max_chars: Option<usize>,
) -> CoreResult<String> {
    let res = extract_pdf_text(bytes, max_pages, max_chars)?;
    Ok(serde_json::to_string(&res)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_pdf(pages_lines: &[&[&str]]) -> Vec<u8> {
        let page_count = pages_lines.len();
        let mut objs: Vec<String> = Vec::new();
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
        let first_page_id = 4usize;
        let kids: Vec<String> = (0..page_count)
            .map(|i| format!("{} 0 R", first_page_id + i * 2))
            .collect();
        objs.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        ));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

        for (i, lines) in pages_lines.iter().enumerate() {
            let page_id = first_page_id + i * 2;
            let content_id = page_id + 1;
            let tj: String = lines
                .iter()
                .map(|l| format!("({l}) Tj T*"))
                .collect::<Vec<_>>()
                .join(" ");
            let stream = format!("BT /F1 14 Tf 72 720 Td 16 TL {tj} ET");
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"
            ));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }

        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(objs.len());
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objs.len() + 1
        ));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    fn custom_stream_pdf(stream: &[u8], compressed: bool) -> Vec<u8> {
        let (filter, body): (&str, Vec<u8>) = if compressed {
            use std::io::Write;
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(stream).unwrap();
            ("/Filter /FlateDecode ", enc.finish().unwrap())
        } else {
            ("", stream.to_vec())
        };

        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        let objs_prefix: [&[u8]; 3] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ];
        for (i, o) in objs_prefix.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        offsets.push(out.len());
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>\nendobj\n",
        );
        offsets.push(out.len());
        out.extend_from_slice(
            format!("5 0 obj\n<< {filter}/Length {} >>\nstream\n", body.len()).as_bytes(),
        );
        out.extend_from_slice(&body);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    fn build_tagged_pdf(stream: &[u8]) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::new();
        // 1: Catalog, 2: Pages, 3: Font, 4: Page, 5: Content, 6: StructTreeRoot,
        // 7: ParentTree, 8: Document elem, 9: H1 elem
        objs.push("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R /MarkInfo << /Marked true >> >>".to_owned());
        objs.push("<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned());
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
        objs.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /StructParents 0 /Resources << /Font << /F1 3 0 R >> >> >>".to_owned());
        objs.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            String::from_utf8_lossy(stream)
        ));
        objs.push("<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 7 0 R >>".to_owned());
        objs.push("<< /Nums [0 [9 0 R]] >>".to_owned());
        objs.push("<< /Type /StructElem /S /Document /P 6 0 R /K [9 0 R] >>".to_owned());
        objs.push("<< /Type /StructElem /S /H1 /P 8 0 R /Pg 4 0 R /K 0 >>".to_owned());

        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(objs.len());
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objs.len() + 1
        ));
        for off in offsets {
            out.push_str(&format!("{off:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        out.into_bytes()
    }

    fn make_glyph(text: &str, x0: f32, y0: f32, x1: f32, y1: f32, adv: f32, draw_seq: u32) -> GlyphBox {
        GlyphBox {
            text: text.to_owned(),
            x0,
            y0,
            x1,
            y1,
            space: text == " ",
            vertical: false,
            bold: false,
            font: 1,
            adv,
            run: 1,
            draw_seq,
            covered: false,
            mcid: None,
        }
    }

    #[test]
    fn extracts_minimal_valid_pdf() {
        let pdf = tiny_pdf(&[&[
            "Hepatic xenotransplantation outcomes",
            "in the quokka cohort",
        ]]);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert_eq!(res.total_pages, 1);
        assert_eq!(res.indexed_pages, 1);
        assert!(
            res.text.contains("Hepatic xenotransplantation outcomes"),
            "got: {:?}",
            res.text
        );
        assert!(
            res.text.contains("in the quokka cohort"),
            "got: {:?}",
            res.text
        );
    }

    #[test]
    fn respects_max_pages_and_max_chars() {
        let pdf = tiny_pdf(&[
            &["Page one marsupial anatomy"],
            &["Page two platypus habitats"],
            &["Page three wombat burrows"],
        ]);
        let r2 = extract_pdf_text(&pdf, Some(2), None).unwrap();
        assert_eq!(r2.total_pages, 3);
        assert_eq!(r2.indexed_pages, 2);
        assert!(r2.text.contains("marsupial"));
        assert!(r2.text.contains("platypus"));
        assert!(!r2.text.contains("wombat"));

        let r0 = extract_pdf_text(&pdf, Some(0), None).unwrap();
        assert_eq!(r0.total_pages, 3);
        assert_eq!(r0.indexed_pages, 0);
        assert_eq!(r0.text, "");

        let rc = extract_pdf_text(&pdf, None, Some(10)).unwrap();
        assert_eq!(rc.total_pages, 3);
        assert_eq!(rc.indexed_pages, 1);
        assert_eq!(rc.text.chars().count(), 10);
    }

    #[test]
    fn dehyphenates_wrapped_words_but_keeps_numeric_ranges() {
        let pdf = tiny_pdf(&[&[
            "Hepatic xenotrans-",
            "plantation in 2020-",
            "2024 cohorts",
        ]]);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(
            res.text.contains("xenotransplantation"),
            "got: {:?}",
            res.text
        );
        assert!(res.text.contains("2020-\n2024"), "got: {:?}", res.text);
    }

    #[test]
    fn rejects_empty_and_corrupt_pdfs_without_panicking() {
        assert!(matches!(
            extract_pdf_text(b"", None, None),
            Err(CoreError::InvalidInput(_))
        ));
        assert!(matches!(
            extract_pdf_text(b"<!DOCTYPE html><html>not a pdf</html>", None, None),
            Err(CoreError::InvalidInput(_))
        ));
        assert!(matches!(
            extract_pdf_text(b"%PDF-1.4\n%%EOF\n", None, None),
            Err(CoreError::InvalidInput(_))
        ));
        let garbage: Vec<u8> = (0..255u8).collect();
        assert!(matches!(
            extract_pdf_text(&garbage, None, None),
            Err(CoreError::InvalidInput(_))
        ));
    }

    #[test]
    fn json_wrapper_serializes_expected_fields() {
        let pdf = tiny_pdf(&[&["Still alive"]]);
        let json = extract_pdf_text_json(&pdf, None, None).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["total_pages"], 1);
        assert_eq!(v["indexed_pages"], 1);
        assert_eq!(v["text"], "Still alive");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn extracts_demo_article_fixture_pdf() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../gpui-rs/assets/demo-article.pdf"
        );
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("failed to read {path}: {e}"));
        let res = extract_pdf_text(&bytes, Some(2), None).unwrap();
        assert!(res.total_pages >= 2);
        assert_eq!(res.indexed_pages, 2);
        assert!(
            res.text.len() > 200,
            "expected substantial text, got {} chars",
            res.text.len()
        );
    }

    #[test]
    fn sorts_out_of_order_stream_lines_and_handles_tj_spaces() {
        let stream =
            b"BT /F1 12 Tf 72 600 Td (Second line) Tj 1 0 0 1 72 720 Tm [(First) -400 (line)] TJ ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert_eq!(res.text, "First line\nSecond line");
    }

    #[test]
    fn reads_two_column_layout_column_by_column_and_compressed_streams() {
        let mut s = String::from("BT /F1 12 Tf ");
        for i in 0..5 {
            let y = 700 - i * 18;
            s.push_str(&format!(
                "1 0 0 1 72 {y} Tm (Left col line {i}) Tj 1 0 0 1 340 {y} Tm (Right col line {i}) Tj "
            ));
        }
        s.push_str("ET");
        let pdf = custom_stream_pdf(s.as_bytes(), true);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        let left_last = res.text.find("Left col line 4").unwrap();
        let right_first = res.text.find("Right col line 0").unwrap();
        assert!(
            left_last < right_first,
            "expected left column before right column, got:\n{}",
            res.text
        );
    }

    #[test]
    fn excludes_rotated_vertical_margin_stamp_from_body_text() {
        let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Main license line stays clean.) Tj \
                       /F1 8 Tf 0 1 -1 0 592 200 Tm (5Mar2025 15:03:58) Tj ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(
            res.text.contains("Main license line stays clean."),
            "got: {:?}",
            res.text
        );
        assert!(
            !res.text.contains("15:03:58"),
            "rotated margin stamp should be excluded: {:?}",
            res.text
        );
        assert!(
            !res.text.contains("Mar2025"),
            "rotated margin stamp should be excluded: {:?}",
            res.text
        );
    }

    #[test]
    fn separates_superscript_citation_numbers_from_preceding_word() {
        let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (models) Tj \
                       /F1 7 Tf 1 0 0 1 112 705 Tm (15) Tj \
                       /F1 12 Tf 1 0 0 1 124 700 Tm (perform well.) Tj ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(
            !res.text.contains("models15"),
            "superscript should split from word: {:?}",
            res.text
        );
        assert!(res.text.contains("models 15"), "got: {:?}", res.text);
    }

    #[test]
    fn separates_asymmetric_sidebar_from_main_column() {
        let mut s = String::from("BT /F1 10 Tf ");
        for i in 0..5 {
            let y = 680 - i * 16;
            s.push_str(&format!(
                "1 0 0 1 40 {y} Tm (Sidebar note {i}) Tj 1 0 0 1 180 {y} Tm (Main body paragraph line {i} continues here) Tj "
            ));
        }
        s.push_str("ET");
        let pdf = custom_stream_pdf(s.as_bytes(), false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        let sb_last = res.text.find("Sidebar note 4").unwrap();
        let body_first = res.text.find("Main body paragraph line 0").unwrap();
        assert!(
            sb_last < body_first,
            "sidebar and main body must not be interleaved line-by-line:\n{}",
            res.text
        );
    }

    #[test]
    fn cover_filters_occluded_glyphs_and_keeps_text_over_background() {
        // Draw hidden text, cover it with an opaque filled rectangle, then draw visible text on top.
        let stream = b"0 g BT /F1 14 Tf 1 0 0 1 72 700 Tm (SECRET GARBAGE) Tj ET \
                       1 1 1 rg 60 685 220 40 re f \
                       0 g BT /F1 14 Tf 1 0 0 1 72 700 Tm (Clean Title) Tj ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(
            res.text.contains("Clean Title"),
            "visible text over opaque rect must be kept: {:?}",
            res.text
        );
        assert!(
            !res.text.contains("SECRET GARBAGE"),
            "occluded text under subsequent opaque rect must be filtered: {:?}",
            res.text
        );
    }

    #[test]
    fn sperrsatz_recovers_letter_spaced_emphasis_word() {
        let h = 10.0f32;
        let y0 = 100.0;
        let y1 = y0 + h;
        // "Das" (normal) + wide gap (8.0 = 0.8em) + "Sperrsatz" (0.30em inner gaps) + wide gap + "ist"
        let mut glyphs = Vec::new();
        let mut x = 10.0f32;
        for c in ["D", "a", "s"] {
            glyphs.push(make_glyph(c, x, y0, x + 6.0, y1, 0.6, 1));
            x += 6.1; // 0.01em gap
        }
        x += 8.0; // outer gap 0.8em >= 1.8 * 0.3em
        for c in ["S", "p", "e", "r", "r", "s", "a", "t", "z"] {
            glyphs.push(make_glyph(c, x, y0, x + 6.0, y1, 0.6, 2));
            x += 9.0; // 3.0pt gap = 0.30em
        }
        x += 5.0; // total gap from last glyph x1 = 8.0pt = 0.8em
        for c in ["i", "s", "t"] {
            glyphs.push(make_glyph(c, x, y0, x + 5.0, y1, 0.5, 3));
            x += 5.1;
        }

        let words = group_words(&glyphs);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["Das", "Sperrsatz", "ist"]);
    }

    #[test]
    fn tex_even_word_gap_splits_tight_justified_words() {
        // Simulated TeX justified line with 0.01em intra-word gaps and uniform 0.18em word gaps.
        let gaps = [
            0.01, 0.0, 0.02, 0.18, 0.01, 0.0, 0.185, 0.01, 0.02, 0.18, 0.01,
        ];
        let thr = even_word_gap(&gaps, 0.25).expect("expected bimodal TeX gap threshold");
        assert!(thr > 0.10 && thr < 0.18, "unexpected threshold {thr}");

        let h = 10.0f32;
        let y0 = 100.0;
        let y1 = y0 + h;
        let mut glyphs = Vec::new();
        let mut x = 10.0f32;
        // Build "one two three four" with adv=1.4 (giving capped default threshold 0.25)
        // and tight 0.19em word gaps so even_word_gap() must kick in to split the words.
        for (wi, word) in ["one", "two", "three", "four"].iter().enumerate() {
            if wi > 0 {
                x += 1.8; // + 0.1pt trailing = 0.19em word gap
            }
            for ch in word.chars() {
                let s = ch.to_string();
                glyphs.push(make_glyph(&s, x, y0, x + 6.0, y1, 1.4, 1));
                x += 6.1; // 0.01em intra-word
            }
        }
        let words = group_words(&glyphs);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["one", "two", "three", "four"]);
    }

    #[test]
    fn deduplicates_double_struck_faux_bold_glyphs() {
        let mut glyphs = vec![
            make_glyph("A", 10.0, 100.0, 16.0, 110.0, 0.6, 1),
            make_glyph("A", 10.5, 100.0, 16.5, 110.0, 0.6, 2), // 0.05em offset
            make_glyph("B", 17.0, 100.0, 23.0, 110.0, 0.6, 3),
        ];
        deduplicate_double_struck(&mut glyphs);
        assert_eq!(glyphs.len(), 2);
        assert_eq!(glyphs[0].text, "A");
        assert!(glyphs[0].bold, "double-struck glyph must be marked bold");
        assert_eq!(glyphs[1].text, "B");
        assert!(!glyphs[1].bold);
    }

    #[test]
    fn structured_pages_filter_artifacts_and_extract_tagged_headings() {
        let stream = b"/Artifact BMC BT /F1 9 Tf 1 0 0 1 72 760 Tm (Running Header 2026) Tj ET EMC \
                       /H1 << /MCID 0 >> BDC BT /F1 18 Tf 1 0 0 1 72 700 Tm (Introduction) Tj ET EMC \
                       BT /F1 12 Tf 1 0 0 1 72 670 Tm (Body paragraph text.) Tj ET";
        let pdf = build_tagged_pdf(stream);

        let pages = extract_structured_pages(&pdf, &PdfExtractOptions::default()).unwrap();
        assert_eq!(pages.len(), 1);
        let p = &pages[0];
        assert_eq!(p.page_number, 1);
        assert!(!p.text.contains("Running Header 2026"));
        assert!(p.text.contains("Introduction"));
        assert!(p.text.contains("Body paragraph text."));
        assert!(
            p.headings.iter().any(|h| h == "Introduction"),
            "expected tagged H1 heading, got: {:?}",
            p.headings
        );
        assert!(!p.words.is_empty());
        for w in &p.words {
            assert!(w.rect[0] >= 0.0 && w.rect[0] <= 1.0);
            assert!(w.rect[1] >= 0.0 && w.rect[1] <= 1.0);
            assert!(w.rect[2] >= 0.0 && w.rect[0] + w.rect[2] <= 1.0001);
            assert!(w.rect[3] >= 0.0 && w.rect[1] + w.rect[3] <= 1.0001);
        }

        // Keeping artifacts includes the running header.
        let opts_keep = PdfExtractOptions {
            skip_artifacts: false,
            ..Default::default()
        };
        let kept = extract_text_with_options(&pdf, &opts_keep).unwrap();
        assert!(kept.text.contains("Running Header 2026"));
    }

    #[test]
    fn extract_pdf_pages_returns_distinct_per_page_strings_and_respects_limits() {
        let pdf = tiny_pdf(&[
            &["Page one alpha"],
            &["Page two beta"],
            &["Page three gamma"],
        ]);

        let all = extract_pdf_pages(&pdf, None, None).unwrap();
        assert_eq!(all.total_pages, 3);
        assert_eq!(all.indexed_pages, 3);
        assert_eq!(all.pages.len(), 3);
        assert_eq!(all.pages[0], "Page one alpha");
        assert_eq!(all.pages[1], "Page two beta");
        assert_eq!(all.pages[2], "Page three gamma");

        let limited_pages = extract_pdf_pages(&pdf, Some(2), None).unwrap();
        assert_eq!(limited_pages.total_pages, 3);
        assert_eq!(limited_pages.indexed_pages, 2);
        assert_eq!(limited_pages.pages, vec!["Page one alpha", "Page two beta"]);

        let limited_chars = extract_pdf_pages(&pdf, None, Some(20)).unwrap();
        assert_eq!(limited_chars.total_pages, 3);
        let total_joined_chars = limited_chars.pages.join("\u{000C}").chars().count();
        assert!(
            total_joined_chars <= 20,
            "expected <= 20 chars across pages + separators, got {total_joined_chars}"
        );
        assert_eq!(limited_chars.pages[0], "Page one alpha");
        assert_eq!(limited_chars.pages[1], "Page ");

        let zero_pages = extract_pdf_pages(&pdf, Some(0), None).unwrap();
        assert_eq!(zero_pages.total_pages, 3);
        assert_eq!(zero_pages.indexed_pages, 0);
        assert!(zero_pages.pages.is_empty());

        let zero_chars = extract_pdf_pages(&pdf, None, Some(0)).unwrap();
        assert_eq!(zero_chars.total_pages, 3);
        assert_eq!(zero_chars.indexed_pages, 0);
        assert!(zero_chars.pages.is_empty());
    }
}
