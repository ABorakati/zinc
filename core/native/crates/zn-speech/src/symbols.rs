//! Spoken names for the characters PDF text extraction gives for mathematics.
//!
//! The tables follow the plain spoken style screen readers use for inline mathematics
//! ("x squared", "a is less than or equal to b", "alpha"). The rules that need context
//! (powers, subscripts, degrees, micro units) live in [`crate::verbalize`].

/// The plain letter or digit behind a styled mathematical letter: italic 𝑥, bold 𝐀,
/// double-struck ℝ, fraktur 𝔤, bold digit 𝟐, and the Greek letters in those styles.
pub fn plain_math_char(c: char) -> Option<char> {
    let cp = c as u32;
    match cp {
        // Latin letters in 13 styles, 52 letters each (holes are filled by letterlike symbols).
        0x1D400..=0x1D6A3 => {
            let off = (cp - 0x1D400) % 52;
            let base = if off < 26 { 'A' as u32 + off } else { 'a' as u32 + off - 26 };
            char::from_u32(base)
        }
        0x1D6A4 => Some('i'),
        0x1D6A5 => Some('j'),
        // Greek in five styles, 58 characters each.
        0x1D6A8..=0x1D7C9 => {
            let off = ((cp - 0x1D6A8) % 58) as usize;
            STYLED_GREEK.get(off).copied()
        }
        // Digits in five styles.
        0x1D7CE..=0x1D7FF => char::from_u32('0' as u32 + (cp - 0x1D7CE) % 10),
        _ => match c {
            'ℎ' => Some('h'),
            'ℬ' => Some('B'),
            'ℰ' => Some('E'),
            'ℱ' => Some('F'),
            'ℋ' | 'ℌ' | 'ℍ' => Some('H'),
            'ℐ' | 'ℑ' => Some('I'),
            'ℒ' => Some('L'),
            'ℳ' => Some('M'),
            'ℛ' | 'ℜ' | 'ℝ' => Some('R'),
            'ℯ' => Some('e'),
            'ℊ' => Some('g'),
            'ℴ' => Some('o'),
            'ℭ' | 'ℂ' => Some('C'),
            'ℨ' | 'ℤ' => Some('Z'),
            'ℕ' => Some('N'),
            'ℙ' => Some('P'),
            'ℚ' => Some('Q'),
            'ⅆ' => Some('d'),
            'ⅇ' => Some('e'),
            'ⅈ' => Some('i'),
            'ⅉ' => Some('j'),
            _ => None,
        },
    }
}

/// Order of one style of the Mathematical Greek block (U+1D6A8 onwards).
const STYLED_GREEK: [char; 58] = [
    'Α', 'Β', 'Γ', 'Δ', 'Ε', 'Ζ', 'Η', 'Θ', 'Ι', 'Κ', 'Λ', 'Μ', 'Ν', 'Ξ', 'Ο', 'Π', 'Ρ', 'ϴ', 'Σ',
    'Τ', 'Υ', 'Φ', 'Χ', 'Ψ', 'Ω', '∇', 'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ',
    'ν', 'ξ', 'ο', 'π', 'ρ', 'ς', 'σ', 'τ', 'υ', 'φ', 'χ', 'ψ', 'ω', '∂', 'ϵ', 'ϑ', 'ϰ', 'ϕ', 'ϱ',
    'ϖ',
];

/// The spoken name of a Greek letter.
pub fn greek_name(c: char) -> Option<&'static str> {
    Some(match c {
        'α' => "alpha",
        'β' | 'ϐ' => "beta",
        'γ' => "gamma",
        'δ' => "delta",
        'ε' | 'ϵ' => "epsilon",
        'ζ' => "zeta",
        'η' => "eta",
        'θ' | 'ϑ' => "theta",
        'ι' => "iota",
        'κ' | 'ϰ' => "kappa",
        'λ' => "lambda",
        'μ' | 'µ' => "mu",
        'ν' => "nu",
        'ξ' => "xi",
        'ο' => "omicron",
        'π' | 'ϖ' => "pi",
        'ρ' | 'ϱ' => "rho",
        'σ' | 'ς' => "sigma",
        'τ' => "tau",
        'υ' => "upsilon",
        'φ' | 'ϕ' => "phi",
        'χ' => "chi",
        'ψ' => "psi",
        'ω' => "omega",
        'Α' => "capital alpha",
        'Β' => "capital beta",
        'Γ' => "capital gamma",
        // Δ is read as "delta" in "ΔG" and "Δt", as people say it.
        'Δ' | '∆' => "delta",
        'Ε' => "capital epsilon",
        'Ζ' => "capital zeta",
        'Η' => "capital eta",
        'Θ' | 'ϴ' => "capital theta",
        'Ι' => "capital iota",
        'Κ' => "capital kappa",
        'Λ' => "capital lambda",
        'Μ' => "capital mu",
        'Ν' => "capital nu",
        'Ξ' => "capital xi",
        'Ο' => "capital omicron",
        'Π' => "capital pi",
        'Ρ' => "capital rho",
        'Σ' => "capital sigma",
        'Τ' => "capital tau",
        'Υ' => "capital upsilon",
        'Φ' => "capital phi",
        'Χ' => "capital chi",
        'Ψ' => "capital psi",
        'Ω' => "capital omega",
        _ => return None,
    })
}

/// Spoken words for an operator, relation, arrow or other mathematical symbol.
///
/// `chemistry` changes how reaction arrows are read ("yields" instead of "to").
pub fn symbol_words(c: char, chemistry: bool) -> Option<&'static str> {
    Some(match c {
        // Operators
        '−' | '‒' => "minus",
        '×' | '⨯' => "times",
        '·' | '⋅' | '∙' => "times",
        '÷' | '∕' => "divided by",
        '±' => "plus or minus",
        '∓' => "minus or plus",
        '∘' => "composed with",
        '⊗' => "tensor",
        '⊕' => "direct sum",
        '⊙' => "circle dot",
        '∗' => "star",
        '†' => "dagger",
        // Relations
        '≠' => "is not equal to",
        '≈' => "is approximately",
        '≃' => "is asymptotically equal to",
        '≅' => "is isomorphic to",
        '≡' => "is equivalent to",
        '≢' => "is not equivalent to",
        '≤' | '⩽' => "is less than or equal to",
        '≥' | '⩾' => "is greater than or equal to",
        '≪' => "is much less than",
        '≫' => "is much greater than",
        '≺' => "precedes",
        '≻' => "succeeds",
        '∝' => "is proportional to",
        '∼' => "is similar to",
        '≔' => "is defined as",
        '≜' => "is defined as",
        '⊥' => "is perpendicular to",
        '∥' => "is parallel to",
        '∣' => "divides",
        '∤' => "does not divide",
        // Sets and logic
        '∈' => "in",
        '∉' => "not in",
        '∋' => "contains",
        '⊂' => "is a subset of",
        '⊆' => "is a subset of or equal to",
        '⊊' => "is a proper subset of",
        '⊃' => "is a superset of",
        '⊇' => "is a superset of or equal to",
        '∪' => "union",
        '∩' => "intersection",
        '∖' => "minus",
        '∅' => "the empty set",
        '∀' => "for all",
        '∃' => "there exists",
        '∄' => "there does not exist",
        '¬' => "not",
        '∧' => "and",
        '∨' => "or",
        '⊢' => "proves",
        '⊨' => "models",
        '⊤' => "top",
        // Arrows
        '→' | '⟶' => {
            if chemistry {
                "yields"
            } else {
                "to"
            }
        }
        '←' | '⟵' => "from",
        '↦' | '⟼' => "maps to",
        '⇒' | '⟹' => "implies",
        '⇐' | '⟸' => "is implied by",
        '⇔' | '⟺' => "if and only if",
        '↔' | '⟷' => "if and only if",
        '⇌' | '⇄' | '⇋' => "is in equilibrium with",
        '↑' => "up",
        '↓' => "down",
        '↪' => "embeds in",
        '↠' => "maps onto",
        // Calculus and big operators
        '∂' => "partial",
        '∇' => "nabla",
        '∑' => "the sum",
        '∏' => "the product",
        '∐' => "the coproduct",
        '∫' => "the integral",
        '∬' => "the double integral",
        '∭' => "the triple integral",
        '∮' => "the contour integral",
        '√' => "the square root of",
        '∛' => "the cube root of",
        '∜' => "the fourth root of",
        '∞' => "infinity",
        // Other
        '′' => "prime",
        '″' => "double prime",
        '‴' => "triple prime",
        '…' | '⋯' | '⋮' | '⋱' => "dot dot dot",
        '∠' => "angle",
        '△' => "triangle",
        '□' => "box",
        '∎' => "end of proof",
        '℘' => "Weierstrass p",
        'ℵ' => "aleph",
        'ℏ' => "h bar",
        'ℓ' => "ell",
        '‰' => "per mille",
        'Å' => "angstrom",
        '⟨' => "the angle bracket",
        '⟩' => "close angle bracket",
        '‖' => "norm",
        '⌊' => "floor of",
        '⌈' => "ceiling of",
        _ => return None,
    })
}

/// The plain character behind a superscript character, or `None`.
pub fn superscript_plain(c: char) -> Option<char> {
    Some(match c {
        '⁰' => '0',
        '¹' => '1',
        '²' => '2',
        '³' => '3',
        '⁴' => '4',
        '⁵' => '5',
        '⁶' => '6',
        '⁷' => '7',
        '⁸' => '8',
        '⁹' => '9',
        '⁺' => '+',
        '⁻' => '-',
        '⁼' => '=',
        '⁽' => '(',
        '⁾' => ')',
        'ⁱ' => 'i',
        'ⁿ' => 'n',
        'ᵃ' => 'a',
        'ᵇ' => 'b',
        'ᶜ' => 'c',
        'ᵈ' => 'd',
        'ᵉ' => 'e',
        'ᶠ' => 'f',
        'ᵍ' => 'g',
        'ʰ' => 'h',
        'ʲ' => 'j',
        'ᵏ' => 'k',
        'ˡ' => 'l',
        'ᵐ' => 'm',
        'ᵒ' => 'o',
        'ᵖ' => 'p',
        'ʳ' => 'r',
        'ˢ' => 's',
        'ᵗ' => 't',
        'ᵘ' => 'u',
        'ᵛ' => 'v',
        'ʷ' => 'w',
        'ˣ' => 'x',
        'ʸ' => 'y',
        'ᶻ' => 'z',
        'ᵀ' => 'T',
        'ᴺ' => 'N',
        _ => return None,
    })
}

/// The plain character behind a subscript character, or `None`.
pub fn subscript_plain(c: char) -> Option<char> {
    Some(match c {
        '₀' => '0',
        '₁' => '1',
        '₂' => '2',
        '₃' => '3',
        '₄' => '4',
        '₅' => '5',
        '₆' => '6',
        '₇' => '7',
        '₈' => '8',
        '₉' => '9',
        '₊' => '+',
        '₋' => '-',
        '₌' => '=',
        '₍' => '(',
        '₎' => ')',
        'ₐ' => 'a',
        'ₑ' => 'e',
        'ₒ' => 'o',
        'ₓ' => 'x',
        'ₕ' => 'h',
        'ₖ' => 'k',
        'ₗ' => 'l',
        'ₘ' => 'm',
        'ₙ' => 'n',
        'ₚ' => 'p',
        'ₛ' => 's',
        'ₜ' => 't',
        'ᵢ' => 'i',
        'ⱼ' => 'j',
        'ᵣ' => 'r',
        'ᵤ' => 'u',
        'ᵥ' => 'v',
        _ => return None,
    })
}

/// Spoken words for a vulgar fraction character.
pub fn vulgar_fraction(c: char) -> Option<&'static str> {
    Some(match c {
        '½' => "one half",
        '⅓' => "one third",
        '⅔' => "two thirds",
        '¼' => "one quarter",
        '¾' => "three quarters",
        '⅕' => "one fifth",
        '⅖' => "two fifths",
        '⅗' => "three fifths",
        '⅘' => "four fifths",
        '⅙' => "one sixth",
        '⅚' => "five sixths",
        '⅛' => "one eighth",
        '⅜' => "three eighths",
        '⅝' => "five eighths",
        '⅞' => "seven eighths",
        _ => return None,
    })
}

/// Ligature characters some PDFs keep in their text layer.
pub fn ligature(c: char) -> Option<&'static str> {
    Some(match c {
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        _ => return None,
    })
}

/// True for characters a PDF's text layer carries but no voice can say: private-use glyph
/// codes from fonts without a Unicode map, control characters and soft hyphens.
pub fn is_unspeakable(c: char) -> bool {
    let cp = c as u32;
    (0xE000..=0xF8FF).contains(&cp)
        || (0xF0000..=0x10FFFF).contains(&cp)
        || c == '\u{00AD}'
        || c == '\u{FFFD}'
        || c == '\u{200B}'
        || (c.is_control() && !c.is_whitespace())
}

/// True when `c` reads as mathematics rather than prose (used to find display equations).
pub fn is_math_char(c: char) -> bool {
    plain_math_char(c).is_some()
        || greek_name(c).is_some()
        || superscript_plain(c).is_some()
        || subscript_plain(c).is_some()
        || (symbol_words(c, false).is_some() && !matches!(c, '…' | '·' | '†' | '‰' | 'Å'))
        || matches!(c, '=' | '+' | '<' | '>' | '^' | '_' | '|' | '∗')
}

/// True for relations and big operators: a line with one of these and little prose is
/// a displayed equation.
pub fn is_relation_or_big_operator(c: char) -> bool {
    matches!(
        c,
        '=' | '<'
            | '>'
            | '≠'
            | '≈'
            | '≃'
            | '≅'
            | '≡'
            | '≤'
            | '≥'
            | '⩽'
            | '⩾'
            | '≪'
            | '≫'
            | '∝'
            | '∼'
            | '≔'
            | '∈'
            | '⊂'
            | '⊆'
            | '→'
            | '⟶'
            | '↦'
            | '⇒'
            | '⇔'
            | '∑'
            | '∏'
            | '∫'
            | '∬'
            | '∮'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_letters_map_to_plain_letters() {
        assert_eq!(plain_math_char('𝑥'), Some('x'));
        assert_eq!(plain_math_char('𝐀'), Some('A'));
        assert_eq!(plain_math_char('𝔤'), Some('g'));
        assert_eq!(plain_math_char('𝟐'), Some('2'));
        assert_eq!(plain_math_char('ℝ'), Some('R'));
        assert_eq!(plain_math_char('ℎ'), Some('h'));
        // Italic small alpha and bold capital omega.
        assert_eq!(plain_math_char('\u{1D6FC}'), Some('α'));
        assert_eq!(plain_math_char('\u{1D6C0}'), Some('Ω'));
        assert_eq!(plain_math_char('x'), None);
    }

    #[test]
    fn symbols_have_words() {
        assert_eq!(symbol_words('≤', false), Some("is less than or equal to"));
        assert_eq!(symbol_words('→', false), Some("to"));
        assert_eq!(symbol_words('→', true), Some("yields"));
        assert_eq!(greek_name('λ'), Some("lambda"));
        assert_eq!(greek_name('Σ'), Some("capital sigma"));
        assert_eq!(superscript_plain('²'), Some('2'));
        assert_eq!(subscript_plain('₁'), Some('1'));
        assert!(is_unspeakable('\u{E021}'));
        assert!(!is_unspeakable('a'));
    }
}
