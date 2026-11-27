use unicode_normalization::UnicodeNormalization;

use crate::text::{TexFlavor, decode_entities, is_js_ws, is_lc_low, is_lu};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexOptions {
    pub flavor: TexFlavor,
    /// Write non-ASCII as LaTeX commands (otherwise keep unicode and only escape LaTeX specials).
    pub ascii: bool,
    /// Protect capitalised words in this text (titles).
    pub protect: bool,
    /// Names: letter accents in braces ({\'e}) so BibTeX sorts and abbreviates them right.
    pub creator: bool,
}

fn special_latex(ch: char) -> Option<&'static str> {
    match ch {
        '\\' => Some("\\textbackslash{}"),
        '{' => Some("\\{"),
        '}' => Some("\\}"),
        '&' => Some("\\&"),
        '%' => Some("\\%"),
        '$' => Some("\\$"),
        '#' => Some("\\#"),
        '_' => Some("\\_"),
        '~' => Some("\\textasciitilde{}"),
        '^' => Some("\\textasciicircum{}"),
        _ => None,
    }
}

fn symbol_latex(ch: char) -> Option<&'static str> {
    match ch {
        '–' => Some("--"),
        '—' => Some("---"),
        '‘' => Some("`"),
        '’' => Some("'"),
        '“' => Some("``"),
        '”' => Some("''"),
        '\u{00a0}' => Some("~"),
        '…' => Some("\\ldots{}"),
        '©' => Some("\\copyright{}"),
        '®' => Some("\\textregistered{}"),
        '£' => Some("\\pounds{}"),
        '§' => Some("\\S{}"),
        '°' => Some("\\textdegree{}"),
        '±' => Some("$\\pm$"),
        '×' => Some("$\\times$"),
        '÷' => Some("$\\div$"),
        'µ' => Some("$\\mu$"),
        '≤' => Some("$\\leq$"),
        '≥' => Some("$\\geq$"),
        '≠' => Some("$\\neq$"),
        '≈' => Some("$\\approx$"),
        '∞' => Some("$\\infty$"),
        '→' => Some("$\\rightarrow$"),
        '←' => Some("$\\leftarrow$"),
        '·' => Some("\\textperiodcentered{}"),
        '•' => Some("\\textbullet{}"),
        '−' => Some("$-$"),
        '½' => Some("$\\frac{1}{2}$"),
        '¿' => Some("?`"),
        '¡' => Some("!`"),
        'ß' => Some("{\\ss}"),
        'ø' => Some("{\\o}"),
        'Ø' => Some("{\\O}"),
        'æ' => Some("{\\ae}"),
        'Æ' => Some("{\\AE}"),
        'œ' => Some("{\\oe}"),
        'Œ' => Some("{\\OE}"),
        'ł' => Some("{\\l}"),
        'Ł' => Some("{\\L}"),
        'ı' => Some("{\\i}"),
        'ð' => Some("{\\dh}"),
        'Ð' => Some("{\\DH}"),
        'þ' => Some("{\\th}"),
        'Þ' => Some("{\\TH}"),
        'đ' => Some("{\\dj}"),
        'Đ' => Some("{\\DJ}"),
        'ŋ' => Some("{\\ng}"),
        'Ŋ' => Some("{\\NG}"),
        'å' => Some("{\\aa}"),
        'Å' => Some("{\\AA}"),
        _ => None,
    }
}

fn greek_latex(ch: char) -> Option<&'static str> {
    match ch {
        'α' => Some("alpha"),
        'β' => Some("beta"),
        'γ' => Some("gamma"),
        'δ' => Some("delta"),
        'ε' => Some("epsilon"),
        'ζ' => Some("zeta"),
        'η' => Some("eta"),
        'θ' => Some("theta"),
        'ι' => Some("iota"),
        'κ' => Some("kappa"),
        'λ' => Some("lambda"),
        'μ' => Some("mu"),
        'ν' => Some("nu"),
        'ξ' => Some("xi"),
        'π' => Some("pi"),
        'ρ' => Some("rho"),
        'σ' => Some("sigma"),
        'τ' => Some("tau"),
        'υ' => Some("upsilon"),
        'φ' => Some("phi"),
        'χ' => Some("chi"),
        'ψ' => Some("psi"),
        'ω' => Some("omega"),
        'Γ' => Some("Gamma"),
        'Δ' => Some("Delta"),
        'Θ' => Some("Theta"),
        'Λ' => Some("Lambda"),
        'Ξ' => Some("Xi"),
        'Π' => Some("Pi"),
        'Σ' => Some("Sigma"),
        'Φ' => Some("Phi"),
        'Ψ' => Some("Psi"),
        'Ω' => Some("Omega"),
        _ => None,
    }
}

fn accent_latex(mark: char) -> Option<(&'static str, bool)> {
    match mark {
        '\u{0300}' => Some(("`", false)),
        '\u{0301}' => Some(("'", false)),
        '\u{0302}' => Some(("^", false)),
        '\u{0303}' => Some(("~", false)),
        '\u{0304}' => Some(("=", false)),
        '\u{0307}' => Some((".", false)),
        '\u{0308}' => Some(("\"", false)),
        '\u{0306}' => Some(("u", true)),
        '\u{030a}' => Some(("r", true)),
        '\u{030b}' => Some(("H", true)),
        '\u{030c}' => Some(("v", true)),
        '\u{0323}' => Some(("d", true)),
        '\u{0327}' => Some(("c", true)),
        '\u{0328}' => Some(("k", true)),
        '\u{0331}' => Some(("b", true)),
        _ => None,
    }
}

fn encode_char(ch: char, o: &TexOptions, out: &mut String) {
    if let Some(sp) = special_latex(ch) {
        out.push_str(sp);
        return;
    }
    if ch == '<' || ch == '>' {
        if o.ascii && o.flavor == TexFlavor::Bibtex {
            out.push_str(if ch == '<' { "\\textless{}" } else { "\\textgreater{}" });
        } else {
            out.push(ch);
        }
        return;
    }
    if (ch as u32) < 0x80 {
        out.push(ch);
        return;
    }
    if !o.ascii {
        out.push(ch);
        return;
    }
    if let Some(sym) = symbol_latex(ch) {
        out.push_str(sym);
        return;
    }
    if let Some(g) = greek_latex(ch) {
        out.push_str("$\\");
        out.push_str(g);
        out.push('$');
        return;
    }
    let mut nfd = ch.nfd();
    if let (Some(base), Some(mark), None) = (nfd.next(), nfd.next(), nfd.next()) {
        if base.is_ascii_alphabetic() {
            if let Some((cmd, braced)) = accent_latex(mark) {
                if o.creator {
                    out.push('{');
                }
                if braced {
                    out.push('\\');
                    out.push_str(cmd);
                    out.push('{');
                    out.push(base);
                    out.push('}');
                } else if base == 'i' {
                    out.push('\\');
                    out.push_str(cmd);
                    out.push_str("{\\i}");
                } else {
                    out.push('\\');
                    out.push_str(cmd);
                    out.push(base);
                }
                if o.creator {
                    out.push('}');
                }
                return;
            }
        }
    }
    out.push(ch);
}

pub fn encode_chars(text: &str, o: &TexOptions) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.nfc() {
        encode_char(ch, o, &mut out);
    }
    out
}

// ---------------------------------------------------------------- case protection

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub nocase: bool,
}

#[inline]
fn is_leading_delim(c: char) -> bool {
    is_js_ws(c)
        || matches!(
            c,
            '\u{00a0}'
                | '.'
                | '-'
                | '\u{2000}'..='\u{206f}'
                | '\\'
                | '\''
                | '!'
                | '"'
                | '#'
                | '$'
                | '%'
                | '&'
                | '('
                | ')'
                | '*'
                | '+'
                | ','
                | '/'
                | ':'
                | ';'
                | '<'
                | '='
                | '>'
                | '?'
                | '@'
                | '['
                | ']'
                | '^'
                | '_'
                | '`'
                | '{'
                | '|'
                | '}'
                | '~'
        )
}

fn match_leading_unprotected(rest: &str) -> Option<usize> {
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !is_lu(first) {
        return None;
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if is_lc_low(ch) {
            end = idx + ch.len_utf8();
        } else {
            return if is_leading_delim(ch) { Some(end) } else { None };
        }
    }
    // Appended virtual trailing space matches [\s...]
    Some(end)
}

fn match_protected_word(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    let mut saw_upper = false;
    let mut end = 0;
    for (idx, ch) in &mut chars {
        if is_lc_low(ch) {
            end = idx + ch.len_utf8();
        } else if is_lu(ch) {
            saw_upper = true;
            end = idx + ch.len_utf8();
            break;
        } else {
            return None;
        }
    }
    if !saw_upper {
        return None;
    }
    for (idx, ch) in chars {
        if is_lu(ch) || is_lc_low(ch) {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    Some(end)
}

fn match_protected_words(rest: &str) -> Option<usize> {
    let mut pos = match_protected_word(rest)?;
    loop {
        let tail = &rest[pos..];
        let mut chars = tail.chars();
        let Some(sep) = chars.next() else {
            break;
        };
        if sep == '-' || sep == '\u{00a0}' || is_js_ws(sep) {
            let sep_len = sep.len_utf8();
            if let Some(wlen) = match_protected_word(&tail[sep_len..]) {
                pos += sep_len + wlen;
                continue;
            }
        }
        if sep == '-' {
            let after_dash = &tail[1..];
            let dlen = after_dash.bytes().take_while(|b| b.is_ascii_digit()).count();
            if dlen > 0 {
                pos += 1 + dlen;
                continue;
            }
        }
        break;
    }
    Some(pos)
}

fn match_url(rest: &str) -> Option<usize> {
    let prefix_len = if rest.starts_with("https://") {
        8
    } else if rest.starts_with("http://") {
        7
    } else if rest.starts_with("mailto://") {
        9
    } else {
        return None;
    };
    let after = &rest[prefix_len..];
    let body_len = after
        .char_indices()
        .take_while(|&(_, c)| !is_js_ws(c))
        .last()
        .map(|(idx, c)| idx + c.len_utf8())?;
    Some(prefix_len + body_len)
}

fn match_unprotected_word(rest: &str) -> Option<usize> {
    let len = rest
        .char_indices()
        .take_while(|&(_, c)| is_lu(c) || is_lc_low(c))
        .last()
        .map(|(idx, c)| idx + c.len_utf8())?;
    Some(len)
}

/// Split plain text into pieces; nocase pieces need {{...}} protection.
pub fn protect_pieces(text: &str, sentence_start: &mut bool) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut push = |t: &str, nocase: bool| {
        if let Some(last) = out.last_mut() {
            if last.nocase == nocase {
                last.text.push_str(t);
                return;
            }
        }
        out.push(Piece {
            text: t.to_owned(),
            nocase,
        });
    };

    let mut rest = text;
    while !rest.is_empty() {
        let ws_len = rest
            .char_indices()
            .take_while(|&(_, c)| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{00a0}'))
            .last()
            .map(|(idx, c)| idx + c.len_utf8());
        if let Some(len) = ws_len {
            push(&rest[..len], false);
            rest = &rest[len..];
            continue;
        }
        if rest.starts_with(':') || rest.starts_with('?') {
            push(&rest[..1], false);
            rest = &rest[1..];
            continue;
        }
        if *sentence_start {
            if let Some(len) = match_leading_unprotected(rest) {
                *sentence_start = false;
                push(&rest[..len], false);
                rest = &rest[len..];
                continue;
            }
        }
        *sentence_start = false;
        if let Some(len) = match_protected_words(rest) {
            push(&rest[..len], true);
            rest = &rest[len..];
        } else if let Some(len) = match_url(rest) {
            push(&rest[..len], true);
            rest = &rest[len..];
        } else if let Some(len) = match_unprotected_word(rest) {
            push(&rest[..len], false);
            rest = &rest[len..];
        } else {
            let ch = rest.chars().next().unwrap();
            let clen = ch.len_utf8();
            push(&rest[..clen], false);
            rest = &rest[clen..];
        }
    }
    out
}

// ---------------------------------------------------------------- HTML subset

enum HtmlTok<'a> {
    Tag { tag: String, close: bool, nocase: bool },
    Text(&'a str),
}

fn has_nocase_class(attrs: &str) -> bool {
    // /class\s*=\s*["'][^"']*nocase/i
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if bytes[i..i + 5].eq_ignore_ascii_case(b"class") {
            let mut p = i + 5;
            while p < bytes.len() && attrs[p..].chars().next().is_some_and(is_js_ws) {
                p += attrs[p..].chars().next().unwrap().len_utf8();
            }
            if p < bytes.len() && bytes[p] == b'=' {
                p += 1;
                while p < bytes.len() && attrs[p..].chars().next().is_some_and(is_js_ws) {
                    p += attrs[p..].chars().next().unwrap().len_utf8();
                }
                if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                    let q = bytes[p];
                    p += 1;
                    let start = p;
                    while p < bytes.len() && bytes[p] != q {
                        p += 1;
                    }
                    let val = &attrs[start..p];
                    if val.to_ascii_lowercase().contains("nocase") {
                        return true;
                    }
                }
            }
        }
        let ch = attrs[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

fn try_parse_tag(s: &str) -> Option<(usize, String, bool, bool)> {
    // /<(\/?)([a-zA-Z][a-zA-Z0-9]*)((?:\s[^<>]*)?)\/?>/
    let b = s.as_bytes();
    if b.first().copied() != Some(b'<') {
        return None;
    }
    let mut p = 1;
    let close = if b.get(p).copied() == Some(b'/') {
        p += 1;
        true
    } else {
        false
    };
    if p >= b.len() || !b[p].is_ascii_alphabetic() {
        return None;
    }
    let name_start = p;
    while p < b.len() && b[p].is_ascii_alphanumeric() {
        p += 1;
    }
    let tag = s[name_start..p].to_ascii_lowercase();
    if p < b.len() && s[p..].chars().next().is_some_and(is_js_ws) {
        let attrs_start = p;
        while p < b.len() {
            if b[p] == b'<' {
                return None;
            }
            if b[p] == b'>' {
                let mut attrs = &s[attrs_start..p];
                if attrs.ends_with('/') {
                    attrs = &attrs[..attrs.len() - 1];
                }
                let nocase = tag == "nc" || (tag == "span" && has_nocase_class(attrs));
                return Some((p + 1, tag, close, nocase));
            }
            p += 1;
        }
        return None;
    }
    if p < b.len() && b[p] == b'/' {
        p += 1;
    }
    if p < b.len() && b[p] == b'>' {
        let nocase = tag == "nc";
        return Some((p + 1, tag, close, nocase));
    }
    None
}

fn tokenize_html(html: &str) -> Vec<HtmlTok<'_>> {
    let mut out = Vec::new();
    let mut last = 0;
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            if let Some((len, tag, close, nocase)) = try_parse_tag(&html[i..]) {
                if i > last {
                    out.push(HtmlTok::Text(&html[last..i]));
                }
                out.push(HtmlTok::Tag { tag, close, nocase });
                i += len;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last < html.len() {
        out.push(HtmlTok::Text(&html[last..]));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagKind {
    Nocase,
    Fmt,
    Other,
}

/// Encode a literal text field. `html` allows the simple tags; plain text is escaped as is.
/// Protected words come out as {{Word}} (BBT's brace protection).
pub fn text_to_latex(source: &str, o: &TexOptions, html: bool) -> String {
    let toks = if html {
        tokenize_html(source)
    } else {
        vec![HtmlTok::Text(source)]
    };
    let mut sentence = true;
    let mut out = String::with_capacity(source.len() + 8);
    let mut nocase_depth: usize = 0;
    let mut closers: Vec<&'static str> = Vec::new();
    let mut kinds: Vec<TagKind> = Vec::new();
    let emph = if o.flavor == TexFlavor::Bibtex {
        "\\emph{"
    } else {
        "\\mkbibemph{"
    };

    for t in toks {
        match t {
            HtmlTok::Tag { tag, close, nocase } => {
                if !close {
                    if tag == "br" {
                        out.push_str("\\\\ ");
                    } else if nocase {
                        kinds.push(TagKind::Nocase);
                        nocase_depth += 1;
                        out.push_str("{{");
                        closers.push("}}");
                    } else {
                        let cmd = match tag.as_str() {
                            "i" | "em" => Some(emph),
                            "b" | "strong" => Some("\\textbf{"),
                            "sup" => Some("\\textsuperscript{"),
                            "sub" => Some("\\textsubscript{"),
                            "sc" => Some("\\textsc{"),
                            "code" | "tt" => Some("\\texttt{"),
                            _ => None,
                        };
                        if let Some(c) = cmd {
                            kinds.push(TagKind::Fmt);
                            out.push_str(c);
                            closers.push("}");
                        } else {
                            kinds.push(TagKind::Other);
                        }
                    }
                } else {
                    match kinds.pop() {
                        Some(TagKind::Nocase) => {
                            nocase_depth = nocase_depth.saturating_sub(1);
                            if let Some(c) = closers.pop() {
                                out.push_str(c);
                            }
                        }
                        Some(TagKind::Fmt) => {
                            if let Some(c) = closers.pop() {
                                out.push_str(c);
                            }
                        }
                        Some(TagKind::Other) | None => {}
                    }
                }
            }
            HtmlTok::Text(raw) => {
                let text_owned;
                let text = if html {
                    text_owned = decode_entities(raw);
                    text_owned.as_str()
                } else {
                    raw
                };
                if nocase_depth > 0 || !o.protect {
                    if o.protect {
                        sentence = false;
                    }
                    out.push_str(&encode_chars(text, o));
                    continue;
                }
                for p in protect_pieces(text, &mut sentence) {
                    let enc = encode_chars(&p.text, o);
                    if p.nocase {
                        out.push_str("{{");
                        out.push_str(&enc);
                        out.push_str("}}");
                    } else {
                        out.push_str(&enc);
                    }
                }
            }
        }
    }
    while let Some(c) = closers.pop() {
        out.push_str(c);
    }
    out
}

/// Verbatim fields (url, doi, file): only unbalanced braces are removed.
pub fn verbatim(value: &str) -> String {
    let mut stack: Vec<usize> = Vec::new();
    let mut remove = vec![false; value.len()];
    let bytes = value.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            stack.push(i);
        } else if b == b'}' {
            if stack.pop().is_none() {
                remove[i] = true;
            }
        }
    }
    for pos in stack {
        remove[pos] = true;
    }
    if !remove.iter().any(|&r| r) {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    for (i, ch) in value.char_indices() {
        if !remove[i] {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn balanced(s: &str) -> bool {
        let mut depth = 0isize;
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
        }
        depth == 0
    }

    #[test]
    fn case_protection_pieces_and_titles() {
        let mut s = true;
        assert_eq!(
            protect_pieces("Using Foo Bar here", &mut s),
            vec![
                Piece { text: "Using ".to_owned(), nocase: false },
                Piece { text: "Foo Bar".to_owned(), nocase: true },
                Piece { text: " here".to_owned(), nocase: false },
            ]
        );

        let o = TexOptions {
            flavor: TexFlavor::Biblatex,
            ascii: false,
            protect: true,
            creator: false,
        };
        assert_eq!(
            text_to_latex("Technical Report: Towards a Formally Verified Proof Assistant", &o, true),
            "Technical {{Report}}: {{Towards}} a {{Formally Verified Proof Assistant}}"
        );
        assert_eq!(
            text_to_latex("ELUDE: Generating explanations with GPT-3 on DNA", &o, true),
            "{{ELUDE}}: {{Generating}} explanations with {{GPT-3}} on {{DNA}}"
        );
        assert_eq!(
            text_to_latex("On <i>Homo sapiens</i> and <span class=\"nocase\">iPhone</span> use", &o, true),
            "On \\mkbibemph{{{Homo}} sapiens} and {{iPhone}} use"
        );
        let o_bib = TexOptions {
            flavor: TexFlavor::Bibtex,
            ascii: true,
            protect: true,
            creator: false,
        };
        assert_eq!(text_to_latex("On <i>Homo</i> use", &o_bib, true), "On \\emph{{{Homo}}} use");
    }

    #[test]
    fn unicode_and_specials() {
        let o_bib = TexOptions {
            flavor: TexFlavor::Bibtex,
            ascii: true,
            protect: false,
            creator: false,
        };
        assert_eq!(
            text_to_latex("café society: naïve ångström über-ideas", &o_bib, true),
            "caf\\'e society: na\\\"{\\i}ve {\\aa}ngstr\\\"om \\\"uber-ideas"
        );
        let o_creator = TexOptions {
            flavor: TexFlavor::Bibtex,
            ascii: true,
            protect: false,
            creator: true,
        };
        assert_eq!(encode_chars("Ngọc", &o_creator), "Ng{\\d{o}}c");
        assert_eq!(encode_chars("Vũ", &o_creator), "V{\\~u}");

        let o_blx = TexOptions {
            flavor: TexFlavor::Biblatex,
            ascii: false,
            protect: false,
            creator: false,
        };
        assert_eq!(text_to_latex("50% of r&d_cost #1 $5", &o_blx, true), "50\\% of r\\&d\\_cost \\#1 \\$5");
        assert_eq!(encode_chars("日本語", &o_bib), "日本語");
    }

    #[test]
    fn verbatim_and_fuzz_cases() {
        assert_eq!(verbatim("http://a.b/{c}"), "http://a.b/{c}");
        assert_eq!(verbatim("a{b}c}d{e"), "a{b}cde");
        assert_eq!(verbatim("}}{{"), "");

        let cases = [
            "<i>unclosed",
            "<i>a<b>b</i>",
            "<span class='nocase'>foo",
            "a < b &amp; &#233; > c",
            "{{{}}{{",
            "\\{ \\} \\\\",
            "ÅÄÖ ßß ñ αβγ Ω –—‘’“”…",
        ];
        for c in cases {
            for flavor in [TexFlavor::Bibtex, TexFlavor::Biblatex] {
                for ascii in [false, true] {
                    for protect in [false, true] {
                        let o = TexOptions {
                            flavor,
                            ascii,
                            protect,
                            creator: false,
                        };
                        assert!(balanced(&text_to_latex(c, &o, true)), "unbalanced for {c}");
                        assert!(balanced(&text_to_latex(c, &o, false)), "unbalanced raw for {c}");
                    }
                }
            }
        }
    }

    #[test]
    fn known_unicode_ascii_roundtrip_and_utf8_safety() {
        let known = concat!(
            "áéíóúàèìòùâêîôûäëïöüãñõçåÅøØæÆœŒßłŁıðÞþđĐŋ",
            "ÁÉÍÓÚÀÈÌÒÙÂÊÎÔÛÄËÏÖÜÃÑÕÇ",
            "ćčďěňřšťžůýŕĺľśźżąęĆČĎĚŇŘŠŤŽŮÝ",
            "αβγδεζηθικλμνξπρστυφχψωΓΔΘΛΞΠΣΦΨΩ",
            "–—‘’“”…©®£§°±×÷µ≤≥≠≈∞→←·•−½¿¡"
        );
        for flavor in [TexFlavor::Bibtex, TexFlavor::Biblatex] {
            for protect in [false, true] {
                for creator in [false, true] {
                    let o = TexOptions {
                        flavor,
                        ascii: true,
                        protect,
                        creator,
                    };
                    let enc = encode_chars(known, &o);
                    assert!(enc.is_ascii(), "non-ASCII in encode_chars: {enc}");
                    assert!(balanced(&enc));
                    let tex = text_to_latex(known, &o, true);
                    assert!(tex.is_ascii(), "non-ASCII in text_to_latex: {tex}");
                    assert!(balanced(&tex));
                }
            }
        }
        // Arbitrary UTF-8 / NUL / emoji / malformed HTML never panics
        let messy = [
            "\0\0{<span class='nocase'>é\0</span>}",
            "😀😀😀 <i>日本語</i> &amp; &#x1F600; <",
            "a\u{0301}\u{0302} {{{}}}",
            &"Aa AB- <i> {{ é A <nc>".repeat(500),
        ];
        for s in messy {
            let o = TexOptions {
                flavor: TexFlavor::Bibtex,
                ascii: true,
                protect: true,
                creator: false,
            };
            assert!(balanced(&text_to_latex(s, &o, true)));
            let v = verbatim(s);
            assert_eq!(verbatim(&v), v);
        }
    }
}
