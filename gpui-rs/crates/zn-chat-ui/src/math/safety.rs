//! Input normalization, AST safety limits, and dark/light contrast adjustments for formulas.

use gpui::{Hsla, SharedString};
use ratex_parser::parse_node::{ArrayTag, Measurement, ParseNode, ProofBranch};
use ratex_types::{
    color::Color,
    display_item::{DisplayItem, DisplayList},
};

/// Maximum raw LaTeX input length accepted before parsing.
pub(crate) const MAX_TEX_BYTES: usize = 4096;
/// Maximum AST nesting depth accepted before layout.
pub(crate) const MAX_AST_DEPTH: usize = 48;
/// Maximum total AST nodes accepted before layout.
pub(crate) const MAX_AST_NODES: usize = 4096;
/// Maximum array/matrix rows, columns, and cells accepted before layout.
pub(crate) const MAX_ARRAY_ROWS: usize = 40;
pub(crate) const MAX_ARRAY_COLS: usize = 24;
pub(crate) const MAX_ARRAY_CELLS: usize = 256;
/// Maximum safe dimensions (in em) for rules, kerns, raises, and spacing before layout.
pub(crate) const MAX_RULE_WIDTH_EM: f64 = 40.0;
pub(crate) const MAX_RULE_HEIGHT_EM: f64 = 12.0;
pub(crate) const MAX_RULE_SHIFT_EM: f64 = 12.0;
pub(crate) const MAX_KERN_EM: f64 = 20.0;
pub(crate) const MAX_RAISE_EM: f64 = 10.0;
pub(crate) const MAX_ROW_GAP_EM: f64 = 8.0;
pub(crate) const MAX_BAR_SIZE_EM: f64 = 2.0;
pub(crate) const MAX_ARRAYSTRETCH: f64 = 4.0;
/// Maximum laid-out formula box size (in em) accepted before generating display items.
pub(crate) const MAX_LAYOUT_WIDTH_EM: f64 = 160.0;
pub(crate) const MAX_LAYOUT_HEIGHT_EM: f64 = 48.0;
/// Maximum drawing items accepted in one display list.
pub(crate) const MAX_DISPLAY_ITEMS: usize = 8192;
/// Minimum WCAG contrast ratio for explicit formula colors against their background.
const MIN_CONTRAST_RATIO: f32 = 3.5;
/// Target WCAG contrast ratio when adjusting a low-contrast explicit color.
const TARGET_CONTRAST_RATIO: f32 = 4.5;
/// Maximum characters kept in a screen-reader label.
const MAX_A11Y_LABEL_CHARS: usize = 512;

/// Rejects empty or oversized input, strips control/bidi characters, and normalizes common
/// assistant-written LaTeX commands that RaTeX does not define natively.
pub(crate) fn prepare_source(raw: &str) -> Result<String, ()> {
    if raw.len() > MAX_TEX_BYTES {
        return Err(());
    }
    let cleaned = strip_unsafe_chars(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err(());
    }
    let normalized = normalize_common_latex(trimmed);
    if normalized.trim().is_empty() || normalized.len() > MAX_TEX_BYTES {
        return Err(());
    }
    Ok(normalized)
}

/// Builds a clean screen-reader label containing the formula source.
pub(crate) fn a11y_label(raw: &str) -> SharedString {
    let cleaned = strip_unsafe_chars(raw);
    let mut out = String::with_capacity(cleaned.len().min(MAX_A11Y_LABEL_CHARS));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in cleaned.chars() {
        if count >= MAX_A11Y_LABEL_CHARS {
            break;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
        } else {
            out.push(ch);
            prev_space = false;
            count += 1;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.into()
}

fn strip_unsafe_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let drop = matches!(
            ch,
            '\u{0000}'..='\u{0008}'
                | '\u{000B}'..='\u{000C}'
                | '\u{000E}'..='\u{001F}'
                | '\u{007F}'..='\u{009F}'
                | '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        );
        if !drop {
            out.push(ch);
        }
    }
    out
}

/// Normalizes a small set of LaTeX commands assistants often emit (such as `\label{...}`,
/// `\mbox{...}`, `eqnarray`, `multline`, `flalign`) without touching escaped backslashes.
fn normalize_common_latex(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                out.push_str("\\\\");
                i += 2;
                continue;
            }
            let rest = &input[i..];
            if let Some(after_label) = strip_command_with_brace_arg(rest, "\\label") {
                i = input.len() - after_label.len();
                continue;
            }
            if let Some(after_mbox) = strip_command_prefix(rest, "\\mbox") {
                out.push_str("\\text");
                i = input.len() - after_mbox.len();
                continue;
            }
            if let Some((replacement, consumed)) = normalize_env_tag(rest) {
                out.push_str(replacement);
                i += consumed;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_command_prefix<'a>(s: &'a str, cmd: &str) -> Option<&'a str> {
    let after = s.strip_prefix(cmd)?;
    let next = after.chars().next();
    if next.is_some_and(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(after)
}

fn strip_command_with_brace_arg<'a>(s: &'a str, cmd: &str) -> Option<&'a str> {
    let after = strip_command_prefix(s, cmd)?;
    let trimmed = after.trim_start_matches([' ', '\t']);
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(&trimmed[i..]);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn normalize_env_tag(s: &str) -> Option<(&'static str, usize)> {
    const MAP: &[(&str, &str)] = &[
        ("\\begin{eqnarray*}", "\\begin{aligned}"),
        ("\\end{eqnarray*}", "\\end{aligned}"),
        ("\\begin{eqnarray}", "\\begin{aligned}"),
        ("\\end{eqnarray}", "\\end{aligned}"),
        ("\\begin{multline*}", "\\begin{gathered}"),
        ("\\end{multline*}", "\\end{gathered}"),
        ("\\begin{multline}", "\\begin{gathered}"),
        ("\\end{multline}", "\\end{gathered}"),
        ("\\begin{flalign*}", "\\begin{align*}"),
        ("\\end{flalign*}", "\\end{align*}"),
        ("\\begin{flalign}", "\\begin{align}"),
        ("\\end{flalign}", "\\end{align}"),
    ];
    for &(from, to) in MAP {
        if s.starts_with(from) {
            return Some((to, from.len()));
        }
    }
    None
}

/// Validates limits and neutralizes unsafe nodes (`\href`, `\url`, `\html*`, `\includegraphics`,
/// oversized `\rule`, `\kern`, `\raisebox`, and giant arrays) before layout runs.
pub(crate) fn sanitize_ast(nodes: &mut [ParseNode]) -> Result<(), ()> {
    let mut count = 0usize;
    sanitize_list(nodes, 0, &mut count)
}

fn sanitize_list(nodes: &mut [ParseNode], depth: usize, count: &mut usize) -> Result<(), ()> {
    if depth > MAX_AST_DEPTH {
        return Err(());
    }
    for node in nodes.iter_mut() {
        sanitize_node(node, depth + 1, count)?;
    }
    Ok(())
}

fn sanitize_node(node: &mut ParseNode, depth: usize, count: &mut usize) -> Result<(), ()> {
    if depth > MAX_AST_DEPTH {
        return Err(());
    }
    *count = count.saturating_add(1);
    if *count > MAX_AST_NODES {
        return Err(());
    }

    match node {
        ParseNode::Href { mode, body, .. } | ParseNode::Html { mode, body, .. } => {
            let mut inner = std::mem::take(body);
            sanitize_list(&mut inner, depth + 1, count)?;
            *node = ParseNode::OrdGroup {
                mode: *mode,
                body: inner,
                semisimple: Some(true),
                loc: None,
            };
        }
        ParseNode::HtmlMathMl { mode, html, .. } => {
            let mut inner = std::mem::take(html);
            sanitize_list(&mut inner, depth + 1, count)?;
            *node = ParseNode::OrdGroup {
                mode: *mode,
                body: inner,
                semisimple: Some(true),
                loc: None,
            };
        }
        ParseNode::Url { mode, .. }
        | ParseNode::IncludeGraphics { mode, .. }
        | ParseNode::Raw { mode, .. } => {
            *node = ParseNode::OrdGroup {
                mode: *mode,
                body: Vec::new(),
                semisimple: Some(true),
                loc: None,
            };
        }
        ParseNode::Rule {
            shift,
            width,
            height,
            ..
        } => {
            let w = measurement_em(width)?;
            let h = measurement_em(height)?;
            if w < 0.0 || h < 0.0 || w > MAX_RULE_WIDTH_EM || h > MAX_RULE_HEIGHT_EM {
                return Err(());
            }
            if let Some(s) = shift {
                let sv = measurement_em(s)?;
                if sv.abs() > MAX_RULE_SHIFT_EM {
                    return Err(());
                }
            }
        }
        ParseNode::Kern { dimension, .. } => {
            let em = measurement_em(dimension)?;
            if em.abs() > MAX_KERN_EM {
                return Err(());
            }
        }
        ParseNode::RaiseBox { dy, body, .. } => {
            let em = measurement_em(dy)?;
            if em.abs() > MAX_RAISE_EM {
                return Err(());
            }
            sanitize_node(body, depth + 1, count)?;
        }
        ParseNode::Cr { size, .. } => {
            if let Some(s) = size {
                let em = measurement_em(s)?;
                if em.abs() > MAX_ROW_GAP_EM {
                    return Err(());
                }
            }
        }
        ParseNode::GenFrac {
            numer,
            denom,
            bar_size,
            ..
        } => {
            if let Some(s) = bar_size {
                let em = measurement_em(s)?;
                if em < 0.0 || em > MAX_BAR_SIZE_EM {
                    return Err(());
                }
            }
            sanitize_node(numer, depth + 1, count)?;
            sanitize_node(denom, depth + 1, count)?;
        }
        ParseNode::Array {
            body,
            row_gaps,
            arraystretch,
            tags,
            ..
        } => {
            if !arraystretch.is_finite() || *arraystretch <= 0.0 || *arraystretch > MAX_ARRAYSTRETCH
            {
                return Err(());
            }
            if body.len() > MAX_ARRAY_ROWS {
                return Err(());
            }
            let mut cells = 0usize;
            for row in body.iter_mut() {
                if row.len() > MAX_ARRAY_COLS {
                    return Err(());
                }
                cells = cells.saturating_add(row.len());
                if cells > MAX_ARRAY_CELLS {
                    return Err(());
                }
                sanitize_list(row, depth + 1, count)?;
            }
            for gap in row_gaps.iter().flatten() {
                let em = measurement_em(gap)?;
                if em.abs() > MAX_ROW_GAP_EM {
                    return Err(());
                }
            }
            if let Some(tag_list) = tags {
                for tag in tag_list.iter_mut() {
                    if let ArrayTag::Explicit(nodes) = tag {
                        sanitize_list(nodes, depth + 1, count)?;
                    }
                }
            }
        }
        ParseNode::OrdGroup { body, .. }
        | ParseNode::OperatorName { body, .. }
        | ParseNode::Text { body, .. }
        | ParseNode::Color { body, .. }
        | ParseNode::Styling { body, .. }
        | ParseNode::Sizing { body, .. }
        | ParseNode::LeftRight { body, .. }
        | ParseNode::Phantom { body, .. }
        | ParseNode::MClass { body, .. }
        | ParseNode::HBox { body, .. }
        | ParseNode::Pmb { body, .. } => {
            sanitize_list(body, depth + 1, count)?;
        }
        ParseNode::Tag { body, tag, .. } => {
            sanitize_list(body, depth + 1, count)?;
            sanitize_list(tag, depth + 1, count)?;
        }
        ParseNode::Op { body, .. } => {
            if let Some(b) = body {
                sanitize_list(b, depth + 1, count)?;
            }
        }
        ParseNode::SupSub { base, sup, sub, .. } => {
            if let Some(b) = base {
                sanitize_node(b, depth + 1, count)?;
            }
            if let Some(s) = sup {
                sanitize_node(s, depth + 1, count)?;
            }
            if let Some(s) = sub {
                sanitize_node(s, depth + 1, count)?;
            }
        }
        ParseNode::Sqrt { body, index, .. } => {
            sanitize_node(body, depth + 1, count)?;
            if let Some(idx) = index {
                sanitize_node(idx, depth + 1, count)?;
            }
        }
        ParseNode::Accent { base, .. }
        | ParseNode::AccentUnder { base, .. }
        | ParseNode::HorizBrace { base, .. } => {
            sanitize_node(base, depth + 1, count)?;
        }
        ParseNode::Font { body, .. }
        | ParseNode::Overline { body, .. }
        | ParseNode::Underline { body, .. }
        | ParseNode::VPhantom { body, .. }
        | ParseNode::Smash { body, .. }
        | ParseNode::Enclose { body, .. }
        | ParseNode::Lap { body, .. }
        | ParseNode::VCenter { body, .. } => {
            sanitize_node(body, depth + 1, count)?;
        }
        ParseNode::XArrow { body, below, .. } => {
            sanitize_node(body, depth + 1, count)?;
            if let Some(b) = below {
                sanitize_node(b, depth + 1, count)?;
            }
        }
        ParseNode::MathChoice {
            display,
            text,
            script,
            scriptscript,
            ..
        } => {
            sanitize_list(display, depth + 1, count)?;
            sanitize_list(text, depth + 1, count)?;
            sanitize_list(script, depth + 1, count)?;
            sanitize_list(scriptscript, depth + 1, count)?;
        }
        ParseNode::Environment { name_group, .. } => {
            sanitize_node(name_group, depth + 1, count)?;
        }
        ParseNode::CdLabel { label, .. } => {
            sanitize_node(label, depth + 1, count)?;
        }
        ParseNode::CdLabelParent { fragment, .. } => {
            sanitize_node(fragment, depth + 1, count)?;
        }
        ParseNode::CdArrow {
            label_above,
            label_below,
            ..
        } => {
            if let Some(a) = label_above {
                sanitize_node(a, depth + 1, count)?;
            }
            if let Some(b) = label_below {
                sanitize_node(b, depth + 1, count)?;
            }
        }
        ParseNode::ProofTree { tree, .. } => {
            sanitize_proof_branch(tree, depth + 1, count)?;
        }
        ParseNode::Size { value, .. } => {
            let _ = measurement_em(value)?;
        }
        ParseNode::Infix { size, .. } => {
            if let Some(s) = size {
                let em = measurement_em(s)?;
                if em.abs() > MAX_BAR_SIZE_EM {
                    return Err(());
                }
            }
        }
        ParseNode::Atom { .. }
        | ParseNode::MathOrd { .. }
        | ParseNode::TextOrd { .. }
        | ParseNode::OpToken { .. }
        | ParseNode::AccentToken { .. }
        | ParseNode::SpacingNode { .. }
        | ParseNode::ColorToken { .. }
        | ParseNode::DelimSizing { .. }
        | ParseNode::LeftRightRight { .. }
        | ParseNode::Middle { .. }
        | ParseNode::Internal { .. }
        | ParseNode::Verb { .. }
        | ParseNode::NoNumber { .. } => {}
    }

    Ok(())
}

fn sanitize_proof_branch(
    branch: &mut ProofBranch,
    depth: usize,
    count: &mut usize,
) -> Result<(), ()> {
    if depth > MAX_AST_DEPTH {
        return Err(());
    }
    sanitize_list(&mut branch.conclusion, depth + 1, count)?;
    if let Some(l) = &mut branch.left_label {
        sanitize_list(l, depth + 1, count)?;
    }
    if let Some(r) = &mut branch.right_label {
        sanitize_list(r, depth + 1, count)?;
    }
    for premise in &mut branch.premises {
        sanitize_proof_branch(premise, depth + 1, count)?;
    }
    Ok(())
}

/// Converts a TeX measurement to approximate em units (assuming 10pt design size, matching KaTeX).
fn measurement_em(m: &Measurement) -> Result<f64, ()> {
    if !m.number.is_finite() {
        return Err(());
    }
    let scale = match m.unit.as_str() {
        "em" => 1.0,
        "ex" => 0.431,
        "mu" => 1.0 / 18.0,
        "pt" => 0.1,
        "px" => 0.1,
        "pc" => 1.2,
        "in" => 7.227,
        "cm" => 2.845,
        "mm" => 0.2845,
        "bp" => 0.1004,
        "dd" => 0.107,
        "cc" => 1.284,
        "nd" => 0.1066,
        "nc" => 1.28,
        "sp" => 0.1 / 65536.0,
        _ => return Err(()),
    };
    let val = m.number * scale;
    if !val.is_finite() {
        return Err(());
    }
    Ok(val)
}

pub(crate) fn hsla_to_ratex_color(c: Hsla) -> Color {
    let rgb = c.to_rgb();
    Color::new(rgb.r, rgb.g, rgb.b, rgb.a)
}

pub(crate) fn hsla_to_rgba_u32(c: Hsla) -> u32 {
    let rgb = c.to_rgb();
    let r = (rgb.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgb.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgb.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    let a = (rgb.a.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 24) | (g << 16) | (b << 8) | a
}

/// Ensures explicit colors in a formula (such as `\color{black}` on dark themes) keep readable
/// contrast against their effective background.
pub(crate) fn ensure_contrast(list: &mut DisplayList, default_fg: Color, bg: Color) {
    let mut rects: Vec<(f64, f64, f64, f64, Color)> = Vec::new();
    for item in &mut list.items {
        match item {
            DisplayItem::Rect {
                x,
                y,
                width,
                height,
                color,
            } => {
                rects.push((*x, *y, *x + *width, *y + *height, *color));
            }
            DisplayItem::GlyphPath { x, y, color, .. } => {
                if !colors_close(*color, default_fg) {
                    let eff_bg = enclosing_rect_color(&rects, *x, *y).unwrap_or(bg);
                    *color = readable_color(*color, default_fg, eff_bg);
                }
            }
            DisplayItem::Line { x, y, color, .. } => {
                if !colors_close(*color, default_fg) {
                    let eff_bg = enclosing_rect_color(&rects, *x, *y).unwrap_or(bg);
                    *color = readable_color(*color, default_fg, eff_bg);
                }
            }
            DisplayItem::Path { x, y, color, .. } => {
                if !colors_close(*color, default_fg) {
                    let eff_bg = enclosing_rect_color(&rects, *x, *y).unwrap_or(bg);
                    *color = readable_color(*color, default_fg, eff_bg);
                }
            }
        }
    }
}

fn enclosing_rect_color(rects: &[(f64, f64, f64, f64, Color)], x: f64, y: f64) -> Option<Color> {
    for &(x0, y0, x1, y1, color) in rects.iter().rev() {
        if x >= x0 - 0.15 && x <= x1 + 0.15 && y >= y0 - 0.15 && y <= y1 + 0.15 {
            return Some(color);
        }
    }
    None
}

fn colors_close(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 0.01
        && (a.g - b.g).abs() < 0.01
        && (a.b - b.b).abs() < 0.01
        && (a.a - b.a).abs() < 0.01
}

fn relative_luminance(c: Color) -> f32 {
    fn channel(v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

pub(crate) fn contrast_ratio(a: Color, b: Color) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn readable_color(fg: Color, default_fg: Color, bg: Color) -> Color {
    if contrast_ratio(fg, bg) >= MIN_CONTRAST_RATIO {
        return fg;
    }
    let (h, s, l) = rgb_to_hsl(fg.r, fg.g, fg.b);
    let bg_lum = relative_luminance(bg);
    let light_ink_needed = bg_lum < 0.35;

    // Achromatic or near-gray colors (like \color{black} on dark or \color{white} on light)
    // snap cleanly to the theme ink when that gives good contrast.
    if s < 0.08 {
        if contrast_ratio(default_fg, bg) >= TARGET_CONTRAST_RATIO {
            return Color::new(default_fg.r, default_fg.g, default_fg.b, fg.a);
        }
        return if light_ink_needed {
            Color::new(0.92, 0.94, 0.97, fg.a)
        } else {
            Color::new(0.10, 0.12, 0.16, fg.a)
        };
    }

    // Preserve hue and saturation, shifting lightness away from the background until readable.
    let mut lo = if light_ink_needed { l } else { 0.05 };
    let mut hi = if light_ink_needed { 0.95 } else { l };
    let mut best = if light_ink_needed {
        hsl_to_color(h, s, hi, fg.a)
    } else {
        hsl_to_color(h, s, lo, fg.a)
    };
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let cand = hsl_to_color(h, s, mid, fg.a);
        if contrast_ratio(cand, bg) >= TARGET_CONTRAST_RATIO {
            best = cand;
            if light_ink_needed {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if light_ink_needed {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let r = r.clamp(0.0, 1.0);
    let g = g.clamp(0.0, 1.0);
    let b = b.clamp(0.0, 1.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = 0.5 * (max + min);
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h, s, l)
}

fn hsl_to_color(h: f32, s: f32, l: f32, a: f32) -> Color {
    if s < 1e-6 {
        return Color::new(l, l, l, a);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    Color::new(hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0), a)
}
