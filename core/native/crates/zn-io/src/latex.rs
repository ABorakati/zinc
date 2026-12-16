use unicode_normalization::UnicodeNormalization;

const LB: char = '\u{e000}';
const RB: char = '\u{e001}';
const BS: char = '\u{e002}';
const TILDE: char = '\u{e003}';

fn accent_mark(cmd: u8) -> Option<char> {
    match cmd {
        b'`' => Some('\u{0300}'),
        b'\'' => Some('\u{0301}'),
        b'^' => Some('\u{0302}'),
        b'~' => Some('\u{0303}'),
        b'=' => Some('\u{0304}'),
        b'u' => Some('\u{0306}'),
        b'.' => Some('\u{0307}'),
        b'"' => Some('\u{0308}'),
        b'r' => Some('\u{030a}'),
        b'H' => Some('\u{030b}'),
        b'v' => Some('\u{030c}'),
        b'd' => Some('\u{0323}'),
        b'c' => Some('\u{0327}'),
        b'k' => Some('\u{0328}'),
        b'b' => Some('\u{0331}'),
        _ => None,
    }
}

fn special_cmd(name: &str) -> Option<&'static str> {
    match name {
        "ss" => Some("\u{00df}"),
        "o" => Some("\u{00f8}"),
        "O" => Some("\u{00d8}"),
        "ae" => Some("\u{00e6}"),
        "AE" => Some("\u{00c6}"),
        "oe" => Some("\u{0153}"),
        "OE" => Some("\u{0152}"),
        "aa" => Some("\u{00e5}"),
        "AA" => Some("\u{00c5}"),
        "l" => Some("\u{0142}"),
        "L" => Some("\u{0141}"),
        "i" => Some("i"),
        "j" => Some("j"),
        "dh" => Some("\u{00f0}"),
        "DH" => Some("\u{00d0}"),
        "th" => Some("\u{00fe}"),
        "TH" => Some("\u{00de}"),
        "dj" => Some("\u{0111}"),
        "DJ" => Some("\u{0110}"),
        "ng" => Some("\u{014b}"),
        "NG" => Some("\u{014a}"),
        _ => None,
    }
}

fn skip_empty_braces(s: &str, pos: usize) -> usize {
    let b = s.as_bytes();
    let mut p = pos;
    while p < b.len() && b[p].is_ascii_whitespace() {
        p += 1;
    }
    if p + 1 < b.len() && b[p] == b'{' && b[p + 1] == b'}' {
        p + 2
    } else {
        pos
    }
}

/// Parse `(?:\{\s*(?:\\([ij])|([A-Za-z]))\s*\}|\\([ij])(?![A-Za-z])|([A-Za-z]))` at `pos`.
fn parse_accent_letter(s: &str, pos: usize) -> Option<(char, usize)> {
    let b = s.as_bytes();
    if pos >= b.len() {
        return None;
    }
    if b[pos] == b'{' {
        let mut p = pos + 1;
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        let letter = if p + 1 < b.len() && b[p] == b'\\' && (b[p + 1] == b'i' || b[p + 1] == b'j') {
            let c = b[p + 1] as char;
            p += 2;
            c
        } else if p < b.len() && b[p].is_ascii_alphabetic() {
            let c = b[p] as char;
            p += 1;
            c
        } else {
            return None;
        };
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < b.len() && b[p] == b'}' {
            return Some((letter, p + 1));
        }
        return None;
    }
    if b[pos] == b'\\' && pos + 1 < b.len() && (b[pos + 1] == b'i' || b[pos + 1] == b'j') {
        if pos + 2 >= b.len() || !b[pos + 2].is_ascii_alphabetic() {
            return Some((b[pos + 1] as char, pos + 2));
        }
        return None;
    }
    if b[pos].is_ascii_alphabetic() {
        return Some((b[pos] as char, pos + 1));
    }
    None
}

fn compose_accent(letter: char, mark: char, out: &mut String) {
    let mut pair = String::with_capacity(4);
    pair.push(letter);
    pair.push(mark);
    for ch in pair.nfc() {
        out.push(ch);
    }
}

/// Exact port of `fromLatex` in `core/src/io/latex.ts`.
pub(crate) fn from_latex(input: &str) -> String {
    if !input.as_bytes().iter().any(|&b| matches!(b, b'\\' | b'{' | b'}' | b'~' | b'-' | b'`' | b'\'')) {
        // Fast path: only whitespace normalization
        return finish_ws(input);
    }

    // Pass 1: escapes & placeholders
    let mut s = String::with_capacity(input.len());
    let mut i = 0;
    let b = input.as_bytes();
    while i < b.len() {
        let Some(rel) = memchr::memchr(b'\\', &b[i..]) else {
            s.push_str(&input[i..]);
            break;
        };
        let hit = i + rel;
        if hit > i {
            s.push_str(&input[i..hit]);
        }
        i = hit;
        if i + 1 < b.len() {
            let rest = &input[i + 1..];
            if rest.starts_with("textbackslash") {
                s.push(BS);
                i = skip_empty_braces(input, i + 1 + 13);
                continue;
            }
            if rest.starts_with("backslash") {
                s.push(BS);
                i = skip_empty_braces(input, i + 1 + 9);
                continue;
            }
            if rest.starts_with("textasciitilde") {
                s.push(TILDE);
                i = skip_empty_braces(input, i + 1 + 14);
                continue;
            }
            if rest.starts_with("textasciicircum") {
                s.push('^');
                i = skip_empty_braces(input, i + 1 + 15);
                continue;
            }
            if rest.starts_with("^{}") {
                s.push('^');
                i += 4;
                continue;
            }
            let next = b[i + 1];
            if matches!(next, b'&' | b'%' | b'$' | b'#' | b'_') {
                s.push(next as char);
                i += 2;
                continue;
            }
            if next == b'{' {
                s.push(LB);
                i += 2;
                continue;
            }
            if next == b'}' {
                s.push(RB);
                i += 2;
                continue;
            }
        }
        s.push('\\');
        i += 1;
    }

    // Pass 2: symbol accents \` \' \^ \~ \= \" \.
    {
        let mut out = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut p = 0;
        while p < bytes.len() {
            let Some(rel) = memchr::memchr(b'\\', &bytes[p..]) else {
                out.push_str(&s[p..]);
                break;
            };
            let hit = p + rel;
            if hit > p {
                out.push_str(&s[p..hit]);
            }
            p = hit;
            if p + 1 < bytes.len()
                && matches!(bytes[p + 1], b'`' | b'\'' | b'^' | b'~' | b'=' | b'"' | b'.')
                && let Some(mark) = accent_mark(bytes[p + 1])
            {
                let mut q = p + 2;
                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                if let Some((letter, end)) = parse_accent_letter(&s, q) {
                    compose_accent(letter, mark, &mut out);
                    p = end;
                    continue;
                }
            }
            out.push('\\');
            p += 1;
        }
        s = out;
    }

    // Pass 3: letter accents \u \H \v \r \d \c \k \b
    {
        let mut out = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut p = 0;
        while p < bytes.len() {
            let Some(rel) = memchr::memchr(b'\\', &bytes[p..]) else {
                out.push_str(&s[p..]);
                break;
            };
            let hit = p + rel;
            if hit > p {
                out.push_str(&s[p..hit]);
            }
            p = hit;
            if p + 1 < bytes.len()
                && matches!(bytes[p + 1], b'u' | b'H' | b'v' | b'r' | b'd' | b'c' | b'k' | b'b')
                && let Some(mark) = accent_mark(bytes[p + 1])
            {
                let mut q = p + 2;
                let ws_start = q;
                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                let matched = if q < bytes.len() && bytes[q] == b'{' {
                    parse_accent_letter(&s, q)
                } else if q > ws_start {
                    parse_accent_letter(&s, q)
                } else {
                    None
                };
                if let Some((letter, end)) = matched {
                    compose_accent(letter, mark, &mut out);
                    p = end;
                    continue;
                }
            }
            out.push('\\');
            p += 1;
        }
        s = out;
    }

    // Pass 4: special commands \ss \oe \OE ... + text symbols + macros + spacing
    {
        const SPECIALS: [&str; 21] = [
            "ss", "oe", "OE", "ae", "AE", "aa", "AA", "dh", "DH", "dj", "DJ", "th", "TH", "ng", "NG", "o", "O", "l",
            "L", "i", "j",
        ];
        const TEXT_SYMS: [(&str, &str); 9] = [
            ("textendash", "\u{2013}"),
            ("textemdash", "\u{2014}"),
            ("ldots", "\u{2026}"),
            ("dots", "\u{2026}"),
            ("textquoteright", "\u{2019}"),
            ("textquotesingle", "'"),
            ("textquoteleft", "\u{2018}"),
            ("textquotedblleft", "\u{201c}"),
            ("textquotedblright", "\u{201d}"),
        ];
        const UNWRAP_CMDS: [&str; 17] = [
            "textsuperscript",
            "textsubscript",
            "textnormal",
            "textit",
            "textbf",
            "textsc",
            "texttt",
            "textrm",
            "textsf",
            "mathrm",
            "mathit",
            "emph",
            "mbox",
            "text",
            "path",
            "url",
            "href",
        ];

        let mut out = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut p = 0;
        while p < bytes.len() {
            let Some(rel) = memchr::memchr(b'\\', &bytes[p..]) else {
                out.push_str(&s[p..]);
                break;
            };
            let hit_pos = p + rel;
            if hit_pos > p {
                out.push_str(&s[p..hit_pos]);
            }
            p = hit_pos;
            if p + 1 < bytes.len() {
                let rest = &s[p + 1..];

                // SPECIAL_CMD
                let mut hit = false;
                for &sp in &SPECIALS {
                    if rest.starts_with(sp) {
                        let after = p + 1 + sp.len();
                        if after >= bytes.len() || !bytes[after].is_ascii_alphabetic() {
                            if let Some(rep) = special_cmd(sp) {
                                out.push_str(rep);
                            }
                            if after + 1 < bytes.len() && bytes[after] == b'{' && bytes[after + 1] == b'}' {
                                p = after + 2;
                            } else if after < bytes.len() && bytes[after].is_ascii_whitespace() {
                                p = after + 1;
                            } else {
                                p = after;
                            }
                            hit = true;
                            break;
                        }
                    }
                }
                if hit {
                    continue;
                }

                // text symbols
                for &(sym, rep) in &TEXT_SYMS {
                    if rest.starts_with(sym) {
                        out.push_str(rep);
                        p = skip_empty_braces(&s, p + 1 + sym.len());
                        hit = true;
                        break;
                    }
                }
                if hit {
                    continue;
                }

                // unwrap formatting commands & \href{url}{text}
                for &cmd in &UNWRAP_CMDS {
                    if rest.starts_with(cmd) {
                        let mut q = p + 1 + cmd.len();
                        while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                            q += 1;
                        }
                        if q < bytes.len() && bytes[q] == b'{' {
                            let inner_start = q + 1;
                            if let Some(rel_close) = memchr::memchr2(b'{', b'}', &bytes[inner_start..]) {
                                if bytes[inner_start + rel_close] == b'}' {
                                    let close1 = inner_start + rel_close;
                                    if cmd == "href" {
                                        let mut q2 = close1 + 1;
                                        while q2 < bytes.len() && bytes[q2].is_ascii_whitespace() {
                                            q2 += 1;
                                        }
                                        if q2 < bytes.len() && bytes[q2] == b'{' {
                                            let inner2 = q2 + 1;
                                            if let Some(rel2) = memchr::memchr2(b'{', b'}', &bytes[inner2..]) {
                                                if bytes[inner2 + rel2] == b'}' {
                                                    out.push_str(&s[inner2..inner2 + rel2]);
                                                    p = inner2 + rel2 + 1;
                                                    hit = true;
                                                    break;
                                                }
                                            }
                                        }
                                    } else {
                                        out.push_str(&s[inner_start..close1]);
                                        p = close1 + 1;
                                        hit = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                if hit {
                    continue;
                }

                // \newline / \par
                for kw in ["newline", "par"] {
                    if rest.starts_with(kw) {
                        let after = p + 1 + kw.len();
                        if after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_') {
                            out.push('\n');
                            let mut q = after;
                            while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                                q += 1;
                            }
                            p = q;
                            hit = true;
                            break;
                        }
                    }
                }
                if hit {
                    continue;
                }

                // \[ ,;:!] -> " " and \\ -> "\n"
                if matches!(bytes[p + 1], b' ' | b',' | b';' | b':' | b'!') {
                    out.push(' ');
                    p += 2;
                    continue;
                }
                if bytes[p + 1] == b'\\' {
                    out.push('\n');
                    p += 2;
                    continue;
                }
            }

            out.push('\\');
            p += 1;
        }
        s = out;
    }

    // Pass 5: --- / -- / `` / '' / remove {} / ~ -> space / restore placeholders
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut p = 0;
    while p < bytes.len() {
        if bytes[p] == b'-' {
            if p + 2 < bytes.len() && bytes[p + 1] == b'-' && bytes[p + 2] == b'-' {
                out.push('\u{2014}');
                p += 3;
                continue;
            }
            if p + 1 < bytes.len() && bytes[p + 1] == b'-' {
                out.push('\u{2013}');
                p += 2;
                continue;
            }
        } else if bytes[p] == b'`' && p + 1 < bytes.len() && bytes[p + 1] == b'`' {
            out.push('\u{201c}');
            p += 2;
            continue;
        } else if bytes[p] == b'\'' && p + 1 < bytes.len() && bytes[p + 1] == b'\'' {
            out.push('\u{201d}');
            p += 2;
            continue;
        } else if bytes[p] == b'{' || bytes[p] == b'}' {
            p += 1;
            continue;
        } else if bytes[p] == b'~' {
            out.push(' ');
            p += 1;
            continue;
        }

        let Some(ch) = s[p..].chars().next() else {
            break;
        };
        match ch {
            LB => out.push('{'),
            RB => out.push('}'),
            BS => out.push('\\'),
            TILDE => out.push('~'),
            _ => out.push(ch),
        }
        p += ch.len_utf8();
    }

    finish_ws(&out)
}

fn finish_ws(s: &str) -> String {
    // .replace(/[ \t]+/g, " ").replace(/\s*\n\s*/g, "\n").trim()
    let mut step1 = String::with_capacity(s.len());
    let mut in_sp = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            in_sp = true;
        } else {
            if in_sp {
                step1.push(' ');
                in_sp = false;
            }
            step1.push(ch);
        }
    }
    if in_sp {
        step1.push(' ');
    }

    let mut step2 = String::with_capacity(step1.len());
    let chars: Vec<char> = step1.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() || chars[i] == '\u{FEFF}' {
            let start = i;
            let mut has_nl = false;
            while i < chars.len() && (chars[i].is_whitespace() || chars[i] == '\u{FEFF}') {
                if chars[i] == '\n' {
                    has_nl = true;
                }
                i += 1;
            }
            if has_nl {
                step2.push('\n');
            } else {
                for &c in &chars[start..i] {
                    step2.push(c);
                }
            }
        } else {
            step2.push(chars[i]);
            i += 1;
        }
    }
    step2.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_latex_scalar_ref(input: &str) -> String {
        if !input
            .as_bytes()
            .iter()
            .any(|&b| matches!(b, b'\\' | b'{' | b'}' | b'~' | b'-' | b'`' | b'\''))
        {
            return finish_ws(input);
        }

        // Pass 1 (scalar reference)
        let mut s = String::with_capacity(input.len());
        let mut i = 0;
        let b = input.as_bytes();
        while i < b.len() {
            if b[i] == b'\\' && i + 1 < b.len() {
                let rest = &input[i + 1..];
                if rest.starts_with("textbackslash") {
                    s.push(BS);
                    i = skip_empty_braces(input, i + 1 + 13);
                    continue;
                }
                if rest.starts_with("backslash") {
                    s.push(BS);
                    i = skip_empty_braces(input, i + 1 + 9);
                    continue;
                }
                if rest.starts_with("textasciitilde") {
                    s.push(TILDE);
                    i = skip_empty_braces(input, i + 1 + 14);
                    continue;
                }
                if rest.starts_with("textasciicircum") {
                    s.push('^');
                    i = skip_empty_braces(input, i + 1 + 15);
                    continue;
                }
                if rest.starts_with("^{}") {
                    s.push('^');
                    i += 4;
                    continue;
                }
                let next = b[i + 1];
                if matches!(next, b'&' | b'%' | b'$' | b'#' | b'_') {
                    s.push(next as char);
                    i += 2;
                    continue;
                }
                if next == b'{' {
                    s.push(LB);
                    i += 2;
                    continue;
                }
                if next == b'}' {
                    s.push(RB);
                    i += 2;
                    continue;
                }
            }
            let ch = input[i..].chars().next().unwrap();
            s.push(ch);
            i += ch.len_utf8();
        }

        // Pass 2 (scalar reference)
        {
            let mut out = String::with_capacity(s.len());
            let bytes = s.as_bytes();
            let mut p = 0;
            while p < bytes.len() {
                if bytes[p] == b'\\'
                    && p + 1 < bytes.len()
                    && matches!(bytes[p + 1], b'`' | b'\'' | b'^' | b'~' | b'=' | b'"' | b'.')
                {
                    let cmd = bytes[p + 1];
                    let mut q = p + 2;
                    while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                        q += 1;
                    }
                    if let Some((letter, end)) = parse_accent_letter(&s, q) {
                        compose_accent(letter, accent_mark(cmd).unwrap(), &mut out);
                        p = end;
                        continue;
                    }
                }
                let ch = s[p..].chars().next().unwrap();
                out.push(ch);
                p += ch.len_utf8();
            }
            s = out;
        }

        // Pass 3 (scalar reference)
        {
            let mut out = String::with_capacity(s.len());
            let bytes = s.as_bytes();
            let mut p = 0;
            while p < bytes.len() {
                if bytes[p] == b'\\'
                    && p + 1 < bytes.len()
                    && matches!(bytes[p + 1], b'u' | b'H' | b'v' | b'r' | b'd' | b'c' | b'k' | b'b')
                {
                    let cmd = bytes[p + 1];
                    let mut q = p + 2;
                    let ws_start = q;
                    while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                        q += 1;
                    }
                    let matched = if q < bytes.len() && bytes[q] == b'{' {
                        parse_accent_letter(&s, q)
                    } else if q > ws_start {
                        parse_accent_letter(&s, q)
                    } else {
                        None
                    };
                    if let Some((letter, end)) = matched {
                        compose_accent(letter, accent_mark(cmd).unwrap(), &mut out);
                        p = end;
                        continue;
                    }
                }
                let ch = s[p..].chars().next().unwrap();
                out.push(ch);
                p += ch.len_utf8();
            }
            s = out;
        }

        // Pass 4 (scalar reference)
        {
            const SPECIALS: [&str; 21] = [
                "ss", "oe", "OE", "ae", "AE", "aa", "AA", "dh", "DH", "dj", "DJ", "th", "TH", "ng", "NG", "o", "O", "l",
                "L", "i", "j",
            ];
            const TEXT_SYMS: [(&str, &str); 9] = [
                ("textendash", "\u{2013}"),
                ("textemdash", "\u{2014}"),
                ("ldots", "\u{2026}"),
                ("dots", "\u{2026}"),
                ("textquoteright", "\u{2019}"),
                ("textquotesingle", "'"),
                ("textquoteleft", "\u{2018}"),
                ("textquotedblleft", "\u{201c}"),
                ("textquotedblright", "\u{201d}"),
            ];
            const UNWRAP_CMDS: [&str; 17] = [
                "textsuperscript",
                "textsubscript",
                "textnormal",
                "textit",
                "textbf",
                "textsc",
                "texttt",
                "textrm",
                "textsf",
                "mathrm",
                "mathit",
                "emph",
                "mbox",
                "text",
                "path",
                "url",
                "href",
            ];

            let mut out = String::with_capacity(s.len());
            let bytes = s.as_bytes();
            let mut p = 0;
            while p < bytes.len() {
                if bytes[p] == b'\\' && p + 1 < bytes.len() {
                    let rest = &s[p + 1..];
                    let mut hit = false;
                    for &sp in &SPECIALS {
                        if rest.starts_with(sp) {
                            let after = p + 1 + sp.len();
                            if after >= bytes.len() || !bytes[after].is_ascii_alphabetic() {
                                out.push_str(special_cmd(sp).unwrap());
                                if after + 1 < bytes.len() && bytes[after] == b'{' && bytes[after + 1] == b'}' {
                                    p = after + 2;
                                } else if after < bytes.len() && bytes[after].is_ascii_whitespace() {
                                    p = after + 1;
                                } else {
                                    p = after;
                                }
                                hit = true;
                                break;
                            }
                        }
                    }
                    if hit {
                        continue;
                    }
                    for &(sym, rep) in &TEXT_SYMS {
                        if rest.starts_with(sym) {
                            out.push_str(rep);
                            p = skip_empty_braces(&s, p + 1 + sym.len());
                            hit = true;
                            break;
                        }
                    }
                    if hit {
                        continue;
                    }
                    for &cmd in &UNWRAP_CMDS {
                        if rest.starts_with(cmd) {
                            let mut q = p + 1 + cmd.len();
                            while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                                q += 1;
                            }
                            if q < bytes.len() && bytes[q] == b'{' {
                                let inner_start = q + 1;
                                if let Some(rel_close) = bytes[inner_start..].iter().position(|&c| c == b'{' || c == b'}') {
                                    if bytes[inner_start + rel_close] == b'}' {
                                        let close1 = inner_start + rel_close;
                                        if cmd == "href" {
                                            let mut q2 = close1 + 1;
                                            while q2 < bytes.len() && bytes[q2].is_ascii_whitespace() {
                                                q2 += 1;
                                            }
                                            if q2 < bytes.len() && bytes[q2] == b'{' {
                                                let inner2 = q2 + 1;
                                                if let Some(rel2) = bytes[inner2..].iter().position(|&c| c == b'{' || c == b'}') {
                                                    if bytes[inner2 + rel2] == b'}' {
                                                        out.push_str(&s[inner2..inner2 + rel2]);
                                                        p = inner2 + rel2 + 1;
                                                        hit = true;
                                                        break;
                                                    }
                                                }
                                            }
                                        } else {
                                            out.push_str(&s[inner_start..close1]);
                                            p = close1 + 1;
                                            hit = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if hit {
                        continue;
                    }
                    for kw in ["newline", "par"] {
                        if rest.starts_with(kw) {
                            let after = p + 1 + kw.len();
                            if after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_') {
                                out.push('\n');
                                let mut q = after;
                                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                                    q += 1;
                                }
                                p = q;
                                hit = true;
                                break;
                            }
                        }
                    }
                    if hit {
                        continue;
                    }
                    if matches!(bytes[p + 1], b' ' | b',' | b';' | b':' | b'!') {
                        out.push(' ');
                        p += 2;
                        continue;
                    }
                    if bytes[p + 1] == b'\\' {
                        out.push('\n');
                        p += 2;
                        continue;
                    }
                }
                let ch = s[p..].chars().next().unwrap();
                out.push(ch);
                p += ch.len_utf8();
            }
            s = out;
        }

        // Pass 5 (scalar reference)
        let mut out = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut p = 0;
        while p < bytes.len() {
            if bytes[p] == b'-' {
                if p + 2 < bytes.len() && bytes[p + 1] == b'-' && bytes[p + 2] == b'-' {
                    out.push('\u{2014}');
                    p += 3;
                    continue;
                }
                if p + 1 < bytes.len() && bytes[p + 1] == b'-' {
                    out.push('\u{2013}');
                    p += 2;
                    continue;
                }
            } else if bytes[p] == b'`' && p + 1 < bytes.len() && bytes[p + 1] == b'`' {
                out.push('\u{201c}');
                p += 2;
                continue;
            } else if bytes[p] == b'\'' && p + 1 < bytes.len() && bytes[p + 1] == b'\'' {
                out.push('\u{201d}');
                p += 2;
                continue;
            } else if bytes[p] == b'{' || bytes[p] == b'}' {
                p += 1;
                continue;
            } else if bytes[p] == b'~' {
                out.push(' ');
                p += 1;
                continue;
            }
            let ch = s[p..].chars().next().unwrap();
            match ch {
                LB => out.push('{'),
                RB => out.push('}'),
                BS => out.push('\\'),
                TILDE => out.push('~'),
                _ => out.push(ch),
            }
            p += ch.len_utf8();
        }
        finish_ws(&out)
    }

    #[test]
    fn proof_from_latex_simd_span_copy_equivalence() {
        let clean_run_80 = "A".repeat(80);
        let clean_utf8_run = "日本語テスト・Ελληνικά・🧪".repeat(8);
        let long_mixed = format!(
            "{run1} caf\\'e {run2} \\\"u {run1} \\c{{c}} \\v{{s}} {{\\ss}} \\textbackslash{{}} \\{{braced\\}} {run2} \\textit{{emphasis}} \\href{{https://example.org}}{{link}} --- 1--2",
            run1 = clean_run_80,
            run2 = clean_utf8_run,
        );

        let cases: Vec<&str> = vec![
            "",
            "Plain ASCII abstract with multiple words and   extra   spaces.",
            "Plain ASCII abstract with dashes -- and --- but zero backslashes.",
            r#"caf\'e \"u \c{c} \v{s} {\ss} \textbackslash{} \{braced\}"#,
            r#"Fran\c{c}ais, M\"uller, Dvo\v{r}\'ak, Gro{\ss}e Stra{\ss}e"#,
            r"Escapes: \& \% \$ \# \_ \textasciitilde{} \textasciicircum{} \^{} \\{x\\}",
            r#"UTF-8 around commands: 中文 \'e Ελληνικά \"u 🧪 \c{c} trailing \"#,
            r"Unmatched backslashes: \foo \bar \é \中 \🧪 \",
            &long_mixed,
        ];

        for case in cases {
            let simd = from_latex(case);
            let scalar = from_latex_scalar_ref(case);
            assert_eq!(simd, scalar, "SIMD vs scalar mismatch for {case:?}");
        }

        assert_eq!(
            from_latex(r#"caf\'e \"u \c{c} \v{s} {\ss} \textbackslash{} \{ok\}"#),
            r"café ü ç š ß \ {ok}"
        );
    }
}
