//! Standard PDF `/AP << /N ... >>` Form XObject appearance stream generator.
//!
//! Generates self-contained appearance streams for all supported annotation
//! subtypes so external PDF viewers (Preview, Acrobat, Chrome, Edge, PDFium,
//! MuPDF, Hayro) render annotations identically without relying on custom
//! metadata.
//!
//! Highlights use `/ExtGState` with `/BM /Multiply` and `0.45` opacity; `/Ink`
//! strokes with 3 or more points are converted from Catmull-Rom splines into
//! smooth cubic Bézier (`c`) curves.

use std::fmt::Write as _;

use crate::read::PdfObject;

/// Kappa constant for 4-segment cubic Bézier ellipse approximation (`4*(sqrt(2)-1)/3`).
const KAPPA: f64 = 0.552_284_75;

/// Input geometry for building an annotation's `/AP /N` Form XObject stream.
#[derive(Debug, Clone)]
pub struct AppearanceSpec<'a> {
    pub subtype: &'a str,
    /// Bounding box in PDF page user-space coordinates `[x0, y0, x1, y1]`.
    pub bounds: [f64; 4],
    /// Individual rects (for text markups like Highlight, Underline, Squiggly, StrikeOut).
    pub rects: &'a [[f64; 4]],
    /// Ink or vertex paths in flat `[x0, y0, x1, y1, ...]` PDF user-space coords.
    pub paths: &'a [Vec<f64>],
    /// Stroke width in points.
    pub stroke_width: f64,
    /// RGB color in `0.0..=1.0`.
    pub color: [f64; 3],
    /// Font size in points (for `/FreeText` and `/Stamp`).
    pub font_size: f64,
    /// Rotation in degrees (for `/FreeText`).
    pub rotation: i32,
    /// Text content (for `/FreeText` and `/Stamp`).
    pub text: &'a str,
    /// True when rendering an arrow variant of `/Line`.
    pub is_arrow: bool,
}

/// Build an uncompressed `/Type /XObject /Subtype /Form` appearance stream object.
///
/// Leaving tiny appearance streams uncompressed guarantees broad viewer
/// compatibility and direct inspectability (encryption is applied by the
/// writer when the target PDF is encrypted).
pub(crate) fn build_appearance_stream(spec: &AppearanceSpec<'_>) -> PdfObject {
    let bx0 = spec.bounds[0];
    let by0 = spec.bounds[1];
    let w = (spec.bounds[2] - spec.bounds[0]).max(1.0);
    let h = (spec.bounds[3] - spec.bounds[1]).max(1.0);
    let local = |x: f64, y: f64| (x - bx0, y - by0);

    let [r, g, b] = spec.color;
    let mut ops = String::with_capacity(256);
    let mut resources: Vec<(String, PdfObject)> = Vec::new();

    match spec.subtype {
        "Highlight" => {
            resources.push((
                "ExtGState".to_owned(),
                PdfObject::Dict(vec![(
                    "GS0".to_owned(),
                    PdfObject::Dict(vec![
                        ("Type".to_owned(), PdfObject::Name("ExtGState".to_owned())),
                        ("CA".to_owned(), PdfObject::Real(0.45)),
                        ("ca".to_owned(), PdfObject::Real(0.45)),
                        ("BM".to_owned(), PdfObject::Name("Multiply".to_owned())),
                        ("AIS".to_owned(), PdfObject::Bool(false)),
                    ]),
                )]),
            ));
            let _ = writeln!(ops, "q\n/GS0 gs\n{} {} {} rg", f3(r), f3(g), f3(b));
            for rect in spec.rects {
                let (x0, y0) = local(rect[0], rect[1]);
                let rw = (rect[2] - rect[0]).max(0.5);
                let rh = (rect[3] - rect[1]).max(0.5);
                let _ = writeln!(ops, "{} {} {} {} re", f2(x0), f2(y0), f2(rw), f2(rh));
            }
            ops.push_str("f\nQ\n");
        }
        "Underline" => {
            let _ = writeln!(ops, "q\n{} {} {} RG 1 J", f3(r), f3(g), f3(b));
            for rect in spec.rects {
                let rh = (rect[3] - rect[1]).max(1.0);
                let lw = (rh / 14.0).max(0.75);
                let (x0, y0) = local(rect[0], rect[1] + rh * 0.08);
                let (x1, _) = local(rect[2], rect[1]);
                let _ = writeln!(ops, "{} w\n{} {} m {} {} l S", f2(lw), f2(x0), f2(y0), f2(x1), f2(y0));
            }
            ops.push_str("Q\n");
        }
        "StrikeOut" => {
            let _ = writeln!(ops, "q\n{} {} {} RG 1 J", f3(r), f3(g), f3(b));
            for rect in spec.rects {
                let rh = (rect[3] - rect[1]).max(1.0);
                let lw = (rh / 14.0).max(0.75);
                let (x0, ym) = local(rect[0], (rect[1] + rect[3]) * 0.5);
                let (x1, _) = local(rect[2], ym);
                let _ = writeln!(ops, "{} w\n{} {} m {} {} l S", f2(lw), f2(x0), f2(ym), f2(x1), f2(ym));
            }
            ops.push_str("Q\n");
        }
        "Squiggly" => {
            let _ = writeln!(ops, "q\n{} {} {} RG 1 J 1 j", f3(r), f3(g), f3(b));
            for rect in spec.rects {
                let rh = (rect[3] - rect[1]).max(1.0);
                let lw = (rh / 16.0).clamp(0.6, 1.4);
                let amp = (rh * 0.09).clamp(0.7, 1.8);
                let step = (amp * 2.2).max(2.0);
                let (x0, yb) = local(rect[0], rect[1] + rh * 0.12);
                let (x1, _) = local(rect[2], yb);
                let _ = writeln!(ops, "{} w", f2(lw));
                let _ = writeln!(ops, "{} {} m", f2(x0), f2(yb));
                let mut x = x0 + step;
                let mut up = true;
                while x < x1 {
                    let y = if up { yb + amp } else { yb - amp };
                    let _ = writeln!(ops, "{} {} l", f2(x), f2(y));
                    x += step;
                    up = !up;
                }
                let _ = writeln!(ops, "{} {} l S", f2(x1), f2(yb));
            }
            ops.push_str("Q\n");
        }
        "Text" => {
            // 20x20 folded-corner sticky note / speech icon scaled to Form BBox.
            let sx = w / 20.0;
            let sy = h / 20.0;
            let pt = |px: f64, py: f64| (px * sx, py * sy);
            let _ = writeln!(
                ops,
                "q\n{} {} {} rg 0.2 0.2 0.2 RG {} w 1 j",
                f3(r),
                f3(g),
                f3(b),
                f2((0.6 * sx.min(sy)).max(0.4))
            );
            let p0 = pt(2.0, 2.0);
            let p1 = pt(18.0, 2.0);
            let p2 = pt(18.0, 14.0);
            let p3 = pt(14.0, 18.0);
            let p4 = pt(2.0, 18.0);
            let _ = writeln!(
                ops,
                "{} {} m {} {} l {} {} l {} {} l {} {} l h B",
                f2(p0.0), f2(p0.1),
                f2(p1.0), f2(p1.1),
                f2(p2.0), f2(p2.1),
                f2(p3.0), f2(p3.1),
                f2(p4.0), f2(p4.1),
            );
            // Folded corner triangle + 3 text lines
            let f0 = pt(14.0, 18.0);
            let f1 = pt(14.0, 14.0);
            let f2p = pt(18.0, 14.0);
            let _ = writeln!(
                ops,
                "{} {} m {} {} l {} {} l S",
                f2(f0.0), f2(f0.1), f2(f1.0), f2(f1.1), f2(f2p.0), f2(f2p.1)
            );
            for line_y in [11.5, 8.5, 5.5] {
                let a = pt(5.0, line_y);
                let z = pt(15.0, line_y);
                let _ = writeln!(ops, "{} {} m {} {} l S", f2(a.0), f2(a.1), f2(z.0), f2(z.1));
            }
            ops.push_str("Q\n");
        }
        "Square" => {
            let sw = spec.stroke_width.max(0.5);
            let inset = sw * 0.5;
            let rw = (w - sw).max(0.5);
            let rh = (h - sw).max(0.5);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w 0 j\n{} {} {} {} re S\nQ",
                f3(r), f3(g), f3(b), f2(sw),
                f2(inset), f2(inset), f2(rw), f2(rh)
            );
        }
        "Circle" => {
            let sw = spec.stroke_width.max(0.5);
            let rx = ((w - sw) * 0.5).max(0.5);
            let ry = ((h - sw) * 0.5).max(0.5);
            let cx = w * 0.5;
            let cy = h * 0.5;
            let _ = writeln!(ops, "q\n{} {} {} RG {} w", f3(r), f3(g), f3(b), f2(sw));
            emit_ellipse(&mut ops, cx, cy, rx, ry);
            ops.push_str("S\nQ\n");
        }
        "Ink" => {
            let sw = spec.stroke_width.max(0.5);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} {} {} rg {} w 1 J 1 j",
                f3(r), f3(g), f3(b),
                f3(r), f3(g), f3(b),
                f2(sw)
            );
            for path in spec.paths {
                let pts: Vec<(f64, f64)> = path
                    .chunks_exact(2)
                    .map(|p| local(p[0], p[1]))
                    .collect();
                match pts.len() {
                    0 => {}
                    1 => {
                        let rad = (sw * 0.5).max(0.5);
                        emit_ellipse(&mut ops, pts[0].0, pts[0].1, rad, rad);
                        ops.push_str("f\n");
                    }
                    2 => {
                        let _ = writeln!(
                            ops,
                            "{} {} m {} {} l S",
                            f2(pts[0].0), f2(pts[0].1), f2(pts[1].0), f2(pts[1].1)
                        );
                    }
                    _ => {
                        emit_catmull_rom_spline(&mut ops, &pts);
                        ops.push_str("S\n");
                    }
                }
            }
            ops.push_str("Q\n");
        }
        "FreeText" => {
            resources.push((
                "Font".to_owned(),
                PdfObject::Dict(vec![("F1".to_owned(), helvetica_font_dict())]),
            ));
            let font_size = spec.font_size.clamp(6.0, 72.0);
            let pad = 2.0;
            let avail_w = (w - 2.0 * pad).max(font_size);
            let lines = wrap_text_approx(spec.text, font_size, avail_w);
            let leading = font_size * 1.2;
            let _ = writeln!(ops, "q");
            if spec.rotation.rem_euclid(360) != 0 {
                let rad = (spec.rotation as f64).to_radians();
                let (c, s) = (rad.cos(), rad.sin());
                let (cx, cy) = (w * 0.5, h * 0.5);
                let _ = writeln!(
                    ops,
                    "1 0 0 1 {} {} cm {} {} {} {} 0 0 cm 1 0 0 1 {} {} cm",
                    f2(cx), f2(cy),
                    f3(c), f3(s), f3(-s), f3(c),
                    f2(-cx), f2(-cy)
                );
            }
            let _ = writeln!(
                ops,
                "BT\n/F1 {} Tf\n{} {} {} rg\n{} TL",
                f2(font_size), f3(r), f3(g), f3(b), f2(leading)
            );
            let start_y = (h - pad - font_size * 0.85).max(0.0);
            let _ = writeln!(ops, "{} {} Td", f2(pad), f2(start_y));
            for (i, line) in lines.iter().enumerate() {
                if i > 0 {
                    ops.push_str("T*\n");
                }
                let _ = writeln!(ops, "({}) Tj", escape_pdf_literal(line));
            }
            ops.push_str("ET\nQ\n");
        }
        "Line" => {
            let sw = spec.stroke_width.max(0.5);
            let (p0, p1) = if let Some(first) = spec.paths.first().filter(|p| p.len() >= 4) {
                (local(first[0], first[1]), local(first[2], first[3]))
            } else {
                ((sw, sw), ((w - sw).max(sw), (h - sw).max(sw)))
            };
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w 1 J 1 j\n{} {} m {} {} l S",
                f3(r), f3(g), f3(b), f2(sw),
                f2(p0.0), f2(p0.1), f2(p1.0), f2(p1.1)
            );
            if spec.is_arrow {
                let dx = p0.0 - p1.0;
                let dy = p0.1 - p1.1;
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                let (ux, uy) = (dx / len, dy / len);
                let head = (sw * 4.0).max(8.0);
                let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
                let w1 = (p1.0 + head * (ux * c - uy * s), p1.1 + head * (ux * s + uy * c));
                let w2 = (p1.0 + head * (ux * c + uy * s), p1.1 + head * (-ux * s + uy * c));
                let _ = writeln!(
                    ops,
                    "{} {} m {} {} l {} {} l S",
                    f2(w1.0), f2(w1.1), f2(p1.0), f2(p1.1), f2(w2.0), f2(w2.1)
                );
            }
            ops.push_str("Q\n");
        }
        "Polygon" | "PolyLine" => {
            let sw = spec.stroke_width.max(0.5);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w 1 J 1 j",
                f3(r), f3(g), f3(b), f2(sw)
            );
            for path in spec.paths {
                let pts: Vec<(f64, f64)> = path
                    .chunks_exact(2)
                    .map(|p| local(p[0], p[1]))
                    .collect();
                if let Some((&first, rest)) = pts.split_first() {
                    let _ = writeln!(ops, "{} {} m", f2(first.0), f2(first.1));
                    for p in rest {
                        let _ = writeln!(ops, "{} {} l", f2(p.0), f2(p.1));
                    }
                    if spec.subtype == "Polygon" {
                        ops.push_str("h S\n");
                    } else {
                        ops.push_str("S\n");
                    }
                }
            }
            ops.push_str("Q\n");
        }
        "Stamp" => {
            resources.push((
                "Font".to_owned(),
                PdfObject::Dict(vec![("F1".to_owned(), helvetica_font_dict())]),
            ));
            let sw = spec.stroke_width.max(1.5);
            let inset = sw * 0.5;
            let label = if spec.text.trim().is_empty() {
                "STAMP"
            } else {
                spec.text.trim()
            };
            let fs = (h * 0.45).clamp(7.0, 24.0);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w\n{} {} {} {} re S\nBT /F1 {} Tf {} {} {} rg {} {} Td ({}) Tj ET\nQ",
                f3(r), f3(g), f3(b), f2(sw),
                f2(inset), f2(inset), f2((w - sw).max(0.5)), f2((h - sw).max(0.5)),
                f2(fs), f3(r), f3(g), f3(b),
                f2(sw + 4.0), f2(((h - fs) * 0.5 + fs * 0.15).max(1.0)),
                escape_pdf_literal(label)
            );
        }
        "Caret" => {
            let sw = spec.stroke_width.max(1.0);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w 1 J 1 j\n{} {} m {} {} l {} {} l S\nQ",
                f3(r), f3(g), f3(b), f2(sw),
                f2(sw * 0.5), f2(sw * 0.5),
                f2(w * 0.5), f2((h - sw * 0.5).max(1.0)),
                f2((w - sw * 0.5).max(1.0)), f2(sw * 0.5)
            );
        }
        _ => {
            let sw = spec.stroke_width.max(0.5);
            let _ = writeln!(
                ops,
                "q\n{} {} {} RG {} w\n0 0 {} {} re S\nQ",
                f3(r), f3(g), f3(b), f2(sw), f2(w), f2(h)
            );
        }
    }

    let data = ops.into_bytes();
    let dict = vec![
        ("Type".to_owned(), PdfObject::Name("XObject".to_owned())),
        ("Subtype".to_owned(), PdfObject::Name("Form".to_owned())),
        ("FormType".to_owned(), PdfObject::Int(1)),
        (
            "BBox".to_owned(),
            PdfObject::Array(vec![
                PdfObject::Real(0.0),
                PdfObject::Real(0.0),
                PdfObject::Real(w),
                PdfObject::Real(h),
            ]),
        ),
        (
            "Matrix".to_owned(),
            PdfObject::Array(vec![
                PdfObject::Int(1),
                PdfObject::Int(0),
                PdfObject::Int(0),
                PdfObject::Int(1),
                PdfObject::Int(0),
                PdfObject::Int(0),
            ]),
        ),
        ("Resources".to_owned(), PdfObject::Dict(resources)),
        ("Length".to_owned(), PdfObject::Int(data.len() as i64)),
    ];
    PdfObject::Stream { dict, data }
}

/// Convert a polyline of `>= 3` points into smooth uniform Catmull-Rom cubic Bézier (`c`) curves.
fn emit_catmull_rom_spline(out: &mut String, pts: &[(f64, f64)]) {
    if pts.len() < 2 {
        return;
    }
    let _ = writeln!(out, "{} {} m", f2(pts[0].0), f2(pts[0].1));
    let n = pts.len();
    for i in 0..n - 1 {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < n { pts[i + 2] } else { pts[n - 1] };

        let c1x = p1.0 + (p2.0 - p0.0) / 6.0;
        let c1y = p1.1 + (p2.1 - p0.1) / 6.0;
        let c2x = p2.0 - (p3.0 - p1.0) / 6.0;
        let c2y = p2.1 - (p3.1 - p1.1) / 6.0;

        let _ = writeln!(
            out,
            "{} {} {} {} {} {} c",
            f2(c1x), f2(c1y),
            f2(c2x), f2(c2y),
            f2(p2.0), f2(p2.1)
        );
    }
}

/// Emit a closed 4-segment cubic Bézier ellipse centered at `(cx, cy)` with radii `(rx, ry)`.
fn emit_ellipse(out: &mut String, cx: f64, cy: f64, rx: f64, ry: f64) {
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    let _ = writeln!(out, "{} {} m", f2(cx + rx), f2(cy));
    let _ = writeln!(
        out,
        "{} {} {} {} {} {} c",
        f2(cx + rx), f2(cy + ky), f2(cx + kx), f2(cy + ry), f2(cx), f2(cy + ry)
    );
    let _ = writeln!(
        out,
        "{} {} {} {} {} {} c",
        f2(cx - kx), f2(cy + ry), f2(cx - rx), f2(cy + ky), f2(cx - rx), f2(cy)
    );
    let _ = writeln!(
        out,
        "{} {} {} {} {} {} c",
        f2(cx - rx), f2(cy - ky), f2(cx - kx), f2(cy - ry), f2(cx), f2(cy - ry)
    );
    let _ = writeln!(
        out,
        "{} {} {} {} {} {} c h",
        f2(cx + kx), f2(cy - ry), f2(cx + rx), f2(cy - ky), f2(cx + rx), f2(cy)
    );
}

fn helvetica_font_dict() -> PdfObject {
    PdfObject::Dict(vec![
        ("Type".to_owned(), PdfObject::Name("Font".to_owned())),
        ("Subtype".to_owned(), PdfObject::Name("Type1".to_owned())),
        (
            "BaseFont".to_owned(),
            PdfObject::Name("Helvetica".to_owned()),
        ),
        (
            "Encoding".to_owned(),
            PdfObject::Name("WinAnsiEncoding".to_owned()),
        ),
    ])
}

/// Approximate Helvetica word wrap for `/FreeText` Form XObject generation.
fn wrap_text_approx(text: &str, font_size: f64, max_width: f64) -> Vec<String> {
    let char_width = font_size * 0.52;
    let max_chars = ((max_width / char_width).floor() as usize).max(1);
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut current = String::new();
        for word in para.split_whitespace() {
            if current.is_empty() {
                if word.chars().count() <= max_chars {
                    current.push_str(word);
                } else {
                    for ch in word.chars() {
                        if current.chars().count() >= max_chars {
                            lines.push(std::mem::take(&mut current));
                        }
                        current.push(ch);
                    }
                }
            } else if current.chars().count() + 1 + word.chars().count() <= max_chars {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(std::mem::take(&mut current));
                for ch in word.chars() {
                    if current.chars().count() >= max_chars {
                        lines.push(std::mem::take(&mut current));
                    }
                    current.push(ch);
                }
            }
        }
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' => {}
            '\n' => out.push(' '),
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            c if (0xA0..=0xFF).contains(&(c as u32)) => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            _ => out.push('?'),
        }
    }
    out
}

fn f2(v: f64) -> String {
    let s = format!("{v:.2}");
    let t = s.trim_end_matches('0').trim_end_matches('.');
    if t.is_empty() || t == "-0" {
        "0".to_owned()
    } else {
        t.to_owned()
    }
}

fn f3(v: f64) -> String {
    let s = format!("{v:.3}");
    let t = s.trim_end_matches('0').trim_end_matches('.');
    if t.is_empty() || t == "-0" {
        "0".to_owned()
    } else {
        t.to_owned()
    }
}
