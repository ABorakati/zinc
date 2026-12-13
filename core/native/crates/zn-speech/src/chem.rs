//! Chemical formulas: recognise `H₂O`, `CO2`, `Ca(OH)2`, `SO₄²⁻`, `CuSO4·5H2O` or `NaCl(aq)`
//! and spell them the way a chemist reads them aloud ("C A, O H, 2").
//!
//! A voice reads `NaCl` as one made-up word and drops subscript digits, so formulas are
//! spelled element by element, with element symbols in capitals so that a lone `a` is not
//! read as the article.

use crate::symbols::{subscript_plain, superscript_plain};

const ELEMENTS: [&str; 118] = [
    "H", "He", "Li", "Be", "B", "C", "N", "O", "F", "Ne", "Na", "Mg", "Al", "Si", "P", "S", "Cl",
    "Ar", "K", "Ca", "Sc", "Ti", "V", "Cr", "Mn", "Fe", "Co", "Ni", "Cu", "Zn", "Ga", "Ge", "As",
    "Se", "Br", "Kr", "Rb", "Sr", "Y", "Zr", "Nb", "Mo", "Tc", "Ru", "Rh", "Pd", "Ag", "Cd", "In",
    "Sn", "Sb", "Te", "I", "Xe", "Cs", "Ba", "La", "Ce", "Pr", "Nd", "Pm", "Sm", "Eu", "Gd", "Tb",
    "Dy", "Ho", "Er", "Tm", "Yb", "Lu", "Hf", "Ta", "W", "Re", "Os", "Ir", "Pt", "Au", "Hg", "Tl",
    "Pb", "Bi", "Po", "At", "Rn", "Fr", "Ra", "Ac", "Th", "Pa", "U", "Np", "Pu", "Am", "Cm", "Bk",
    "Cf", "Es", "Fm", "Md", "No", "Lr", "Rf", "Db", "Sg", "Bh", "Hs", "Mt", "Ds", "Rg", "Cn", "Nh",
    "Fl", "Mc", "Lv", "Ts", "Og",
];

/// Words that parse as formulas but are not chemistry in the papers Zinc reads.
const NOT_FORMULAS: &[&str] = &[
    "NaN", "CoV", "InN", "BiS", "NiCe", "CaN", "BaSiC", "HoW", "ReLU", "BSc", "MSc", "PCa", "HeLa",
    "NoSQL", "CaSe",
];

fn is_element(sym: &str) -> bool {
    ELEMENTS.contains(&sym)
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Element(String),
    Count(String),
    Open,
    Close,
    Hydrate,
    Charge { amount: String, positive: bool },
    State(&'static str),
    Isotope(String),
}

/// Plain digit for an ASCII or subscript digit.
fn count_digit(c: char) -> Option<char> {
    if c.is_ascii_digit() {
        Some(c)
    } else {
        subscript_plain(c).filter(char::is_ascii_digit)
    }
}

fn parse(word: &str) -> Option<Vec<Part>> {
    let chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut parts = Vec::new();
    let mut depth = 0i32;

    // Isotope prefix: ¹⁴C, ²³⁵U.
    let mut iso = String::new();
    while i < n {
        match superscript_plain(chars[i]).filter(char::is_ascii_digit) {
            Some(d) => {
                iso.push(d);
                i += 1;
            }
            None => break,
        }
    }
    if !iso.is_empty() {
        parts.push(Part::Isotope(iso));
    }

    while i < n {
        let c = chars[i];
        if c.is_ascii_uppercase() {
            let two = (i + 1 < n && chars[i + 1].is_ascii_lowercase())
                .then(|| [c, chars[i + 1]].iter().collect::<String>());
            if let Some(sym) = two.filter(|s| is_element(s)) {
                parts.push(Part::Element(sym));
                i += 2;
            } else if is_element(&c.to_string()) {
                parts.push(Part::Element(c.to_string()));
                i += 1;
            } else {
                return None;
            }
        } else if count_digit(c).is_some() {
            let mut digits = String::new();
            while i < n {
                match count_digit(chars[i]) {
                    Some(d) => {
                        digits.push(d);
                        i += 1;
                    }
                    None => break,
                }
            }
            // ASCII digits followed only by a sign are a charge: Ca2+, SO42-.
            let sign_follows = i < n
                && matches!(chars[i], '+' | '-' | '−')
                && (i + 1 == n || chars[i + 1] == '(');
            if sign_follows && digits.chars().all(|d| d.is_ascii_digit()) {
                let positive = chars[i] == '+';
                parts.push(Part::Charge { amount: digits, positive });
                i += 1;
            } else {
                parts.push(Part::Count(digits));
            }
        } else if c == '(' || c == '[' {
            // A state of matter: (aq), (s), (l), (g).
            let rest: String = chars[i..].iter().collect();
            let state = [("(aq)", "aqueous"), ("(s)", "solid"), ("(l)", "liquid"), ("(g)", "gas")]
                .into_iter()
                .find(|(tag, _)| rest.starts_with(tag));
            if let Some((tag, spoken)) = state {
                parts.push(Part::State(spoken));
                i += tag.chars().count();
                continue;
            }
            depth += 1;
            parts.push(Part::Open);
            i += 1;
        } else if c == ')' || c == ']' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
            parts.push(Part::Close);
            i += 1;
        } else if matches!(c, '·' | '•' | '⋅' | '∙') {
            parts.push(Part::Hydrate);
            i += 1;
        } else if matches!(c, '+' | '-' | '−' | '⁺' | '⁻') && i + 1 == n {
            parts.push(Part::Charge {
                amount: String::new(),
                positive: matches!(c, '+' | '⁺'),
            });
            i += 1;
        } else if c == '^' || superscript_plain(c).is_some() {
            // Superscript charge: ²⁺, ^2-, ⁻.
            if c == '^' {
                i += 1;
            }
            let mut amount = String::new();
            let mut sign = None;
            while i < n {
                let raw = chars[i];
                let p = if raw.is_ascii_digit() || matches!(raw, '+' | '-' | '−') {
                    Some(raw)
                } else {
                    superscript_plain(raw)
                };
                match p {
                    Some(d) if d.is_ascii_digit() && sign.is_none() => amount.push(d),
                    Some('+') if sign.is_none() => sign = Some(true),
                    Some('-' | '−') if sign.is_none() => sign = Some(false),
                    _ => break,
                }
                i += 1;
            }
            let positive = sign?;
            parts.push(Part::Charge { amount, positive });
        } else {
            return None;
        }
    }
    (depth == 0).then_some(parts)
}

/// Spoken form of a chemical formula, or `None` when `word` is not one.
///
/// A word counts as a formula only when it is clearly chemistry: it has a count, charge,
/// state or isotope (`CO2`, `Na+`), or it joins two or more elements with at least one
/// two-letter symbol (`NaCl`). A lone element (`In`, `As`, `No`) and capital-only
/// abbreviations without digits (`CO`, `IV`) are left as written.
pub fn speak_formula(word: &str) -> Option<String> {
    if word.is_empty() || NOT_FORMULAS.contains(&word) {
        return None;
    }
    let parts = parse(word)?;
    let elements = parts.iter().filter(|p| matches!(p, Part::Element(_))).count();
    if elements == 0 {
        return None;
    }
    let marked = parts.iter().any(|p| {
        matches!(
            p,
            Part::Count(_) | Part::Charge { .. } | Part::State(_) | Part::Isotope(_) | Part::Hydrate
        )
    });
    let two_letter = parts
        .iter()
        .any(|p| matches!(p, Part::Element(s) if s.chars().count() == 2));
    if !marked && !(elements >= 2 && two_letter) {
        return None;
    }
    // "B12", "F1", "H2020": a single capital and a number reads the same either way; keep
    // the words short by treating them as formulas only when the number is small.
    if elements == 1 && !two_letter
        && let Some(Part::Count(n)) = parts.get(1)
            && n.len() > 2 && parts.len() == 2 {
                return None;
            }

    let mut out: Vec<String> = Vec::new();
    let mut isotope: Option<&str> = None;
    for part in &parts {
        match part {
            Part::Element(sym) => {
                out.push(
                    sym.chars()
                        .map(|c| c.to_ascii_uppercase().to_string())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                // "¹⁴C" is read "C 14", as in "carbon-14".
                if let Some(mass) = isotope.take() {
                    out.push(mass.to_owned());
                }
            }
            Part::Count(n) => out.push(n.clone()),
            Part::Open | Part::Close => {}
            Part::Hydrate => out.push("dot".into()),
            Part::Charge { amount, positive } => {
                let sign = if *positive { "plus" } else { "minus" };
                if amount.is_empty() {
                    out.push(sign.into());
                } else {
                    out.push(format!("{amount} {sign}"));
                }
            }
            Part::State(s) => out.push((*s).into()),
            Part::Isotope(mass) => isotope = Some(mass),
        }
    }
    Some(out.join(" "))
}

#[cfg(test)]
mod tests {
    use super::speak_formula;

    #[test]
    fn common_formulas_are_spelled() {
        assert_eq!(speak_formula("H2O").as_deref(), Some("H 2 O"));
        assert_eq!(speak_formula("H₂O").as_deref(), Some("H 2 O"));
        assert_eq!(speak_formula("CO2").as_deref(), Some("C O 2"));
        assert_eq!(speak_formula("NaCl").as_deref(), Some("N A C L"));
        assert_eq!(speak_formula("Ca(OH)2").as_deref(), Some("C A O H 2"));
        assert_eq!(speak_formula("NH4+").as_deref(), Some("N H 4 plus"));
        assert_eq!(speak_formula("Ca2+").as_deref(), Some("C A 2 plus"));
        assert_eq!(speak_formula("SO₄²⁻").as_deref(), Some("S O 4 2 minus"));
        assert_eq!(speak_formula("Fe³⁺").as_deref(), Some("F E 3 plus"));
        assert_eq!(speak_formula("Cl⁻").as_deref(), Some("C L minus"));
        assert_eq!(speak_formula("NaCl(aq)").as_deref(), Some("N A C L aqueous"));
        assert_eq!(
            speak_formula("CuSO4·5H2O").as_deref(),
            Some("C U S O 4 dot 5 H 2 O")
        );
        assert_eq!(speak_formula("¹⁴C").as_deref(), Some("C 14"));
    }

    #[test]
    fn ordinary_words_are_left_alone() {
        for w in [
            "In", "As", "No", "He", "I", "CO", "IV", "Hi", "COVID19", "CD4", "DNA", "NaN", "The",
            "SARS", "Co", "H2020", "ReLU", "HeLa", "",
        ] {
            assert_eq!(speak_formula(w), None, "{w}");
        }
    }
}
