//! Pure-Rust PDF text-layer extraction via `hayro-syntax` and `hayro-interpret`.
//!
//! Uses a custom `hayro_interpret::Device` that captures glyph runs without any
//! rasterization, groups glyphs into words using per-font adaptive spacing,
//! sorts lines/columns into reading order, and cleans up line-break hyphens and
//! whitespace for full-text indexing. Works on native targets and
//! `wasm32-unknown-unknown`.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, TransformExt, interpret_page,
};
use hayro_syntax::Pdf;
use hayro_syntax::page::Page;
use kurbo::{Affine, BezPath, Point, Rect, Shape};
use serde::Serialize;

use zn_base::error::{CoreError, CoreResult};

/// Result of extracting text from a PDF document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PdfTextResult {
    pub text: String,
    pub total_pages: u32,
    pub indexed_pages: u32,
}

#[derive(Clone)]
struct GlyphBox {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    space: bool,
    vertical: bool,
    font: u128,
    adv: f32,
    run: u32,
}

struct TextCollector {
    glyphs: Vec<GlyphBox>,
    run: u32,
}

const UNITS_PER_EM: f64 = 1000.0;

impl<'a> Device<'a> for TextCollector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _mode: &DrawMode) {
        self.run += 1;
        for glyph in run.glyphs() {
            self.push_glyph(glyph, props.transform * glyph.transform());
        }
    }
}

impl TextCollector {
    fn push_glyph(&mut self, glyph: &Glyph<'_>, m: Affine) {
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

        let (font, raw_adv) = match glyph {
            Glyph::Outline(o) => (o.identifier().font_key(), o.advance_width()),
            Glyph::Type3(_) => (0, None),
        };
        let adv = raw_adv.filter(|a| *a > 0.0).map(f64::from);
        let adv_em = adv.map_or(0.0, |a| (a / UNITS_PER_EM) as f32);

        let origin = m * Point::new(0.0, 0.0);
        let x_tip = m * Point::new(1.0, 0.0);
        let vertical = (x_tip.y - origin.y).abs() > (x_tip.x - origin.x).abs() * 1.5;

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
                    font,
                    adv: adv_em,
                    run: self.run,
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
            |acc, c| Rect::new(acc.x0.min(c.x), acc.y0.min(c.y), acc.x1.max(c.x), acc.y1.max(c.y)),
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
            font,
            adv: adv_em,
            run: self.run,
        });
    }
}

#[derive(Clone)]
struct Word {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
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

fn median(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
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

fn group_words(glyphs: &[GlyphBox]) -> Vec<Word> {
    const DEFAULT_THR: f32 = 0.12;
    let thr = font_thresholds(glyphs);

    let mut run_gaps: HashMap<u32, Vec<f32>> = HashMap::new();
    {
        let mut prev: Option<&GlyphBox> = None;
        for g in glyphs {
            if g.space {
                prev = None;
                continue;
            }
            if let Some(p) = prev.filter(|p| p.run == g.run) {
                let lh = (g.y1 - g.y0).max(p.y1 - p.y0).max(0.5);
                if ((g.y0 + g.y1) / 2.0 - (p.y0 + p.y1) / 2.0).abs() <= lh * 0.6 && g.x0 >= p.x0 {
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

    for g in glyphs {
        if g.space {
            if let Some(w) = cur.take() {
                words.push(w);
            }
            continue;
        }
        let h = (g.y1 - g.y0).max(0.5);
        let mut brk = false;
        if let Some((px0, py0, px1, py1, p_vert)) = prev {
            let ph_ = (py1 - py0).max(0.5);
            let lh = h.max(ph_);
            let cy_diff = ((g.y0 + g.y1) * 0.5 - (py0 + py1) * 0.5).abs();
            let new_line = cy_diff > lh * 0.6;
            // Split superscript/subscript spans (smaller glyph shifted off the line baseline)
            // while keeping same-baseline small-caps intact.
            let size_jump = h < ph_ * 0.78 || ph_ < h * 0.78;
            let script_break =
                size_jump && (cy_diff >= lh * 0.18 || (py1 - g.y1).abs() >= lh * 0.22);
            let gap = g.x0 - px1;
            let base = thr.get(&g.font).copied().unwrap_or(DEFAULT_THR);
            let track = tracking
                .get(&g.run)
                .copied()
                .filter(|t| *t > base * 0.6)
                .unwrap_or(0.0);
            if new_line
                || g.vertical != p_vert
                || script_break
                || gap > lh * (base + track)
                || g.x0 < px0 - lh * 0.1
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
            }
            None => {
                cur = Some(Word {
                    text: g.text.clone(),
                    x0: g.x0,
                    y0: g.y0,
                    x1: g.x1,
                    y1: g.y1,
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
    text: String,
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
    // Running stats of the current (last) line, so membership is O(1) per word.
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
        for w in &g {
            let trimmed = w.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(trimmed);
        }
        if !text.is_empty() {
            lines.push(Line { cy, h, x0, x1, text });
        }
    }
    lines
}

/// Find a clean vertical column or sidebar gutter across `[0.18..0.82] * page_width`.
/// Supports both symmetric 2-column articles and asymmetric 1-column + sidebar layouts.
fn detect_column_split(words: &[Word], page_width: f32) -> Option<f32> {
    if words.len() < 12 || !page_width.is_finite() || page_width <= 0.0 {
        return None;
    }
    let mut hs: Vec<f32> = words.iter().map(Word::h).collect();
    let body_h = median(&mut hs).unwrap_or(10.0).max(4.0);
    let min_gap = (body_h * 1.25).max(page_width * 0.018);
    let mid = page_width * 0.5;

    // Group words into approximate Y-rows to verify a real horizontal whitespace gutter exists
    // on rows where both left and right sides have content.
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

    let mut best: Option<(usize, f32, f32)> = None; // (crossings, score, x)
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

/// Emit lines into `out`, handling line-break de-hyphenation and whitespace.
fn append_lines(lines: &[Line], out: &mut String) {
    for line in lines {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(trimmed);
            continue;
        }

        // De-hyphenate wrapped words: `<alpha>-` (or soft hyphen) followed by lowercase `<alpha>`.
        let next_first = trimmed.chars().next();
        let last_ch = out.chars().last();
        let should_dehyphenate = match (last_ch, next_first) {
            (Some('\u{00AD}'), Some(next)) if next.is_alphabetic() => true,
            (Some('-'), Some(next)) if next.is_lowercase() => {
                let before_hyphen = out[..out.len() - 1].chars().last();
                before_hyphen.is_some_and(char::is_alphabetic)
            }
            _ => false,
        };

        if should_dehyphenate {
            out.pop();
            out.push_str(trimmed);
        } else {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }
}

/// Order words by reading order (detecting two-column bands when present while
/// keeping full-width headers/abstracts intact) and render page text.
fn format_page_words(words: Vec<Word>, page_width: f32) -> String {
    if words.is_empty() {
        return String::new();
    }

    let Some(split_x) = detect_column_split(&words, page_width) else {
        let lines = build_lines(words);
        let mut out = String::new();
        append_lines(&lines, &mut out);
        return out;
    };

    // Partition into horizontal bands: words that cross `split_x` force a
    // full-width band around their Y range; regions strictly between spanning
    // rows that have >= 4 distinct lines on BOTH sides are emitted left-column
    // then right-column.
    let all_lines = build_lines(words.clone());
    let spanning_ys: Vec<(f32, f32)> = all_lines
        .iter()
        .filter(|l| l.x0 < split_x && l.x1 > split_x)
        .filter(|l| {
            // Confirm an individual word actually crosses `split_x` on this line,
            // rather than two separate column lines merged across the gutter.
            words
                .iter()
                .any(|w| (w.cy() - l.cy).abs() <= l.h && w.x0 < split_x && w.x1 > split_x)
        })
        .map(|l| (l.cy - l.h, l.cy + l.h))
        .collect();

    if spanning_ys.is_empty() {
        let (left, right): (Vec<Word>, Vec<Word>) =
            words.into_iter().partition(|w| (w.x0 + w.x1) * 0.5 < split_x);
        let left_lines = build_lines(left);
        let right_lines = build_lines(right);
        if left_lines.len() >= 3 && right_lines.len() >= 3 {
            let mut out = String::new();
            append_lines(&left_lines, &mut out);
            if !out.is_empty() && !right_lines.is_empty() {
                out.push('\n');
            }
            append_lines(&right_lines, &mut out);
            return out;
        }
        let mut out = String::new();
        append_lines(&all_lines, &mut out);
        return out;
    }

    // Split page vertically around spanning bands.
    let mut cuts: Vec<(f32, f32)> = spanning_ys;
    cuts.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut out = String::new();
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
            let (left, right): (Vec<Word>, Vec<Word>) =
                between.iter().cloned().partition(|w| (w.x0 + w.x1) * 0.5 < split_x);
            let left_lines = build_lines(left);
            let right_lines = build_lines(right);
            if !out.is_empty() {
                out.push('\n');
            }
            if left_lines.len() >= 3 && right_lines.len() >= 3 {
                append_lines(&left_lines, &mut out);
                if !out.is_empty() {
                    out.push('\n');
                }
                append_lines(&right_lines, &mut out);
            } else {
                let merged = build_lines(between);
                append_lines(&merged, &mut out);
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
                if !out.is_empty() {
                    out.push('\n');
                }
                append_lines(&band_lines, &mut out);
            }
            prev_y = band_bot;
        }
    }
    out
}

fn extract_page_text<'a>(page: &Page<'a>, cache: &InterpreterCache<'a>) -> String {
    let (pw, ph) = page.render_dimensions();
    if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
        return String::new();
    }
    let initial = page.initial_transform(true).to_kurbo();
    let mut ctx = Context::new(
        initial,
        Rect::new(0.0, 0.0, pw as f64, ph as f64),
        cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut collector = TextCollector {
        glyphs: Vec::new(),
        run: 0,
    };
    interpret_page(page, &mut ctx, &mut collector);
    // Drop 90°/270°-rotated vertical margin stamps (e.g. publisher download timestamps).
    collector.glyphs.retain(|g| {
        if !g.vertical {
            return true;
        }
        let cx = (g.x0 + g.x1) * 0.5;
        cx >= pw * 0.085 && cx <= pw * 0.915
    });
    let words = group_words(&collector.glyphs);
    format_page_words(words, pw)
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

/// Extract plain text from PDF bytes using `hayro-syntax` + `hayro-interpret`.
///
/// Never rasterizes pages; guards against corrupt, truncated, or encrypted PDFs
/// by returning `CoreError::InvalidInput`.
pub fn extract_pdf_text(
    bytes: &[u8],
    max_pages: Option<usize>,
    max_chars: Option<usize>,
) -> CoreResult<PdfTextResult> {
    if bytes.is_empty() {
        return Err(CoreError::InvalidInput("empty PDF input".to_owned()));
    }

    let owned = bytes.to_vec();
    let pdf = match catch_unwind(AssertUnwindSafe(|| Pdf::new(owned))) {
        Ok(Ok(pdf)) => pdf,
        Ok(Err(hayro_syntax::LoadPdfError::Decryption(e))) => {
            return Err(CoreError::InvalidInput(format!("encrypted PDF: {e:?}")));
        }
        Ok(Err(hayro_syntax::LoadPdfError::Invalid)) => {
            return Err(CoreError::InvalidInput("invalid or corrupt PDF".to_owned()));
        }
        Err(_) => {
            return Err(CoreError::InvalidInput("corrupt PDF caused parser panic".to_owned()));
        }
    };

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

    /// Build a minimal valid PDF matching `tinyPdf` in `core/test/extract/extract.test.ts`.
    fn tiny_pdf(pages_lines: &[&[&str]]) -> Vec<u8> {
        let page_count = pages_lines.len();
        let mut objs: Vec<String> = Vec::new();
        // 1: Catalog, 2: Pages, 3: Font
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

    #[test]
    fn extracts_minimal_valid_pdf() {
        let pdf = tiny_pdf(&[&[
            "Hepatic xenotransplantation outcomes",
            "in the quokka cohort",
        ]]);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert_eq!(res.total_pages, 1);
        assert_eq!(res.indexed_pages, 1);
        assert!(res.text.contains("Hepatic xenotransplantation outcomes"), "got: {:?}", res.text);
        assert!(res.text.contains("in the quokka cohort"), "got: {:?}", res.text);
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
        assert!(res.text.contains("xenotransplantation"), "got: {:?}", res.text);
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
        // Arbitrary binary garbage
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
        let bytes = std::fs::read(path)
            .unwrap_or_else(|e| panic!("failed to read {path}: {e}"));
        let res = extract_pdf_text(&bytes, Some(2), None).unwrap();
        assert!(res.total_pages >= 2);
        assert_eq!(res.indexed_pages, 2);
        assert!(res.text.len() > 200, "expected substantial text, got {} chars", res.text.len());
    }

    fn custom_stream_pdf(stream: &[u8], compressed: bool) -> Vec<u8> {
        let (filter, body): (&str, Vec<u8>) = if compressed {
            use std::io::Write;
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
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
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[test]
    fn sorts_out_of_order_stream_lines_and_handles_tj_spaces() {
        let stream = b"BT /F1 12 Tf 72 600 Td (Second line) Tj 1 0 0 1 72 720 Tm [(First) -400 (line)] TJ ET";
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
        assert!(left_last < right_first, "expected left column before right column, got:\n{}", res.text);
    }

    #[test]
    fn excludes_rotated_vertical_margin_stamp_from_body_text() {
        // Horizontal body line + 90-degree rotated download stamp in right margin (x = 590 of 612).
        let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Main license line stays clean.) Tj \
                       /F1 8 Tf 0 1 -1 0 592 200 Tm (5Mar2025 15:03:58) Tj ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(res.text.contains("Main license line stays clean."), "got: {:?}", res.text);
        assert!(!res.text.contains("15:03:58"), "rotated margin stamp should be excluded: {:?}", res.text);
        assert!(!res.text.contains("Mar2025"), "rotated margin stamp should be excluded: {:?}", res.text);
    }

    #[test]
    fn separates_superscript_citation_numbers_from_preceding_word() {
        // 12pt "models" at y=700 followed immediately by 7pt superscript "15" raised +5pt at y=705.
        let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (models) Tj \
                       /F1 7 Tf 1 0 0 1 112 705 Tm (15) Tj \
                       /F1 12 Tf 1 0 0 1 124 700 Tm (perform well.) Tj ET";
        let pdf = custom_stream_pdf(stream, false);
        let res = extract_pdf_text(&pdf, None, None).unwrap();
        assert!(!res.text.contains("models15"), "superscript should split from word: {:?}", res.text);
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
}
