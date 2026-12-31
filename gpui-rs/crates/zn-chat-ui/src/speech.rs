//! An answer as text for a voice: what Read Aloud does for a paper, for Markdown.
//!
//! Formulas are put in words, small tables are read row by row, and code, diagrams and large
//! tables are only announced. The result goes through the same speech rules as a paper
//! ([`zn_speech::speak_text`]), with the user's Read Aloud choices.

use std::iter::Peekable;
use std::str::Chars;

use zn_speech::{MathReading, SpeechOptions, speak_formula, speak_text, symbols};

use crate::contract::TrustedCitations;
use crate::rich_markdown::{MdBlock, MdInline, parse_safe_markdown_ast};
use crate::security::BlockedImageLog;

/// The most text given to a voice at once, so that online voices start soon.
pub const MAX_PIECE_BYTES: usize = 600;
/// A table with more rows or columns than these is only described.
const MAX_TABLE_ROWS: usize = 8;
const MAX_TABLE_COLUMNS: usize = 5;
/// Deeper nesting than this in a formula is not spelled.
const MAX_MATH_DEPTH: usize = 12;

/// Whether an answer holds a table, a formula or code, which a model can explain better than
/// Zinc's own rules.
pub fn has_hard_parts(blocks: &[MdBlock]) -> bool {
    fn formula(inlines: &[MdInline]) -> bool {
        inlines.iter().any(|i| match i {
            MdInline::InlineMath(_) => true,
            MdInline::Strong(inner)
            | MdInline::Emphasis(inner)
            | MdInline::Strikethrough(inner) => formula(inner),
            _ => false,
        })
    }
    blocks.iter().any(|block| match block {
        MdBlock::CodeBlock { .. } | MdBlock::DisplayMath(_) | MdBlock::Table { .. } => true,
        MdBlock::Paragraph(inlines) | MdBlock::Heading { inlines, .. } => formula(inlines),
        MdBlock::BlockQuote(inner) => has_hard_parts(inner),
        MdBlock::List { items, .. } => items.iter().any(|i| has_hard_parts(&i.blocks)),
        MdBlock::Rule => false,
    })
}

/// Markdown written for listening, such as a model's rewriting of an answer, as the pieces to
/// speak.
pub fn spoken_markdown(markdown: &str, options: &SpeechOptions) -> Vec<String> {
    let blocks = parse_safe_markdown_ast(
        markdown,
        &TrustedCitations::empty(),
        &BlockedImageLog::new(0),
    );
    spoken_answer(&blocks, options)
}

/// The pieces to speak, in order.
pub fn spoken_answer(blocks: &[MdBlock], options: &SpeechOptions) -> Vec<String> {
    let mut options = options.clone();
    // An address read letter by letter helps nobody, and a heading of an answer is no
    // reference list.
    options.shorten_links = true;
    options.skip_references = false;
    let mut written = Vec::new();
    for block in blocks {
        write_block(block, &options, &mut written);
    }
    let mut pieces = Vec::new();
    for text in written {
        split(&speak_text(&text, &options), &mut pieces);
    }
    pieces
}

/// Adds `spoken` to `pieces`, cut after sentences (else after words) to the piece length.
fn split(spoken: &str, pieces: &mut Vec<String>) {
    let mut rest = spoken.trim();
    while rest.len() > MAX_PIECE_BYTES {
        let mut end = MAX_PIECE_BYTES;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let head = &rest[..end];
        let cut = [". ", "? ", "! ", "; "]
            .iter()
            .filter_map(|stop| head.rfind(stop).map(|at| at + 1))
            .max()
            .or_else(|| head.rfind(' '))
            .unwrap_or(end);
        pieces.push(rest[..cut].trim_end().to_owned());
        rest = rest[cut..].trim_start();
    }
    if rest.chars().any(char::is_alphanumeric) {
        pieces.push(rest.to_owned());
    }
}

fn write_block(block: &MdBlock, options: &SpeechOptions, out: &mut Vec<String>) {
    match block {
        MdBlock::Paragraph(inlines) | MdBlock::Heading { inlines, .. } => {
            out.push(inline_text(inlines, options));
        }
        MdBlock::CodeBlock { lang, .. } => out.push(
            match lang.as_deref() {
                Some("mermaid") => "A diagram is shown here.",
                Some("zinc-ui") => "A chart or table of Zinc is shown here.",
                _ => "Code block, not read.",
            }
            .to_owned(),
        ),
        MdBlock::DisplayMath(tex) => match options.math {
            MathReading::Read => out.push(formula(tex, options)),
            MathReading::Announce => out.push("Formula.".to_owned()),
            MathReading::Skip => {}
        },
        MdBlock::BlockQuote(inner) => {
            for block in inner {
                write_block(block, options, out);
            }
        }
        MdBlock::List { items, .. } => {
            for block in items.iter().flat_map(|item| &item.blocks) {
                write_block(block, options, out);
            }
        }
        MdBlock::Table { head, rows, .. } => write_table(head, rows, options, out),
        MdBlock::Rule => {}
    }
}

fn write_table(
    head: &[Vec<MdInline>],
    rows: &[Vec<Vec<MdInline>>],
    options: &SpeechOptions,
    out: &mut Vec<String>,
) {
    let names: Vec<String> = head.iter().map(|cell| inline_text(cell, options)).collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(names.len());
    if rows.len() > MAX_TABLE_ROWS || columns > MAX_TABLE_COLUMNS {
        out.push(format!(
            "A table with {} rows, not read. Its columns are: {}.",
            rows.len(),
            names.join(", ")
        ));
        return;
    }
    out.push("Table.".to_owned());
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let value = inline_text(cell, options);
                match names.get(i).filter(|n| !n.is_empty()) {
                    Some(name) => format!("{name}: {value}"),
                    None => value,
                }
            })
            .collect();
        out.push(format!("{}.", cells.join("; ")));
    }
}

fn inline_text(inlines: &[MdInline], options: &SpeechOptions) -> String {
    fn walk(inlines: &[MdInline], options: &SpeechOptions, out: &mut String) {
        for inline in inlines {
            match inline {
                MdInline::Text(text) | MdInline::Code(text) => out.push_str(text),
                MdInline::Strong(inner)
                | MdInline::Emphasis(inner)
                | MdInline::Strikethrough(inner) => walk(inner, options, out),
                MdInline::InlineMath(tex) => out.push_str(&formula(tex, options)),
                MdInline::Citation { label, .. } => {
                    if !options.skip_citations {
                        out.push_str(label);
                    }
                }
                MdInline::SoftBreak | MdInline::HardBreak => out.push(' '),
            }
        }
    }
    let mut out = String::new();
    walk(inlines, options, &mut out);
    if options.skip_citations {
        // What a left out citation stood in: "shown ( )." becomes "shown.".
        out = out.split_whitespace().collect::<Vec<_>>().join(" ");
        for (gap, plain) in [(" ()", ""), ("()", ""), (" .", "."), (" ,", ","), (" ;", ";")] {
            out = out.replace(gap, plain);
        }
    }
    out
}

fn formula(tex: &str, options: &SpeechOptions) -> String {
    latex_words(tex, options.chemistry).unwrap_or_else(|| "formula".to_owned())
}

/// `tex` as words, or `None` when it holds something that cannot be put in words here.
pub fn latex_words(tex: &str, chemistry: bool) -> Option<String> {
    let mut chars = tex.chars().peekable();
    let words = Math { chemistry }.sequence(&mut chars, None, 0)?;
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    (!words.is_empty()).then(|| words.replace(" ,", ","))
}

struct Math {
    chemistry: bool,
}

type Source<'a> = Peekable<Chars<'a>>;

impl Math {
    fn sequence(&self, chars: &mut Source<'_>, until: Option<char>, depth: usize) -> Option<String> {
        if depth > MAX_MATH_DEPTH {
            return None;
        }
        let mut out = String::new();
        while let Some(c) = chars.next() {
            if Some(c) == until {
                return Some(out);
            }
            match c {
                '{' => say(&mut out, &self.sequence(chars, Some('}'), depth + 1)?),
                '}' | '&' => return None,
                '^' => {
                    let power = self.argument(chars, depth)?;
                    match power.as_str() {
                        "2" => say(&mut out, "squared"),
                        "3" => say(&mut out, "cubed"),
                        "prime" | "degrees" => say(&mut out, &power),
                        _ => say(&mut out, &format!("to the {power}")),
                    }
                }
                '_' => say(&mut out, &format!("sub {}", self.argument(chars, depth)?)),
                '\\' => self.command(chars, &mut out, depth)?,
                '=' => say(&mut out, "equals"),
                '+' => say(&mut out, "plus"),
                '-' | '\u{2212}' => say(&mut out, "minus"),
                '<' => say(&mut out, "is less than"),
                '>' => say(&mut out, "is greater than"),
                '/' => say(&mut out, "over"),
                '*' => say(&mut out, "times"),
                '\'' => say(&mut out, "prime"),
                '~' => say(&mut out, ""),
                c if c.is_ascii_digit() => {
                    let mut number = c.to_string();
                    while let Some(&n) = chars.peek().filter(|n| n.is_ascii_digit() || **n == '.') {
                        number.push(n);
                        chars.next();
                    }
                    say(&mut out, &number);
                }
                // Each letter is a variable of its own: "mc" is "m c".
                c if c.is_alphabetic() && c.is_ascii() => say(&mut out, c.encode_utf8(&mut [0; 4])),
                c if c.is_whitespace() => {}
                c if c.is_ascii() => out.push(c),
                c => match symbols::greek_name(c).or_else(|| symbols::symbol_words(c, self.chemistry))
                {
                    Some(word) => say(&mut out, word),
                    None => say(&mut out, c.encode_utf8(&mut [0; 4])),
                },
            }
        }
        until.is_none().then_some(out)
    }

    /// The next group or single token, in words.
    fn argument(&self, chars: &mut Source<'_>, depth: usize) -> Option<String> {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next()? {
            '{' => Some(tidy(&self.sequence(chars, Some('}'), depth + 1)?)),
            '\\' => {
                let mut out = String::new();
                self.command(chars, &mut out, depth + 1)?;
                Some(tidy(&out))
            }
            '}' | '^' | '_' | '&' => None,
            '*' => Some("star".to_owned()),
            '+' => Some("plus".to_owned()),
            '-' => Some("minus".to_owned()),
            '\'' => Some("prime".to_owned()),
            c => Some(c.to_string()),
        }
    }

    /// The text of a `{...}` group as written.
    fn raw_group(chars: &mut Source<'_>) -> Option<String> {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next()? != '{' {
            return None;
        }
        let (mut out, mut open) = (String::new(), 0usize);
        for c in chars.by_ref() {
            match c {
                '{' => open += 1,
                '}' if open == 0 => return Some(out),
                '}' => open -= 1,
                _ => {
                    out.push(c);
                }
            }
        }
        None
    }

    fn command(&self, chars: &mut Source<'_>, out: &mut String, depth: usize) -> Option<()> {
        if depth > MAX_MATH_DEPTH {
            return None;
        }
        let mut name = String::new();
        while let Some(&c) = chars.peek().filter(|c| c.is_ascii_alphabetic()) {
            name.push(c);
            chars.next();
        }
        if name.is_empty() {
            match chars.next()? {
                ',' | ';' | ':' | '!' | ' ' => {}
                '\\' => say(out, ","),
                '%' => say(out, "percent"),
                '$' => say(out, "dollars"),
                '|' => say(out, "norm"),
                c @ ('{' | '}' | '#' | '&' | '_') => out.push(c),
                _ => return None,
            }
            return Some(());
        }
        if let Some(word) = command_word(&name) {
            say(out, word);
            return Some(());
        }
        match name.as_str() {
            "alpha" | "beta" | "gamma" | "delta" | "epsilon" | "zeta" | "eta" | "theta"
            | "iota" | "kappa" | "lambda" | "mu" | "nu" | "xi" | "pi" | "rho" | "sigma" | "tau"
            | "upsilon" | "phi" | "chi" | "psi" | "omega" => say(out, &name),
            "Gamma" | "Delta" | "Theta" | "Lambda" | "Xi" | "Pi" | "Sigma" | "Upsilon" | "Phi"
            | "Psi" | "Omega" => say(out, &format!("capital {}", name.to_ascii_lowercase())),
            "frac" | "dfrac" | "tfrac" => {
                let top = self.argument(chars, depth)?;
                let bottom = self.argument(chars, depth)?;
                say(out, &format!("{top} over {bottom}"));
            }
            "sqrt" => {
                let mut root = "square root".to_owned();
                if chars.peek() == Some(&'[') {
                    chars.next();
                    let n = self.sequence(chars, Some(']'), depth + 1)?;
                    root = format!("root {}", tidy(&n));
                }
                say(out, &format!("{root} of {}", self.argument(chars, depth)?));
            }
            "sum" => self.big_operator("sum", chars, out, depth)?,
            "prod" => self.big_operator("product", chars, out, depth)?,
            "int" => self.big_operator("integral", chars, out, depth)?,
            "text" | "textbf" | "textit" | "texttt" | "mathrm" | "mathbf" | "mathit"
            | "mathsf" | "mathtt" | "mathcal" | "mathbb" | "operatorname" => {
                say(out, &Self::raw_group(chars)?);
            }
            "boldsymbol" | "bm" => say(out, &self.argument(chars, depth)?),
            "hat" | "widehat" => say(out, &format!("{} hat", self.argument(chars, depth)?)),
            "bar" | "overline" => say(out, &format!("{} bar", self.argument(chars, depth)?)),
            "tilde" | "widetilde" => say(out, &format!("{} tilde", self.argument(chars, depth)?)),
            "dot" => say(out, &format!("{} dot", self.argument(chars, depth)?)),
            "vec" => say(out, &format!("vector {}", self.argument(chars, depth)?)),
            "ce" => {
                let written = Self::raw_group(chars)?;
                say(out, &speak_formula(&written).unwrap_or(written));
            }
            // How a formula is set, not what it says.
            "left" | "right" => {
                if chars.peek() == Some(&'.') {
                    chars.next();
                }
            }
            "big" | "Big" | "bigl" | "bigr" | "Bigl" | "Bigr" | "displaystyle" | "textstyle"
            | "limits" | "nolimits" | "quad" | "qquad" => {}
            _ => return None,
        }
        Some(())
    }

    /// A sum, product or integral with its bounds: "sum from i equals 1 to n of".
    fn big_operator(
        &self,
        name: &str,
        chars: &mut Source<'_>,
        out: &mut String,
        depth: usize,
    ) -> Option<()> {
        let (mut from, mut to) = (None, None);
        loop {
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            match chars.peek() {
                Some('_') => {
                    chars.next();
                    from = Some(self.argument(chars, depth)?);
                }
                Some('^') => {
                    chars.next();
                    to = Some(self.argument(chars, depth)?);
                }
                _ => break,
            }
        }
        say(out, name);
        if let Some(from) = from {
            say(out, &format!("from {from}"));
            if let Some(to) = to {
                say(out, &format!("to {to}"));
            }
        }
        say(out, "of");
        Some(())
    }
}

fn say(out: &mut String, word: &str) {
    out.push(' ');
    out.push_str(word);
    out.push(' ');
}

fn tidy(words: &str) -> String {
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Commands that are one word or phrase.
fn command_word(name: &str) -> Option<&'static str> {
    Some(match name {
        "leq" | "le" => "is less than or equal to",
        "geq" | "ge" => "is greater than or equal to",
        "neq" | "ne" => "is not equal to",
        "ll" => "is much less than",
        "gg" => "is much greater than",
        "approx" => "is approximately",
        "equiv" => "is equivalent to",
        "propto" => "is proportional to",
        "sim" => "is distributed as",
        "in" => "in",
        "notin" => "not in",
        "subset" | "subseteq" => "is a subset of",
        "cup" => "union",
        "cap" => "intersection",
        "times" => "times",
        "cdot" => "times",
        "div" => "divided by",
        "pm" => "plus or minus",
        "mp" => "minus or plus",
        "to" | "rightarrow" | "longrightarrow" => "goes to",
        "Rightarrow" | "implies" => "implies",
        "iff" | "Leftrightarrow" => "if and only if",
        "mapsto" => "maps to",
        "infty" => "infinity",
        "partial" => "partial",
        "nabla" => "nabla",
        "forall" => "for all",
        "exists" => "there exists",
        "mid" => "given",
        "ell" => "l",
        "prime" => "prime",
        "circ" => "degrees",
        "ldots" | "cdots" | "dots" => "dot dot dot",
        "lim" => "limit",
        "log" => "log",
        "ln" => "natural log",
        "exp" => "exp",
        "sin" => "sine",
        "cos" => "cosine",
        "tan" => "tangent",
        "max" => "maximum",
        "min" => "minimum",
        "argmax" => "arg max",
        "argmin" => "arg min",
        "det" => "determinant",
        "Pr" => "probability",
        "varepsilon" => "epsilon",
        "vartheta" => "theta",
        "varphi" => "phi",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spoken(markdown: &str, options: &SpeechOptions) -> String {
        let blocks = parse_safe_markdown_ast(
            markdown,
            &TrustedCitations::empty(),
            &BlockedImageLog::new(0),
        );
        spoken_answer(&blocks, options).join(" | ")
    }

    #[test]
    fn formulas_are_put_in_words_and_unknown_ones_are_named() {
        let said = spoken(
            r"Energy is $E = mc^2$ and $\frac{a}{b} \leq \sqrt{x_i}$, not $\foo{x}$.",
            &SpeechOptions::default(),
        );
        assert!(said.contains("E equals m c squared"), "{said}");
        assert!(said.contains("a over b is less than or equal to square root of x sub i"), "{said}");
        assert!(said.contains("not formula."), "{said}");
        assert_eq!(
            latex_words(r"\sum_{i=1}^{n} \alpha_i", true).as_deref(),
            Some("sum from i equals 1 to n of alpha sub i")
        );
        assert_eq!(latex_words(r"\begin{matrix} a & b \end{matrix}", true), None);
    }

    #[test]
    fn a_displayed_formula_follows_the_read_aloud_choice() {
        let mut options = SpeechOptions::default();
        let answer = "Before.\n\n$$x^2$$\n\nAfter.";
        assert_eq!(spoken(answer, &options), "Before. | x squared | After.");
        options.math = MathReading::Skip;
        assert_eq!(spoken(answer, &options), "Before. | After.");
        options.math = MathReading::Announce;
        assert_eq!(spoken(answer, &options), "Before. | Formula. | After.");
    }

    #[test]
    fn code_is_not_read_and_links_and_citations_are_not_spelled() {
        let said = spoken(
            "See https://example.org/a/b?c=1 (Smith et al., 2020).\n\n```python\nprint('secret')\n```",
            &SpeechOptions::default(),
        );
        assert!(said.contains("See link"), "{said}");
        assert!(!said.contains("example") && !said.contains("Smith"), "{said}");
        assert!(said.contains("Code block, not read."), "{said}");
        assert!(!said.contains("secret"), "{said}");
    }

    #[test]
    fn a_small_table_is_read_by_row_and_a_large_one_is_described() {
        let small = spoken(
            "| Group | Cases |\n|---|---|\n| A | 4 |\n| B | 7 |",
            &SpeechOptions::default(),
        );
        assert!(small.contains("Group: A; Cases: 4."), "{small}");
        let rows: String = (0..20).map(|i| format!("| r{i} | {i} |\n")).collect();
        let large = spoken(&format!("| Group | Cases |\n|---|---|\n{rows}"), &SpeechOptions::default());
        assert!(large.contains("20 rows, not read"), "{large}");
        assert!(large.contains("Group, Cases"), "{large}");
        assert!(!large.contains("r7"), "{large}");
    }

    #[test]
    fn long_text_is_cut_after_sentences() {
        let text = "One sentence of a long answer. ".repeat(60);
        let blocks = [MdBlock::Paragraph(vec![MdInline::Text(text.clone())])];
        let pieces = spoken_answer(&blocks, &SpeechOptions::default());
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|p| p.len() <= MAX_PIECE_BYTES && p.ends_with('.')));
        assert_eq!(pieces.join(" "), text.trim());
    }
}
