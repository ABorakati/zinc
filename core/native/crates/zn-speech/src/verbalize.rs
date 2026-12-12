//! Turn one written word (no spaces) into the words a voice should say.
//!
//! Handles styled mathematical letters, Greek, operators and relations, powers and
//! subscripts, degrees, micro units, vulgar fractions, ligatures, chemical formulas, and
//! superscript footnote or citation markers.

use crate::chem::speak_formula;
use crate::layout::PROSE_WORDS;
use crate::symbols::{
    greek_name, is_math_char, is_unspeakable, ligature, plain_math_char, subscript_plain,
    superscript_plain, symbol_words, vulgar_fraction,
};

/// What the verbaliser may change in a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordContext {
    /// Spell chemical formulas element by element.
    pub chemistry: bool,
    /// The sentence has a chemical formula, so `→` reads "yields".
    pub reaction: bool,
    /// Drop superscript citation and footnote markers after a word (`results¹²`).
    pub skip_citations: bool,
    /// The word is part of a displayed equation, where `mc` is `m` times `c`.
    pub equation: bool,
}

impl Default for WordContext {
    fn default() -> Self {
        Self {
            chemistry: true,
            reaction: false,
            skip_citations: true,
            equation: false,
        }
    }
}

const LEADING_PUNCT: &[char] = &['"', '“', '‘', '\'', '«', '¿', '¡'];
const TRAILING_PUNCT: &[char] = &['.', ',', ';', ':', '!', '?', '"', '”', '’', '\'', '»'];

/// Split `word` into leading punctuation, the core, and trailing punctuation.
fn split_punct(word: &str) -> (&str, &str, &str) {
    let core_start = word
        .char_indices()
        .find(|(_, c)| !LEADING_PUNCT.contains(c))
        .map(|(i, _)| i)
        .unwrap_or(word.len());
    let rest = &word[core_start..];
    let core_len = rest.trim_end_matches(TRAILING_PUNCT).len();
    (&word[..core_start], &rest[..core_len], &rest[core_len..])
}

/// Units a micro sign can prefix, and how they are said.
fn micro_unit(rest: &str) -> Option<&'static str> {
    Some(match rest {
        "m" => "micrometres",
        "g" => "micrograms",
        "l" | "L" => "microlitres",
        "M" => "micromolar",
        "s" => "microseconds",
        "mol" => "micromoles",
        "A" => "microamps",
        "V" => "microvolts",
        "W" => "microwatts",
        "J" => "microjoules",
        "Pa" => "micropascals",
        "Gy" => "micrograys",
        "Sv" => "microsieverts",
        _ => return None,
    })
}

/// True if this word is a chemical formula the verbaliser would spell.
pub fn is_formula(word: &str) -> bool {
    let (_, core, _) = split_punct(word);
    let core = core.trim_start_matches('(').trim_end_matches(')');
    speak_formula(core).is_some()
}

/// A Greek letter, upright or in a mathematical font.
fn is_greek(c: char) -> bool {
    let c = plain_math_char(c).unwrap_or(c);
    ('\u{0370}'..='\u{03FF}').contains(&c)
}

/// Spoken form of one written word.
pub fn speak_word(word: &str, ctx: WordContext) -> String {
    let (lead, core, trail) = split_punct(word);
    if core.is_empty() {
        return clean_plain(word);
    }

    // Whole-word forms first.
    match core {
        "-" | "−" => return "minus".into(),
        "=" => return "equals".into(),
        "+" => return "plus".into(),
        "<" => return "is less than".into(),
        ">" => return "is greater than".into(),
        "~" => return "approximately".into(),
        "/" => return "over".into(),
        "–" | "—" => return ",".into(),
        _ => {}
    }
    if ctx.chemistry {
        // A formula in brackets, as in "(CO2)".
        let open = core.starts_with('(') && core.ends_with(')') && core.len() > 2;
        let inner = if open { &core[1..core.len() - 1] } else { core };
        if let Some(spoken) = speak_formula(inner) {
            return format!("{lead}{spoken}{trail}");
        }
    }
    if let Some(rest) = core.strip_prefix(['µ', 'μ'])
        && let Some(unit) = micro_unit(rest) {
            return format!("{lead}{unit}{trail}");
        }
    if let Some(unit) = unit_power(core) {
        return format!("{lead}{unit}{trail}");
    }
    // "σ−1" or "xσ−1" (typeset minus, no spaces): an inverse, σ⁻¹. Counters such as "n−1"
    // are "n minus 1".
    if let Some(base) = core.strip_suffix("\u{2212}1")
        && let Some(last) = base.chars().last()
        && base.chars().count() <= 3
        && base.chars().all(|c| c.is_alphabetic() || plain_math_char(c).is_some())
        && (is_greek(last) || (base.chars().count() == 1 && !"ijkmnt".contains(last)))
    {
        let name = speak_word(base, ctx);
        return format!("{lead}{name} inverse{trail}");
    }

    let mut out = String::with_capacity(core.len() + 8);
    out.push_str(lead);
    let spaced;
    let core = if ctx.equation {
        spaced = space_variables(core, false);
        spaced.as_str()
    } else if core.chars().any(is_script_or_math) || mixed_case_symbol(core) {
        // "mc²" in running text: m times c, squared; "mJ" is m times J.
        spaced = space_variables(core, true);
        spaced.as_str()
    } else {
        core
    };
    let chars: Vec<char> = core.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();

        if is_unspeakable(c) {
            i += 1;
            continue;
        }
        if let Some(l) = ligature(c) {
            out.push_str(l);
            i += 1;
            continue;
        }

        // Superscript run: a power, an ordinal, or a footnote/citation marker.
        if superscript_plain(c).is_some() || (c == '^' && next.is_some()) {
            let mut content = String::new();
            if c == '^' {
                i += 1;
                // ^{...} or ^x
                if chars.get(i) == Some(&'{') {
                    i += 1;
                    while i < chars.len() && chars[i] != '}' {
                        content.push(chars[i]);
                        i += 1;
                    }
                    i += 1;
                } else {
                    while i < chars.len() && (chars[i].is_alphanumeric() || matches!(chars[i], '-' | '−' | '+')) {
                        content.push(chars[i]);
                        i += 1;
                    }
                }
            } else {
                while let Some(p) = chars.get(i).copied().and_then(superscript_plain) {
                    content.push(p);
                    i += 1;
                }
                // ¹,² and ¹⁻³ marker lists continue through commas and dashes.
                while i + 1 < chars.len()
                    && matches!(chars[i], ',' | '–' | '-')
                    && superscript_plain(chars[i + 1]).is_some_and(|p| p.is_ascii_digit())
                {
                    content.push(',');
                    i += 1;
                    while let Some(p) = chars.get(i).copied().and_then(superscript_plain) {
                        content.push(p);
                        i += 1;
                    }
                }
            }
            push_power(&mut out, &content, ctx);
            continue;
        }

        // Subscript run.
        if subscript_plain(c).is_some() || (c == '_' && next.is_some() && !out.is_empty()) {
            let mut content = String::new();
            if c == '_' {
                i += 1;
                if chars.get(i) == Some(&'{') {
                    i += 1;
                    while i < chars.len() && chars[i] != '}' {
                        content.push(chars[i]);
                        i += 1;
                    }
                    i += 1;
                } else if let Some(&ch) = chars.get(i) {
                    content.push(ch);
                    i += 1;
                }
            } else {
                while let Some(p) = chars.get(i).copied().and_then(subscript_plain) {
                    content.push(p);
                    i += 1;
                }
            }
            push_spaced(&mut out, "sub");
            push_spaced(&mut out, &speak_inline(&content, ctx));
            continue;
        }

        if let Some(p) = plain_math_char(c) {
            if let Some(name) = greek_name(p) {
                push_letter_word(&mut out, name, next);
            } else if p == '∇' {
                push_spaced(&mut out, "nabla");
            } else if p == '∂' {
                push_spaced(&mut out, "partial");
            } else {
                // A styled letter is a variable: keep it apart from the next letter.
                if out.chars().last().is_some_and(char::is_alphanumeric) {
                    out.push(' ');
                }
                out.push(p);
                if next.is_some_and(|n| n.is_alphanumeric() || plain_math_char(n).is_some()) {
                    out.push(' ');
                }
            }
            i += 1;
            continue;
        }

        // "5μm": a micro sign before a unit.
        if matches!(c, 'µ' | 'μ') {
            let rest: String = chars[i + 1..].iter().collect();
            if let Some(unit) = micro_unit(&rest) {
                push_spaced(&mut out, unit);
                break;
            }
        }

        if let Some(name) = greek_name(c) {
            push_letter_word(&mut out, name, next);
            i += 1;
            continue;
        }

        if let Some(f) = vulgar_fraction(c) {
            if out.chars().last().is_some_and(|l| l.is_ascii_digit()) {
                push_spaced(&mut out, "and");
            }
            push_spaced(&mut out, f);
            i += 1;
            continue;
        }

        if c == '°' {
            match next {
                Some('C') => {
                    push_spaced(&mut out, "degrees Celsius");
                    i += 2;
                }
                Some('F') => {
                    push_spaced(&mut out, "degrees Fahrenheit");
                    i += 2;
                }
                _ => {
                    push_spaced(&mut out, "degrees");
                    i += 1;
                }
            }
            continue;
        }

        if c == '~' && next.is_some_and(|n| n.is_ascii_digit()) {
            push_spaced(&mut out, "approximately");
            i += 1;
            continue;
        }

        if let Some(words) = symbol_words(c, ctx.reaction) {
            push_spaced(&mut out, words);
            i += 1;
            continue;
        }
        // "f◦g": the small white circle some papers set for composition. Alone it is a
        // bullet, and is left alone.
        if c == '\u{25E6}' && i > 0 {
            push_spaced(&mut out, "composed with");
            i += 1;
            continue;
        }

        // ASCII operators between letters or digits: a=b, x+y, n<k.
        let prev_alnum = out.chars().last().is_some_and(char::is_alphanumeric);
        let next_alnum = next.is_some_and(|n| n.is_alphanumeric() || plain_math_char(n).is_some() || n == '(');
        match c {
            '=' => {
                push_spaced(&mut out, "equals");
                i += 1;
                continue;
            }
            '<' if prev_alnum || next_alnum => {
                push_spaced(&mut out, "is less than");
                i += 1;
                continue;
            }
            '>' if prev_alnum || next_alnum => {
                push_spaced(&mut out, "is greater than");
                i += 1;
                continue;
            }
            '+' if prev_alnum && next_alnum => {
                push_spaced(&mut out, "plus");
                i += 1;
                continue;
            }
            _ => {}
        }

        out.push(c);
        i += 1;
    }
    out.push_str(trail);
    collapse_spaces(&out)
}

/// Function names that stay whole in an equation.
const FUNCTION_NAMES: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "sinh", "cosh", "tanh", "arcsin", "arccos", "arctan",
    "log", "ln", "lg", "exp", "lim", "max", "min", "sup", "inf", "det", "dim", "ker", "deg", "mod",
    "gcd", "lcm", "arg", "sgn", "sign", "tr", "rank", "span", "var", "cov", "for", "and", "if",
    "or", "all", "where", "with", "when", "otherwise", "dx", "dy", "dt", "dz",
];

/// Operator names written with a capital ("Ver", "Gal", "Hom") that stay whole in mathematics.
const OPERATOR_NAMES: &[&str] = &[
    "ver", "gal", "hom", "end", "aut", "spec", "frac", "coker", "im", "res", "ind", "cor", "ext",
    "tor", "pic", "ord", "sym", "id", "proj", "supp", "char", "re", "nm", "cl", "lie",
];

/// A short token that starts in lowercase and has a capital ("mJ", "dNTP", "mRNA"): symbols or
/// letters, not a word.
fn mixed_case_symbol(core: &str) -> bool {
    let letters: Vec<char> = core.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() != core.chars().count() || letters.is_empty() {
        return false;
    }
    // "ResB", "GalK": an operator name, written "Res", with its subscript run on. Two-letter
    // names are left out, so "ReLU" stays a word.
    let operator_then_capitals = OPERATOR_NAMES.iter().any(|op| {
        let n = op.chars().count();
        n >= 3
            && letters.len() > n
            && letters.len() <= n + 2
            && letters[0].is_uppercase()
            && letters[1..n].iter().all(|c| c.is_lowercase())
            && letters[..n].iter().collect::<String>().to_lowercase() == *op
            && letters[n..].iter().all(|c| c.is_uppercase())
    });
    operator_then_capitals
        || ((2..=5).contains(&letters.len())
            && letters[0].is_lowercase()
            && letters[1..].iter().any(|c| c.is_uppercase()))
}

fn is_script_or_math(c: char) -> bool {
    superscript_plain(c).is_some()
        || subscript_plain(c).is_some()
        || matches!(c, '^' | '_' | '=')
        || greek_name(c).is_some()
        || plain_math_char(c).is_some()
        || is_math_char(c)
}

/// In mathematics, `mc` is `m` times `c`: split runs of letters into single letters. A capital
/// starts a new name ("ResB" is "Res B"); function and operator names ("sin", "mod", "Ver") and
/// ordinary words ("we", "set", "define") stay whole. In running text (`inline`), only the
/// shortest runs are split, so words such as "results¹²" are left alone.
fn space_variables(core: &str, inline: bool) -> String {
    let mut out = String::with_capacity(core.len() * 2);
    let mut run = String::new();
    let keep = |piece: &str| -> bool {
        let n = piece.chars().count();
        let lower = piece.to_lowercase();
        let vowel = lower.chars().any(|c| "aeiouy".contains(c));
        n <= 1
            || FUNCTION_NAMES.contains(&lower.as_str())
            || OPERATOR_NAMES.contains(&lower.as_str())
            || PROSE_WORDS.contains(&lower.as_str())
            || (inline && (n > 3 || (n == 3 && vowel)))
            || (!inline && n >= 5)
    };
    let flush = |run: &mut String, out: &mut String| {
        // Pieces: a capital starts a new one.
        let mut pieces: Vec<String> = Vec::new();
        for c in run.chars() {
            match pieces.last_mut() {
                Some(p) if !c.is_uppercase() => p.push(c),
                _ => pieces.push(c.to_string()),
            }
        }
        // A word that starts with a capital ("Define") is one piece with its lowercase tail.
        let spoken: Vec<String> = pieces
            .iter()
            .map(|p| {
                if keep(p) {
                    p.clone()
                } else {
                    p.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" ")
                }
            })
            .collect();
        out.push_str(&spoken.join(" "));
        run.clear();
    };
    for c in core.chars() {
        if c.is_ascii_alphabetic() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// "km²" is "square kilometres", "cm³" "cubic centimetres", "kg⁻¹" "per kilogram".
fn unit_power(core: &str) -> Option<String> {
    const UNITS: &[(&str, &str, &str)] = &[
        ("km", "kilometre", "kilometres"),
        ("cm", "centimetre", "centimetres"),
        ("mm", "millimetre", "millimetres"),
        ("nm", "nanometre", "nanometres"),
        ("dm", "decimetre", "decimetres"),
        ("μm", "micrometre", "micrometres"),
        ("µm", "micrometre", "micrometres"),
        ("kg", "kilogram", "kilograms"),
        ("mg", "milligram", "milligrams"),
        ("ml", "millilitre", "millilitres"),
        ("mL", "millilitre", "millilitres"),
    ];
    let (one, many, power) = UNITS.iter().find_map(|(u, one, many)| {
        core.strip_prefix(u).map(|power| (*one, *many, power))
    })?;
    Some(match power {
        "²" => format!("square {many}"),
        "³" => format!("cubic {many}"),
        "⁻¹" => format!("per {one}"),
        "⁻²" => format!("per square {one}"),
        "⁻³" => format!("per cubic {one}"),
        _ => return None,
    })
}

/// Speak a short run of plain characters, as in a subscript or exponent ("n+1", "ij").
fn speak_inline(content: &str, ctx: WordContext) -> String {
    let mut out = String::new();
    for c in content.chars() {
        let piece = match c {
            '+' => "plus".to_owned(),
            '-' | '−' => "minus".to_owned(),
            '=' => "equals".to_owned(),
            '(' | ')' | '{' | '}' => continue,
            ',' => ",".to_owned(),
            _ => {
                if let Some(name) = greek_name(c) {
                    name.to_owned()
                } else if let Some(p) = plain_math_char(c) {
                    p.to_string()
                } else if let Some(w) = symbol_words(c, ctx.reaction) {
                    w.to_owned()
                } else {
                    c.to_string()
                }
            }
        };
        // Digits in a row stay one number; letters are read one by one.
        let joins = c.is_ascii_digit() && out.chars().last().is_some_and(|l| l.is_ascii_digit());
        if !out.is_empty() && !joins && piece != "," {
            out.push(' ');
        }
        out.push_str(&piece);
    }
    out
}

/// A superscript after `out`: a power ("squared", "to the n"), an ordinal ("2nd"), or a
/// citation marker (dropped or kept as plain digits).
fn push_power(out: &mut String, content: &str, ctx: WordContext) {
    if content.is_empty() {
        return;
    }
    let base: String = out
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let digits_only = content.chars().all(|c| c.is_ascii_digit() || c == ',');
    let base_is_word = base.chars().count() >= 3 && base.chars().all(char::is_alphabetic);
    let base_is_number = !base.is_empty() && base.chars().all(|c| c.is_ascii_digit());

    // Ordinals: 1ˢᵗ, 2ⁿᵈ, 3ʳᵈ, 4ᵗʰ.
    if base_is_number && matches!(content, "st" | "nd" | "rd" | "th") {
        out.push_str(content);
        return;
    }
    // "results¹²" or "trials¹,³": a citation or footnote marker after a word.
    if base_is_word && digits_only {
        if !ctx.skip_citations {
            push_spaced(out, &content.replace(',', " "));
        }
        return;
    }
    // "word*" or "word†" footnote marks.
    if base_is_word && matches!(content, "*" | "†" | "‡" | "a" | "b" | "c") {
        return;
    }

    let base_is_letter = base.chars().count() == 1 && base.chars().all(char::is_alphabetic);
    let spoken = match content {
        "2" => "squared".to_owned(),
        "3" => "cubed".to_owned(),
        "T" | "⊤" if base_is_letter => "transpose".to_owned(),
        "-1" | "−1" if base_is_letter => "inverse".to_owned(),
        "*" | "∗" => "star".to_owned(),
        "†" => "dagger".to_owned(),
        "′" | "'" => "prime".to_owned(),
        _ => format!("to the {}", speak_inline(content, ctx)),
    };
    push_spaced(out, &spoken);
}

/// A Greek letter name, spaced from neighbouring letters and digits but joined to a hyphen
/// ("alpha-helix", "2 pi r").
fn push_letter_word(out: &mut String, name: &str, next: Option<char>) {
    if out.chars().last().is_some_and(char::is_alphanumeric) {
        out.push(' ');
    }
    out.push_str(name);
    if next.is_some_and(|n| n.is_alphanumeric() || greek_name(n).is_some() || plain_math_char(n).is_some()) {
        out.push(' ');
    }
}

fn push_spaced(out: &mut String, words: &str) {
    if words.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    out.push_str(words);
    out.push(' ');
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space && !out.is_empty() && !matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | ')') {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

fn clean_plain(word: &str) -> String {
    word.chars()
        .filter(|c| !is_unspeakable(*c))
        .flat_map(|c| match ligature(c) {
            Some(l) => l.chars().collect::<Vec<_>>(),
            None => vec![c],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(w: &str) -> String {
        speak_word(w, WordContext::default())
    }

    #[test]
    fn plain_words_pass_through() {
        assert_eq!(say("hello"), "hello");
        assert_eq!(say("results."), "results.");
        assert_eq!(say("\"quoted\","), "\"quoted\",");
        assert_eq!(say("eﬃcient"), "efficient");
        assert_eq!(say("well-known"), "well-known");
    }

    #[test]
    fn powers_and_subscripts() {
        assert_eq!(say("x²"), "x squared");
        assert_eq!(say("x³"), "x cubed");
        assert_eq!(say("xⁿ"), "x to the n");
        assert_eq!(say("A⁻¹"), "A inverse");
        assert_eq!(say("10⁻³"), "10 to the minus 3");
        assert_eq!(say("Aᵀ"), "A transpose");
        assert_eq!(say("x₁"), "x sub 1");
        assert_eq!(say("aᵢⱼ"), "a sub i j");
        assert_eq!(say("x^2"), "x squared");
        assert_eq!(say("e^{i\u{3C0}}"), "e to the i pi");
        assert_eq!(say("x_1"), "x sub 1");
    }

    #[test]
    fn citation_markers_after_words_are_dropped() {
        assert_eq!(say("outcomes¹²."), "outcomes.");
        assert_eq!(say("trials¹,³"), "trials");
        let keep = WordContext {
            skip_citations: false,
            ..WordContext::default()
        };
        assert_eq!(speak_word("trials¹,³", keep), "trials 1 3");
        assert_eq!(say("2ⁿᵈ"), "2nd");
    }

    #[test]
    fn symbols_and_greek() {
        assert_eq!(say("x≤y"), "x is less than or equal to y");
        assert_eq!(say("a=b"), "a equals b");
        assert_eq!(say("f:"), "f:");
        assert_eq!(say("α-helix"), "alpha-helix");
        assert_eq!(say("2π"), "2 pi");
        assert_eq!(say("Δt"), "delta t");
        assert_eq!(say("𝑥∈ℝ"), "x in R");
        assert_eq!(say("∀ε"), "for all epsilon");
        assert_eq!(say("≈"), "is approximately");
        assert_eq!(say("="), "equals");
        assert_eq!(say("-"), "minus");
        assert_eq!(say("37°C"), "37 degrees Celsius");
        assert_eq!(say("90°"), "90 degrees");
        assert_eq!(say("5μm"), "5 micrometres");
        assert_eq!(say("μm"), "micrometres");
        assert_eq!(say("~5"), "approximately 5");
        assert_eq!(say("1½"), "1 and one half");
        assert_eq!(say("f′"), "f prime");
        assert_eq!(say("\u{E000}x"), "x");
    }

    #[test]
    fn chemistry_is_spelled_and_arrows_follow_context() {
        assert_eq!(say("H₂O,"), "H 2 O,");
        assert_eq!(say("(CO2)"), "C O 2");
        let reaction = WordContext {
            reaction: true,
            ..WordContext::default()
        };
        assert_eq!(speak_word("→", reaction), "yields");
        assert_eq!(say("→"), "to");
        let no_chem = WordContext {
            chemistry: false,
            ..WordContext::default()
        };
        assert_eq!(speak_word("NaCl", no_chem), "NaCl");
    }
}
