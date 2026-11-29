//! CSS colours as Zotero notes store them: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`,
//! `rgb()` / `rgba()`, `hsl()` / `hsla()` and a few names.

use gpui::{Hsla, Rgba, hsla};

pub fn parse(s: &str) -> Option<Hsla> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        return hex_color(hex);
    }
    if let Some(args) = func_args(&s, &["rgba", "rgb"]) {
        let v = numbers(args, 3)?;
        let a = v.get(3).copied().unwrap_or(1.0);
        return Some(Rgba { r: v[0] / 255., g: v[1] / 255., b: v[2] / 255., a }.into());
    }
    if let Some(args) = func_args(&s, &["hsla", "hsl"]) {
        let v = numbers(args, 3)?;
        let a = v.get(3).copied().unwrap_or(1.0);
        return Some(hsla((v[0] / 360.).rem_euclid(1.0), (v[1] / 100.).clamp(0., 1.), (v[2] / 100.).clamp(0., 1.), a.clamp(0., 1.)));
    }
    let hex = match s.as_str() {
        "black" => "000000",
        "white" => "ffffff",
        "red" => "ff0000",
        "green" => "008000",
        "blue" => "0000ff",
        "yellow" => "ffff00",
        "orange" => "ffa500",
        "purple" => "800080",
        "gray" | "grey" => "808080",
        "transparent" => "00000000",
        _ => return None,
    };
    hex_color(hex)
}

fn hex_color(hex: &str) -> Option<Hsla> {
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let full: String = match hex.len() {
        3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => hex.to_string(),
        _ => return None,
    };
    let byte = |i: usize| u8::from_str_radix(&full[i..i + 2], 16).ok().map(|v| v as f32 / 255.);
    let a = if full.len() == 8 { byte(6)? } else { 1.0 };
    Some(Rgba { r: byte(0)?, g: byte(2)?, b: byte(4)?, a }.into())
}

fn func_args<'a>(s: &'a str, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|n| s.strip_prefix(n)?.trim_start().strip_prefix('(')?.strip_suffix(')'))
}

/// At least `min` numbers separated by commas, spaces or `/`; `%` and `deg` are dropped.
fn numbers(args: &str, min: usize) -> Option<Vec<f32>> {
    let v: Vec<f32> = args
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.trim_end_matches('%').trim_end_matches("deg").parse::<f32>().ok())
        .collect::<Option<_>>()?;
    (v.len() >= min).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_css_colours() {
        let rgba = |s: &str| Rgba::from(parse(s).unwrap());
        assert!((rgba("#f00").r - 1.0).abs() < 0.01);
        assert!((rgba("#ff666680").a - 0.5).abs() < 0.01);
        assert!((rgba("rgb(0, 128, 255)").b - 1.0).abs() < 0.01);
        assert!((rgba("rgba(255, 0, 0, 0.28)").a - 0.28).abs() < 0.01);
        assert!((rgba("hsl(120, 100%, 50%)").g - 1.0).abs() < 0.01);
        assert!((rgba("Red").r - 1.0).abs() < 0.01);
        assert!(parse("nonsense").is_none());
        assert!(parse("#12345").is_none());
        assert!(parse("#gggggg").is_none());
    }
}
