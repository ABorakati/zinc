#![allow(dead_code)]
//! A small CSSOM for the `style` attributes of a note: what `element.style.getPropertyValue(...)` answers when ProseMirror's
//! parse rules read a style, and what `element.style.cssText = ...` writes (`name: value;` joined by a space, colours as
//! `rgb()`). Only the properties Zotero's schema reads or writes are modelled; others are kept as written.

#[derive(Clone, Debug, Default)]
pub struct Style {
    /// Declarations as the CSSOM keeps them (a shorthand stays one declaration).
    decls: Vec<(String, String)>,
}

impl Style {
    pub fn parse(text: &str) -> Style {
        let mut s = Style::default();
        for part in split_decls(text) {
            let Some(colon) = part.find(':') else { continue };
            let name = part[..colon].trim().to_ascii_lowercase();
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                continue;
            }
            let mut value = part[colon + 1..].trim().to_string();
            let mut important = false;
            let lower = value.to_ascii_lowercase();
            if let Some(i) = lower.rfind('!') {
                if lower[i + 1..].trim() == "important" {
                    value = value[..i].trim_end().to_string();
                    important = true;
                }
            }
            if value.is_empty() {
                continue;
            }
            let Some(mut v) = normalize(&name, &value) else { continue };
            if important {
                v.push_str(" !important");
            }
            match s.decls.iter_mut().find(|(k, _)| *k == name) {
                Some(d) => d.1 = v,
                None => s.decls.push((name, v)),
            }
        }
        s
    }

    pub fn len(&self) -> usize {
        self.decls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.decls.is_empty()
    }

    /// `getPropertyValue(name)`: `""` is `None`.
    pub fn get(&self, name: &str) -> Option<String> {
        let strip = |v: &str| v.strip_suffix(" !important").unwrap_or(v).to_string();
        if let Some((_, v)) = self.decls.iter().rev().find(|(k, _)| k == name) {
            return Some(strip(v));
        }
        // longhands of a shorthand written in the same block
        let from = |short: &str| self.decls.iter().rev().find(|(k, _)| k == short).map(|(_, v)| strip(v));
        match name {
            "background-color" => from("background").and_then(|v| v.split_whitespace().find_map(|t| color(t)).or_else(|| (!v.contains("url(")).then(|| v.clone()))),
            "background-image" => from("background").and_then(|v| v.split_whitespace().find(|t| t.starts_with("url(")).map(str::to_string)),
            "text-decoration-line" => from("text-decoration").map(|v| {
                let lines: Vec<&str> = v.split_whitespace().filter(|t| is_line(t)).collect();
                lines.join(" ")
            }),
            "text-decoration-color" => from("text-decoration").map(|v| v.split_whitespace().find_map(|t| color(t)).unwrap_or_else(|| "currentcolor".into())),
            "padding-left" | "padding-right" | "padding-top" | "padding-bottom" => from("padding").and_then(|v| {
                let t: Vec<&str> = v.split_whitespace().collect();
                let i = match (name, t.len()) {
                    (_, 1) => 0,
                    ("padding-top", _) => 0,
                    ("padding-right", _) => 1,
                    ("padding-bottom", 2) => 0,
                    ("padding-bottom", _) => 2,
                    ("padding-left", 2) => 1,
                    ("padding-left", 3) => 1,
                    _ => 3,
                };
                t.get(i).map(|s| s.to_string())
            }),
            _ => None,
        }
    }

    /// `cssText`
    pub fn css_text(&self) -> String {
        self.decls.iter().map(|(k, v)| format!("{k}: {v};")).collect::<Vec<_>>().join(" ")
    }
}

/// `el.style.cssText = text`, read back as the attribute: the declarations that survive, normalised.
pub fn normalize_css_text(text: &str) -> String {
    Style::parse(text).css_text()
}

fn split_decls(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ';') if depth <= 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

fn is_line(t: &str) -> bool {
    matches!(t, "underline" | "overline" | "line-through" | "blink" | "none")
}

fn is_global(v: &str) -> bool {
    matches!(v, "inherit" | "initial" | "unset" | "revert" | "revert-layer")
}

/// The value the CSSOM keeps for `name: value`, or None when it does not parse (the declaration is dropped).
fn normalize(name: &str, value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    if lower.contains("var(") {
        return Some(value.to_string());
    }
    if is_global(&lower) {
        return Some(lower);
    }
    match name {
        "color" | "background-color" | "text-decoration-color" => color(value),
        "background" => {
            let toks: Vec<&str> = value.split_whitespace().collect();
            if toks.len() == 1 {
                return color(toks[0]).or_else(|| (lower == "none").then(|| lower.clone()));
            }
            // a colour with images etc.: the colour is normalised, the rest kept
            let mut out = vec![];
            for t in toks {
                out.push(color(t).unwrap_or_else(|| t.to_string()));
            }
            Some(out.join(" "))
        }
        "background-image" => Some(normalize_url(value)),
        "text-decoration" => {
            let mut parts = vec![];
            for t in lower.split_whitespace() {
                if is_line(t) || matches!(t, "solid" | "double" | "dotted" | "dashed" | "wavy") {
                    parts.push(t.to_string());
                } else if let Some(c) = color(t) {
                    parts.push(c);
                } else {
                    return None;
                }
            }
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "text-decoration-line" => {
            let ok = lower.split_whitespace().all(is_line);
            ok.then_some(lower)
        }
        "font-weight" => {
            let ok = matches!(lower.as_str(), "normal" | "bold" | "bolder" | "lighter") || lower.parse::<f64>().is_ok_and(|n| (1.0..=1000.0).contains(&n));
            ok.then_some(lower)
        }
        "font-style" => {
            let first = lower.split_whitespace().next().unwrap_or("");
            matches!(first, "normal" | "italic" | "oblique").then_some(lower)
        }
        "vertical-align" => {
            let ok = matches!(lower.as_str(), "baseline" | "sub" | "super" | "text-top" | "text-bottom" | "middle" | "top" | "bottom") || length(&lower, true).is_some();
            ok.then_some(lower)
        }
        "white-space" => matches!(lower.as_str(), "normal" | "nowrap" | "pre" | "pre-wrap" | "pre-line" | "break-spaces").then_some(lower),
        "text-align" => matches!(lower.as_str(), "left" | "right" | "center" | "justify" | "start" | "end" | "match-parent" | "justify-all").then_some(lower),
        "padding-left" | "padding-right" | "padding-top" | "padding-bottom" => length(&lower, false),
        "padding" => {
            let toks: Vec<&str> = lower.split_whitespace().collect();
            if toks.is_empty() || toks.len() > 4 {
                return None;
            }
            toks.iter().map(|t| length(t, false)).collect::<Option<Vec<_>>>().map(|v| v.join(" "))
        }
        "font-family" => Some(value.to_string()),
        _ => Some(value.to_string()),
    }
}

/// `url(x)` as the CSSOM prints it: `url("x")`.
fn normalize_url(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if let Some(i) = lower.find("url(") {
        if let Some(j) = value[i..].find(')') {
            let inner = value[i + 4..i + j].trim();
            let inner = inner.trim_matches(|c| c == '"' || c == '\'');
            let esc = inner.replace('\\', "\\\\").replace('"', "\\\"");
            return format!("{}url(\"{}\"){}", &value[..i], esc, &value[i + j + 1..]);
        }
    }
    value.to_string()
}

/// A CSS length or percentage in its serialized form; unit-less zero is `0px`.
fn length(v: &str, allow_negative: bool) -> Option<String> {
    let v = v.trim();
    let end = v.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e')) || false).unwrap_or(v.len());
    // an exponent is ambiguous with the unit `em`/`ex`: find the longest numeric prefix that parses
    let mut split = end;
    while split > 0 && v[..split].parse::<f64>().is_err() {
        split -= 1;
    }
    if split == 0 {
        return None;
    }
    let (num, unit) = v.split_at(split);
    let n: f64 = num.parse().ok()?;
    if n < 0.0 && !allow_negative {
        return None;
    }
    let num_s = fmt_num(n);
    if unit.is_empty() {
        return (n == 0.0).then(|| "0px".to_string());
    }
    let units = ["px", "em", "rem", "ex", "ch", "vw", "vh", "vmin", "vmax", "cm", "mm", "q", "in", "pt", "pc", "%", "lh", "rlh", "cap", "ic"];
    units.contains(&unit).then(|| format!("{num_s}{unit}"))
}

fn fmt_num(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

// ----------------------------------------------------------------------------------------------- colours

const NAMED: &[&str] = &[
    "aliceblue", "antiquewhite", "aqua", "aquamarine", "azure", "beige", "bisque", "black", "blanchedalmond", "blue", "blueviolet", "brown", "burlywood", "cadetblue", "chartreuse",
    "chocolate", "coral", "cornflowerblue", "cornsilk", "crimson", "cyan", "darkblue", "darkcyan", "darkgoldenrod", "darkgray", "darkgreen", "darkgrey", "darkkhaki", "darkmagenta",
    "darkolivegreen", "darkorange", "darkorchid", "darkred", "darksalmon", "darkseagreen", "darkslateblue", "darkslategray", "darkslategrey", "darkturquoise", "darkviolet", "deeppink",
    "deepskyblue", "dimgray", "dimgrey", "dodgerblue", "firebrick", "floralwhite", "forestgreen", "fuchsia", "gainsboro", "ghostwhite", "gold", "goldenrod", "gray", "green", "greenyellow",
    "grey", "honeydew", "hotpink", "indianred", "indigo", "ivory", "khaki", "lavender", "lavenderblush", "lawngreen", "lemonchiffon", "lightblue", "lightcoral", "lightcyan",
    "lightgoldenrodyellow", "lightgray", "lightgreen", "lightgrey", "lightpink", "lightsalmon", "lightseagreen", "lightskyblue", "lightslategray", "lightslategrey", "lightsteelblue",
    "lightyellow", "lime", "limegreen", "linen", "magenta", "maroon", "mediumaquamarine", "mediumblue", "mediumorchid", "mediumpurple", "mediumseagreen", "mediumslateblue",
    "mediumspringgreen", "mediumturquoise", "mediumvioletred", "midnightblue", "mintcream", "mistyrose", "moccasin", "navajowhite", "navy", "oldlace", "olive", "olivedrab", "orange",
    "orangered", "orchid", "palegoldenrod", "palegreen", "paleturquoise", "palevioletred", "papayawhip", "peachpuff", "peru", "pink", "plum", "powderblue", "purple", "rebeccapurple", "red",
    "rosybrown", "royalblue", "saddlebrown", "salmon", "sandybrown", "seagreen", "seashell", "sienna", "silver", "skyblue", "slateblue", "slategray", "slategrey", "snow", "springgreen",
    "steelblue", "tan", "teal", "thistle", "tomato", "turquoise", "violet", "wheat", "white", "whitesmoke", "yellow", "yellowgreen", "transparent", "currentcolor",
];

/// One CSS colour as the CSSOM serializes a specified value (CSS Color 4 section 15), or None when it is not a colour.
/// Keywords are lower-cased and kept; hex, `rgb()`, `hsl()` become `rgb(r, g, b)` / `rgba(r, g, b, a)`.
pub fn color(input: &str) -> Option<String> {
    let v = input.trim().to_ascii_lowercase();
    if NAMED.contains(&v.as_str()) {
        return Some(v);
    }
    if let Some(h) = v.strip_prefix('#') {
        if !h.chars().all(|c| c.is_ascii_hexdigit()) || !matches!(h.len(), 3 | 4 | 6 | 8) {
            return None;
        }
        let h: String = if h.len() <= 4 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
        let n = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64;
        return Some(out(n(0), n(2), n(4), if h.len() == 8 { n(6) / 255.0 } else { 1.0 }));
    }
    let open = v.find('(')?;
    if !v.ends_with(')') {
        return None;
    }
    let fname = &v[..open];
    if !matches!(fname, "rgb" | "rgba" | "hsl" | "hsla") {
        return None;
    }
    let inner = &v[open + 1..v.len() - 1];
    let parts: Vec<&str> = inner.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let a = match parts.get(3) {
        None => 1.0,
        Some(p) => num(p, 1.0)?,
    };
    if fname.starts_with("rgb") {
        let r = num(parts[0], 255.0)?;
        let g = num(parts[1], 255.0)?;
        let b = num(parts[2], 255.0)?;
        return Some(out(r, g, b, a));
    }
    let h = num(parts[0], 360.0)?;
    let s = num(parts[1], 1.0)?;
    let l = num(parts[2], 1.0)?;
    if !parts[1].ends_with('%') || !parts[2].ends_with('%') {
        return None;
    }
    let f = |k: f64| {
        let t = (k + (h.rem_euclid(360.0)) / 30.0) % 12.0;
        l - s * l.min(1.0 - l) * (-1.0f64).max((t - 3.0).min(9.0 - t).min(1.0))
    };
    Some(out(f(0.0) * 255.0, f(8.0) * 255.0, f(4.0) * 255.0, a))
}

fn num(s: &str, pct: f64) -> Option<f64> {
    let (body, is_pct) = match s.strip_suffix('%') {
        Some(b) => (b, true),
        None => (s.strip_suffix("deg").unwrap_or(s), false),
    };
    let n: f64 = body.parse().ok()?;
    if !body.chars().next().is_some_and(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some(if is_pct { n / 100.0 * pct } else { n })
}

fn out(r: f64, g: f64, b: f64, a: f64) -> String {
    let c = |x: f64| x.clamp(0.0, 255.0).round() as i64;
    if a >= 1.0 {
        format!("rgb({}, {}, {})", c(r), c(g), c(b))
    } else {
        format!("rgba({}, {}, {}, {})", c(r), c(g), c(b), alpha(a.max(0.0)))
    }
}

/// Alpha as browsers print it: the fewest decimals (2, else 3) that still round to the same 8-bit value.
fn alpha(a: f64) -> String {
    let byte = (a * 255.0).round();
    for places in [2, 3] {
        let p = 10f64.powi(places);
        let s = (a * p).round() / p;
        if (s * 255.0).round() == byte {
            return trim_num(s);
        }
    }
    trim_num((a * 1000.0).round() / 1000.0)
}

fn trim_num(n: f64) -> String {
    let s = format!("{n}");
    s
}

/// The legacy name: a colour string through the CSSOM (`#ff2020` -> `rgb(255, 32, 32)`), unchanged when it is not a colour.
pub fn css_color(c: &str) -> String {
    color(c).unwrap_or_else(|| c.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CSSOM colour table of the legacy zotero-parity test (checked against Chromium there).
    #[test]
    fn cssom_colours() {
        let cases: &[(&str, Option<&str>)] = &[
            ("#ffd400", Some("rgb(255, 212, 0)")),
            ("#FFD400", Some("rgb(255, 212, 0)")),
            ("#ffd40080", Some("rgba(255, 212, 0, 0.5)")),
            ("#ffd4007f", Some("rgba(255, 212, 0, 0.498)")),
            ("#0a08", Some("rgba(0, 170, 0, 0.533)")),
            ("#000000ff", Some("rgb(0, 0, 0)")),
            ("rgb(10 120 200 / 50%)", Some("rgba(10, 120, 200, 0.5)")),
            ("rgb(300, -5, 12.6)", Some("rgb(255, 0, 13)")),
            ("hsl(120, 100%, 25%)", Some("rgb(0, 128, 0)")),
            ("red", Some("red")),
            ("var(--x)", None),
        ];
        for (i, want) in cases {
            assert_eq!(color(i).as_deref(), *want, "{i}");
        }
        assert_eq!(Style::parse("text-align: center; background-color: #ffd400").css_text(), "text-align: center; background-color: rgb(255, 212, 0);");
        assert_eq!(Style::parse("color: bogus; font-size: 20pt").css_text(), "font-size: 20pt;");
        assert_eq!(Style::parse("text-decoration: underline").get("text-decoration-color").as_deref(), Some("currentcolor"));
    }
}
