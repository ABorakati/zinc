//! Glyphless Type 3 searchable PDF text layer builder.
//!
//! Adapted from `anomalyco/darkline` (`crates/ops/src/edit/scan.rs`, Apache-2.0 / MIT).
//!
//! Emits invisible text (`3 Tr`) wrapped in `q ... BT 3 Tr ... ET Q` positioned in PDF
//! bottom-left user-space points `(0, 0)..(page_width_pt, page_height_pt)`. Pages with more than
//! 254 unique Unicode characters automatically spill into additional `/ZnOcr1`, `/ZnOcr2`, ...
//! Type 3 sub-fonts so CJK and symbol-dense pages are never truncated.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::untangle::trim_same_line_overlaps;
use crate::{OcrWord, is_cjk};

/// Glyph advance in Type 3 glyph space (with `FontMatrix [0.001 0 0 0.001 0 0]`, half an em).
const ADVANCE: f64 = 500.0;
/// Maximum unique character codes per single-byte Type 3 font (`<01>..=<FE>`).
const MAX_CHARS_PER_FONT: usize = 254;
/// Maximum entries per PDF `beginbfchar ... endbfchar` block.
const MAX_BFCHAR_BLOCK: usize = 100;

/// One glyphless Type 3 sub-font resource (up to 254 unique Unicode characters).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Type3FontDef {
    /// PDF font resource name referenced in `content_stream` (e.g. `"ZnOcr0"`, `"ZnOcr1"`).
    pub resource_name: String,
    /// Glyph codes `1..=glyph_count` mapped in `/Encoding` and `/CharProcs` (each charproc `0 0 d0` or `500 0 d0`).
    pub glyph_count: u16,
    /// Ordered Unicode scalar values mapped to glyph codes `1..=glyph_count`.
    pub chars: Vec<char>,
    /// Complete `/ToUnicode` CMap stream bytes (UTF-16BE `beginbfchar` blocks supporting full Unicode & surrogate pairs).
    pub to_unicode_cmap: Vec<u8>,
}

/// Self-contained glyphless Type 3 PDF text layer specification for one page, ready to be
/// embedded into a PDF by `zn-pdf-annot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Type3TextLayer {
    /// Glyph codes `1..=glyph_count` mapped in `/Encoding` and `/CharProcs` for the primary font.
    pub glyph_count: u16,
    /// Complete `/ToUnicode` CMap stream bytes for the primary font (UTF-16BE `beginbfchar` blocks).
    pub to_unicode_cmap: Vec<u8>,
    /// All glyphless Type 3 sub-fonts referenced by `content_stream` (1 font when `<= 254` unique
    /// characters, multiple `/ZnOcr0`, `/ZnOcr1`, ... fonts when `> 254` unique characters).
    pub fonts: Vec<Type3FontDef>,
    /// Invisible `q ... BT 3 Tr ... ET Q` content stream bytes positioned in PDF user-space points
    /// (bottom-left origin `(0, 0)` to `(page_width_pt, page_height_pt)`).
    pub content_stream: Vec<u8>,
}

#[derive(Clone, Copy)]
struct PdfPoint {
    x: f64,
    y: f64,
}

impl PdfPoint {
    fn sub(self, o: Self) -> (f64, f64) {
        (self.x - o.x, self.y - o.y)
    }
}

struct PlacedWord {
    bl: PdfPoint,
    br: PdfPoint,
    tl: PdfPoint,
    text: String,
}

struct WordSpace {
    at: PdfPoint,
    dir: (f64, f64),
    size: f64,
    width: f64,
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Build a UTF-16BE `/ToUnicode` CMap stream for `chars` (codes `0x01..=0xFE`).
fn build_to_unicode_cmap(chars: &[char]) -> Vec<u8> {
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespacerange\n\
         <00> <FF>\n\
         endcodespacerange\n",
    );
    for (block, chunk) in chars.chunks(MAX_BFCHAR_BLOCK).enumerate() {
        let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
        for (i, ch) in chunk.iter().enumerate() {
            let code = block * MAX_BFCHAR_BLOCK + i + 1;
            let mut units = [0u16; 2];
            let hex: String = ch
                .encode_utf16(&mut units)
                .iter()
                .map(|u| format!("{u:04X}"))
                .collect();
            let _ = writeln!(cmap, "<{code:02X}> <{hex}>");
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    cmap.into_bytes()
}

fn word_space(a: &PlacedWord, b: &PlacedWord) -> Option<WordSpace> {
    let along = a.br.sub(a.bl);
    let width = along.0.hypot(along.1);
    let up = a.tl.sub(a.bl);
    let height = up.0.hypot(up.1);
    let b_along = b.br.sub(b.bl);
    let b_width = b_along.0.hypot(b_along.1);
    if !(width > 0.01 && height > 0.01 && b_width > 0.01) {
        return None;
    }
    let u = (along.0 / width, along.1 / width);
    let dot = u.0 * (b_along.0 / b_width) + u.1 * (b_along.1 / b_width);
    if dot < 0.95 {
        return None;
    }
    let rel = |p: PdfPoint| {
        let d = p.sub(a.bl);
        (d.0 * u.0 + d.1 * u.1, d.0 * -u.1 + d.1 * u.0)
    };
    let (b0, across) = rel(b.bl);
    let (b1, _) = rel(b.br);
    if across.abs() > 0.5 * height {
        return None;
    }
    let right_of = (b0 + b1) * 0.5 > width * 0.5;
    let (left, right, l_start, l_end, r_start) = if right_of {
        (a, b, 0.0, width, b0)
    } else {
        (b, a, b0, b1, 0.0)
    };
    let gap = r_start - l_end;
    if gap > 3.0 * height {
        return None;
    }
    if left.text.chars().last().is_some_and(is_cjk)
        && right.text.chars().next().is_some_and(is_cjk)
    {
        return None;
    }
    let l_last = l_end - (l_end - l_start) / left.text.chars().count().max(1) as f64;
    if r_start <= l_last {
        return None;
    }
    let at_dist = if gap > 0.02 {
        (l_end + r_start) * 0.5
    } else {
        (l_last + r_start) * 0.5
    };
    Some(WordSpace {
        at: PdfPoint {
            x: a.bl.x + u.0 * at_dist + up.0 * 0.2,
            y: a.bl.y + u.1 * at_dist + up.1 * 0.2,
        },
        dir: u,
        size: height,
        width: gap.clamp(0.01, 0.25 * height),
    })
}

/// Build a font-free glyphless Type 3 searchable PDF text layer from recognized `OcrWord`s
/// for a page of size `(page_width_pt, page_height_pt)` in PDF points.
pub fn build_type3_ocr_layer(
    page_width_pt: f64,
    page_height_pt: f64,
    image_width_px: u32,
    image_height_px: u32,
    words: &[OcrWord],
) -> Type3TextLayer {
    let mut cleaned: Vec<OcrWord> = words
        .iter()
        .filter(|w| !w.text.trim().is_empty())
        .cloned()
        .collect();
    if cleaned.is_empty()
        || image_width_px == 0
        || image_height_px == 0
        || !(page_width_pt > 0.0 && page_height_pt > 0.0)
    {
        return Type3TextLayer {
            glyph_count: 0,
            to_unicode_cmap: Vec::new(),
            fonts: Vec::new(),
            content_stream: Vec::new(),
        };
    }

    // Ensure consecutive same-line boxes do not overlap before computing glyph widths.
    let mut line_start = 0usize;
    while line_start < cleaned.len() {
        let mut line_end = line_start + 1;
        while line_end < cleaned.len() && cleaned[line_end].line_index == cleaned[line_start].line_index {
            line_end += 1;
        }
        trim_same_line_overlaps(&mut cleaned[line_start..line_end]);
        line_start = line_end;
    }

    let sx = page_width_pt / f64::from(image_width_px);
    let sy = page_height_pt / f64::from(image_height_px);
    let to_pdf = |p: [f64; 2]| PdfPoint {
        x: p[0] * sx,
        y: page_height_pt - p[1] * sy,
    };

    let placed: Vec<PlacedWord> = cleaned
        .iter()
        .map(|w| PlacedWord {
            tl: to_pdf(w.pixel_quad[0]),
            br: to_pdf(w.pixel_quad[2]),
            bl: to_pdf(w.pixel_quad[3]),
            text: w.text.clone(),
        })
        .collect();

    let gaps: Vec<Option<WordSpace>> = placed
        .windows(2)
        .map(|pair| word_space(&pair[0], &pair[1]))
        .collect();

    // Assign 1-byte glyph codes `<01>..=<FE>` across one or more Type 3 sub-fonts.
    let mut codes: BTreeMap<char, (usize, u8)> = BTreeMap::new();
    let mut font_chars: Vec<Vec<char>> = Vec::new();
    let mut intern = |c: char| {
        if let std::collections::btree_map::Entry::Vacant(entry) = codes.entry(c) {
            if font_chars.last().is_none_or(|f| f.len() >= MAX_CHARS_PER_FONT) {
                font_chars.push(Vec::new());
            }
            let f_idx = font_chars.len() - 1;
            font_chars[f_idx].push(c);
            entry.insert((f_idx, font_chars[f_idx].len() as u8));
        }
    };

    for w in &placed {
        for c in w.text.chars() {
            intern(c);
        }
    }
    if gaps.iter().any(Option::is_some) {
        intern(' ');
    }

    let fonts: Vec<Type3FontDef> = font_chars
        .into_iter()
        .enumerate()
        .map(|(idx, chars)| Type3FontDef {
            resource_name: format!("ZnOcr{idx}"),
            glyph_count: chars.len() as u16,
            to_unicode_cmap: build_to_unicode_cmap(&chars),
            chars,
        })
        .collect();

    let mut stream = String::from("q\nBT\n3 Tr\n");
    for (i, w) in placed.iter().enumerate() {
        if i > 0
            && let Some(space) = &gaps[i - 1]
            && let Some(&(f_idx, code)) = codes.get(&' ')
        {
            let (ux, uy) = space.dir;
            let tz = 100.0 * space.width / (ADVANCE / 1000.0 * space.size);
            let _ = writeln!(
                stream,
                "{} {} {} {} {} {} Tm {} Tz /{} {} Tf <{code:02X}> Tj",
                fmt_num(ux),
                fmt_num(uy),
                fmt_num(-uy),
                fmt_num(ux),
                fmt_num(space.at.x),
                fmt_num(space.at.y),
                fmt_num(tz),
                fonts[f_idx].resource_name,
                fmt_num(space.size),
            );
        }

        let along = w.br.sub(w.bl);
        let up = w.tl.sub(w.bl);
        let width = along.0.hypot(along.1);
        let height = up.0.hypot(up.1);
        if !(width > 0.01 && height > 0.01) {
            continue;
        }
        let n_chars = w.text.chars().count().max(1) as f64;
        let tz = 100.0 * width / (n_chars * ADVANCE / 1000.0 * height);
        let (ux, uy) = (along.0 / width, along.1 / width);
        let x0 = w.bl.x + up.0 * 0.2;
        let y0 = w.bl.y + up.1 * 0.2;
        let _ = writeln!(
            stream,
            "{} {} {} {} {} {} Tm {} Tz",
            fmt_num(ux),
            fmt_num(uy),
            fmt_num(-uy),
            fmt_num(ux),
            fmt_num(x0),
            fmt_num(y0),
            fmt_num(tz),
        );

        let mut run: Option<(usize, String)> = None;
        for c in w.text.chars() {
            let Some(&(f_idx, code)) = codes.get(&c) else {
                continue;
            };
            match &mut run {
                Some((rf, hex)) if *rf == f_idx => {
                    let _ = write!(hex, "{code:02X}");
                }
                _ => {
                    if let Some((rf, hex)) = run.take() {
                        let _ = writeln!(
                            stream,
                            "/{} {} Tf <{hex}> Tj",
                            fonts[rf].resource_name,
                            fmt_num(height),
                        );
                    }
                    run = Some((f_idx, format!("{code:02X}")));
                }
            }
        }
        if let Some((rf, hex)) = run {
            let _ = writeln!(
                stream,
                "/{} {} Tf <{hex}> Tj",
                fonts[rf].resource_name,
                fmt_num(height),
            );
        }
    }
    stream.push_str("ET\nQ\n");

    let (glyph_count, to_unicode_cmap) = fonts
        .first()
        .map(|f| (f.glyph_count, f.to_unicode_cmap.clone()))
        .unwrap_or((0, Vec::new()));

    Type3TextLayer {
        glyph_count,
        to_unicode_cmap,
        fonts,
        content_stream: stream.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_word(text: &str, x0: f64, y0: f64, x1: f64, y1: f64, line_index: u32) -> OcrWord {
        OcrWord {
            text: text.to_string(),
            pixel_quad: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            norm_rect: [0.0; 4],
            confidence: 0.99,
            line_index,
        }
    }

    #[test]
    fn builds_valid_cmap_for_ascii_latin_and_emoji_surrogate_pairs() {
        let words = vec![
            mk_word("Café", 10.0, 20.0, 80.0, 44.0, 0),
            mk_word("😀", 90.0, 20.0, 114.0, 44.0, 0),
        ];
        let layer = build_type3_ocr_layer(612.0, 792.0, 612, 792, &words);
        let cmap = String::from_utf8(layer.to_unicode_cmap).expect("CMap must be UTF-8");
        let stream = String::from_utf8(layer.content_stream).expect("content stream must be UTF-8");

        assert!(cmap.contains("beginbfchar"));
        assert!(cmap.contains("endbfchar"));
        // U+00E9 ('é') and U+1F600 ('😀' -> UTF-16BE D83DDE00).
        assert!(cmap.contains("<00E9>"), "missing accented Latin entry in CMap:\n{cmap}");
        assert!(cmap.contains("<D83DDE00>"), "missing emoji surrogate pair in CMap:\n{cmap}");
        assert!(stream.starts_with("q\nBT\n3 Tr\n"));
        assert!(stream.ends_with("ET\nQ\n"));
        assert!(stream.contains("/ZnOcr0 "));
    }

    #[test]
    fn splits_more_than_300_distinct_cjk_chars_without_truncation() {
        // 320 unique CJK Unified Ideographs (U+4E00..U+4F3F).
        let cjk: String = (0x4E00u32..0x4E00 + 320)
            .filter_map(char::from_u32)
            .collect();
        let words = vec![mk_word(&cjk, 10.0, 10.0, 500.0, 30.0, 0)];
        let layer = build_type3_ocr_layer(612.0, 792.0, 612, 792, &words);

        assert!(layer.fonts.len() >= 2, "expected multiple Type 3 sub-fonts for 320 chars");
        let total_glyphs: usize = layer.fonts.iter().map(|f| f.glyph_count as usize).sum();
        assert_eq!(total_glyphs, 320, "all 320 unique CJK characters must be preserved");
        assert!(layer.fonts.iter().all(|f| f.glyph_count <= MAX_CHARS_PER_FONT as u16));

        let stream = String::from_utf8(layer.content_stream).unwrap();
        assert!(stream.contains("/ZnOcr0 "));
        assert!(stream.contains("/ZnOcr1 "));
    }
}
