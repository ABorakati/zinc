use serde::{Deserialize, Serialize};

use crate::references::ids::{is_js_whitespace, is_js_word_char, js_trim, normalize_doi};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedEntry {
    pub raw: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
}

#[inline]
fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Iterate lines `(start_byte, end_byte)` splitting on JS line terminators (`\n`, `\r`, `\u2028`, `\u2029`).
fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, c)) = iter.next() {
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            spans.push((start, idx));
            start = idx + c.len_utf8();
        }
    }
    spans.push((start, text.len()));
    spans
}

fn skip_htab_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

fn match_heading_line(line: &str) -> bool {
    let mut s = skip_htab_space(line);

    // Optional `(?:\d{1,2}[.)]?[ \t]+)?`
    let b = s.as_bytes();
    let mut d = 0usize;
    while d < 2 && d < b.len() && b[d].is_ascii_digit() {
        d += 1;
    }
    if d > 0 {
        let mut after_num = d;
        if after_num < b.len() && matches!(b[after_num], b'.' | b')') {
            after_num += 1;
        }
        let rest_after_num = &s[after_num..];
        let trimmed_after_num = skip_htab_space(rest_after_num);
        if trimmed_after_num.len() < rest_after_num.len() {
            s = trimmed_after_num;
        }
    }

    const PHRASES: &[&str] = &[
        "references and notes",
        "references list",
        "reference list",
        "literature cited",
        "works cited",
        "bibliography",
        "references",
        "reference",
    ];
    let lower = s.to_ascii_lowercase();
    let mut matched_len = None;
    for p in PHRASES {
        if lower.starts_with(p) {
            matched_len = Some(p.len());
            break;
        }
    }
    let Some(plen) = matched_len else {
        return false;
    };
    let mut tail = skip_htab_space(&s[plen..]);
    if let Some(after_colon) = tail.strip_prefix(':') {
        tail = skip_htab_space(after_colon);
    }
    tail.is_empty()
}

fn match_end_heading_line(line: &str) -> bool {
    let s = skip_htab_space(line);
    const PREFIXES: &[&str] = &[
        "supplementary information",
        "supplementary material",
        "supplementary data",
        "supporting information",
        "author contributions",
        "author contribution",
        "conflicts of interest",
        "conflict of interest",
        "acknowledgements",
        "acknowledgement",
        "acknowledgments",
        "acknowledgment",
        "figure legends",
        "appendices",
        "appendix",
        "funding",
        "tables",
        "table",
    ];
    let lower = s.to_ascii_lowercase();
    let mut matched_len = None;
    for p in PREFIXES {
        if lower.starts_with(p) {
            matched_len = Some(p.len());
            break;
        }
    }
    let Some(plen) = matched_len else {
        return false;
    };
    let tail = &s[plen..];
    if let Some(next_ch) = tail.chars().next() {
        if is_js_word_char(next_ch) {
            return false;
        }
    }
    utf16_len(tail) <= 40
}

/// The text after the last References/Bibliography heading, or `None` when none is found.
pub fn find_references_section(text: &str) -> Option<String> {
    let mut last_end: Option<usize> = None;
    for (start, end) in line_spans(text) {
        if match_heading_line(&text[start..end]) {
            if utf16_len(&text[end..]) > 60 {
                last_end = Some(end);
            }
        }
    }
    let end_pos = last_end?;
    let mut section = &text[end_pos..];
    for (start, end) in line_spans(section) {
        if match_end_heading_line(&section[start..end]) {
            if utf16_len(&section[..start]) > 800 {
                section = &section[..start];
            }
            break;
        }
    }
    let trimmed = js_trim(section);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn collapse_ws_trim(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = true;
    for c in s.chars() {
        if is_js_whitespace(c) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn join_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    for raw in lines {
        let line = js_trim(raw);
        if line.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(line);
        } else {
            let b = out.as_bytes();
            let hyphen_join = b.len() >= 2
                && b[b.len() - 1] == b'-'
                && b[b.len() - 2].is_ascii_lowercase()
                && line.as_bytes().first().is_some_and(u8::is_ascii_lowercase);
            if hyphen_join {
                out.pop();
                out.push_str(line);
            } else {
                out.push(' ');
                out.push_str(line);
            }
        }
    }
    collapse_ws_trim(&out)
}

/// Match `/^[ \t]*(?:\[(\d{1,3})\]|\((\d{1,3})\)|(\d{1,3})[.)])[ \t]*(?=\S)/`.
fn strip_num_start(line: &str) -> Option<(u32, &str)> {
    let s = skip_htab_space(line);
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }

    let (num_str, after_delim) = if b[0] == b'[' {
        let mut d = 1usize;
        while d < b.len() && d <= 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d == 1 || d >= b.len() || b[d] != b']' {
            return None;
        }
        (&s[1..d], &s[d + 1..])
    } else if b[0] == b'(' {
        let mut d = 1usize;
        while d < b.len() && d <= 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d == 1 || d >= b.len() || b[d] != b')' {
            return None;
        }
        (&s[1..d], &s[d + 1..])
    } else if b[0].is_ascii_digit() {
        let mut d = 0usize;
        while d < b.len() && d < 3 && b[d].is_ascii_digit() {
            d += 1;
        }
        if d >= b.len() || !matches!(b[d], b'.' | b')') {
            return None;
        }
        (&s[..d], &s[d + 1..])
    } else {
        return None;
    };

    let rest = skip_htab_space(after_delim);
    let first = rest.chars().next()?;
    if is_js_whitespace(first) {
        return None;
    }
    let n: u32 = num_str.parse().ok()?;
    Some((n, rest))
}

fn split_numbered(lines: &[&str]) -> Option<Vec<String>> {
    let mut starts: Vec<(usize, u32)> = Vec::new();
    let mut expect = 1u32;
    for (i, line) in lines.iter().enumerate() {
        let Some((n, _)) = strip_num_start(line) else {
            continue;
        };
        if n == expect || (n > expect && n <= expect + 2 && !starts.is_empty()) {
            starts.push((i, n));
            expect = n + 1;
        }
    }
    if starts.len() < 3 {
        return None;
    }
    let mut out = Vec::new();
    for s in 0..starts.len() {
        let from = starts[s].0;
        let to = if s + 1 < starts.len() { starts[s + 1].0 } else { lines.len() };
        let mut chunk: Vec<&str> = lines[from..to].to_vec();
        if let Some((_, stripped)) = strip_num_start(chunk[0]) {
            chunk[0] = stripped;
        }
        let text = join_lines(&chunk);
        if utf16_len(&text) > 15 {
            out.push(text);
        }
    }
    Some(out)
}

/// Match `/\b(?:19|20)\d{2}[a-z]?\b/` and return `(start, end, year)`.
fn find_year_word(s: &str) -> Option<(usize, usize, i64)> {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i + 4 <= b.len() {
        if (b[i] == b'1' && b[i + 1] == b'9' || b[i] == b'2' && b[i + 1] == b'0')
            && b[i + 2].is_ascii_digit()
            && b[i + 3].is_ascii_digit()
        {
            let prev_ok = i == 0
                || s[..i]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_js_word_char(c));
            if prev_ok {
                let mut end = i + 4;
                if end < b.len() && b[end].is_ascii_lowercase() {
                    end += 1;
                }
                let next_ok = end == b.len()
                    || s[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !is_js_word_char(c));
                if next_ok {
                    if let Ok(y) = s[i..i + 4].parse::<i64>() {
                        return Some((i, end, y));
                    }
                }
            }
        }
        let ch_len = s[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    None
}

#[inline]
fn is_surname_char(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '\'' | '’' | '-')
}

/// Match `[\p{Lu}][\p{L}'’\-]+` at the start of `s`, returning end byte index.
fn match_cap_word(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_uppercase() {
        return None;
    }
    let mut end = first.len_utf8();
    let mut count = 0usize;
    for (idx, c) in chars {
        if is_surname_char(c) {
            end = idx + c.len_utf8();
            count += 1;
        } else {
            break;
        }
    }
    if count >= 1 {
        Some(end)
    } else {
        None
    }
}

fn match_ws_plus(s: &str) -> Option<usize> {
    let mut end = 0usize;
    for (idx, c) in s.char_indices() {
        if is_js_whitespace(c) {
            end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    if end > 0 {
        Some(end)
    } else {
        None
    }
}

fn match_ws_star(s: &str) -> usize {
    match_ws_plus(s).unwrap_or(0)
}

/// Match Part 2 of `AUTHOR_START`:
/// `(?:,\s*(?:[\p{Lu}]\.|[\p{Lu}]{1,3}\b|[\p{Lu}][\p{L}]+)|\s+[\p{Lu}]{1,3}(?:[,.]|\s|$))`
fn match_author_part2(s: &str) -> bool {
    if let Some(after_comma) = s.strip_prefix(',') {
        let rest = &after_comma[match_ws_star(after_comma)..];
        let mut chars = rest.chars();
        let Some(c1) = chars.next() else {
            return false;
        };
        if !c1.is_uppercase() {
            return false;
        }
        let after_c1 = &rest[c1.len_utf8()..];
        // [\p{Lu}]\.
        if after_c1.starts_with('.') {
            return true;
        }
        // [\p{Lu}][\p{L}]+
        let alpha_count = after_c1.chars().take_while(|c| c.is_alphabetic()).count();
        if alpha_count >= 1 {
            return true;
        }
        // [\p{Lu}]{1,3}\b (case where 1 upper letter is followed by non-word; 2..3 upper letters were caught by alpha_count?
        // Wait: [\p{Lu}] is also [\p{L}], so if there were 2..3 uppercase letters, alpha_count >= 1 already!)
        // Wait: what if c1 is uppercase and next char is NOT alphabetic? E.g., "Smith, J, 2020": after 'J' is ','.
        // Wait: [\p{Lu}]{1,3}\b checks that char after the 1..3 uppercase letters is not [A-Za-z0-9_]!
        if after_c1.chars().next().is_none_or(|c| !is_js_word_char(c)) {
            return true;
        }
        return false;
    }

    // \s+[\p{Lu}]{1,3}(?:[,.]|\s|$)
    let Some(ws_len) = match_ws_plus(s) else {
        return false;
    };
    let rest = &s[ws_len..];
    let mut upper_end = 0usize;
    let mut upper_count = 0usize;
    for (idx, c) in rest.char_indices() {
        if upper_count < 3 && c.is_uppercase() {
            upper_count += 1;
            upper_end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    if upper_count == 0 {
        return false;
    }
    let after = &rest[upper_end..];
    match after.chars().next() {
        None => true,
        Some(c) => c == ',' || c == '.' || is_js_whitespace(c),
    }
}

/// Match `AUTHOR_START` regex.
fn is_author_start(line: &str) -> bool {
    const PARTICLES: &[&str] = &[
        "van", "von", "de", "der", "den", "di", "da", "del", "la", "le", "bin", "al",
    ];
    let Some(mut pos) = match_cap_word(line) else {
        return false;
    };

    // (?:\s+(?:van|von|de|der|den|di|da|del|la|le|bin|al)\b)*
    loop {
        let rem = &line[pos..];
        let Some(ws_len) = match_ws_plus(rem) else {
            break;
        };
        let after_ws = &rem[ws_len..];
        let mut matched_particle = None;
        for &p in PARTICLES {
            if after_ws.starts_with(p) {
                let after_p = &after_ws[p.len()..];
                if after_p.chars().next().is_none_or(|c| !is_js_word_char(c)) {
                    matched_particle = Some(p.len());
                    break;
                }
            }
        }
        if let Some(plen) = matched_particle {
            pos += ws_len + plen;
        } else {
            break;
        }
    }

    // Optional `(?:\s+[\p{Lu}][\p{L}'’\-]+)?` — try greedy first, then backtrack to without it.
    if let Some(ws_len) = match_ws_plus(&line[pos..]) {
        if let Some(w_len) = match_cap_word(&line[pos + ws_len..]) {
            if match_author_part2(&line[pos + ws_len + w_len..]) {
                return true;
            }
        }
    }
    match_author_part2(&line[pos..])
}

/// `/[.)\d\]]$|doi\.org\S*$/i`
fn ends_like_complete_ref(prev: &str) -> bool {
    if let Some(last) = prev.chars().next_back() {
        if matches!(last, '.' | ')' | ']') || last.is_ascii_digit() {
            return true;
        }
    }
    let last_tok_start = prev
        .char_indices()
        .rev()
        .find(|&(_, c)| is_js_whitespace(c))
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    prev[last_tok_start..].to_ascii_lowercase().contains("doi.org")
}

fn split_author_year(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    let flush = |cur: &mut Vec<&str>, out: &mut Vec<String>| {
        let t = join_lines(cur);
        if utf16_len(&t) > 15 {
            out.push(t);
        }
        cur.clear();
    };
    for raw in lines {
        let line = js_trim(raw);
        if line.is_empty() {
            continue;
        }
        let prev = join_lines(&cur);
        let prev_done = utf16_len(&prev) > 25 && find_year_word(&prev).is_some() && ends_like_complete_ref(&prev);
        if !cur.is_empty() && prev_done && is_author_start(line) {
            flush(&mut cur, &mut out);
        }
        cur.push(line);
    }
    flush(&mut cur, &mut out);
    out
}

/// Find `(?:^|\s)(?:\[{n}\]|{n}[.)])\s*(?=[\p{Lu}\[("“]|\p{N})` starting at `pos` in `text`.
/// Returns `(mark_byte_idx, body_start_byte_idx)`.
fn find_inline_marker(text: &str, mut pos: usize, n_str: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    while pos < b.len() {
        let ch = text[pos..].chars().next()?;
        let ch_len = ch.len_utf8();
        let (ws_ok, after_ws) = if pos == 0 {
            (true, 0usize)
        } else if is_js_whitespace(ch) {
            (true, pos + ch_len)
        } else {
            (false, 0)
        };
        if ws_ok && after_ws < b.len() {
            let after_num = if b[after_ws] == b'[' {
                let rem = &text[after_ws + 1..];
                if rem.starts_with(n_str) && rem[n_str.len()..].starts_with(']') {
                    Some(after_ws + 1 + n_str.len() + 1)
                } else {
                    None
                }
            } else if text[after_ws..].starts_with(n_str) {
                let end_n = after_ws + n_str.len();
                if end_n < b.len() && matches!(b[end_n], b'.' | b')') {
                    Some(end_n + 1)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(after_n) = after_num {
                let ws2 = match_ws_star(&text[after_n..]);
                let body_start = after_n + ws2;
                if let Some(next_ch) = text[body_start..].chars().next() {
                    if next_ch.is_uppercase()
                        || matches!(next_ch, '[' | '(' | '"' | '“')
                        || next_ch.is_numeric()
                    {
                        return Some((pos, body_start));
                    }
                }
            }
        }
        pos += ch_len;
    }
    None
}

fn split_numbered_inline(section: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = section.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let text = join_lines(&lines);
    let mut starts: Vec<usize> = Vec::new();
    let mut marks: Vec<usize> = Vec::new();
    let mut from = 0usize;
    for n in 1..1000u32 {
        let n_str = n.to_string();
        let mut scan = from;
        let mut found = None;
        while let Some((mark, body_start)) = find_inline_marker(&text, scan, &n_str) {
            if n == 1 || utf16_len(&text[from..mark]) >= 20 {
                found = Some((mark, body_start));
                break;
            }
            scan = body_start;
        }
        let Some((mark, body_start)) = found else {
            break;
        };
        marks.push(mark);
        starts.push(body_start);
        from = body_start;
    }
    if starts.len() < 3 {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..starts.len() {
        let end = if i + 1 < marks.len() { marks[i + 1] } else { text.len() };
        let body = js_trim(&text[starts[i]..end]);
        if utf16_len(body) > 15 {
            out.push(body.to_owned());
        }
    }
    Some(out)
}

/// Match `/^\s*(?:page\s+)?\d{1,4}\s*$/i`.
fn is_noise_page_line(line: &str) -> bool {
    let mut s = js_trim(line);
    if s.len() >= 4 && s.as_bytes()[..4].eq_ignore_ascii_case(b"page") {
        let after = &s[4..];
        let ws = match_ws_plus(after).unwrap_or(0);
        if ws > 0 {
            s = &after[ws..];
        }
    }
    !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn split_entries(section: &str) -> Vec<String> {
    let lines: Vec<&str> = section
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !is_noise_page_line(l))
        .collect();
    let numbered = split_numbered(&lines);
    let inline = match &numbered {
        None => split_numbered_inline(section),
        Some(n) if n.len() * 4 < lines.len() => split_numbered_inline(section),
        _ => None,
    };
    if let Some(inl) = inline {
        let numbered_len = numbered.as_ref().map_or(0, Vec::len);
        if inl.len() > numbered_len {
            return inl;
        }
    }
    if let Some(n) = numbered {
        return n;
    }
    split_author_year(&lines)
}

/// Replace the first `\bet al\.?` (case-insensitive) with `""`.
fn strip_first_et_al(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("et al") {
        let idx = search_from + rel;
        let prev_ok = idx == 0
            || s[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !is_js_word_char(c));
        let after = idx + 5;
        let next_ok = after == s.len()
            || s[after..]
                .chars()
                .next()
                .is_none_or(|c| !is_js_word_char(c));
        if prev_ok && next_ok {
            let end = if s[after..].starts_with('.') { after + 1 } else { after };
            let mut out = String::with_capacity(s.len());
            out.push_str(&s[..idx]);
            out.push_str(&s[end..]);
            return out;
        }
        search_from = idx + 1;
    }
    s.to_owned()
}

/// Replace `/,?\s*(?:&|\band\b)\s*/g` with `", "`.
fn normalize_author_conjunctions(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let mut cur = i;
        if s.as_bytes()[cur] == b',' {
            cur += 1;
        }
        cur += match_ws_star(&s[cur..]);
        let rem = &s[cur..];
        let matched_conj = if rem.starts_with('&') {
            Some(1)
        } else if rem.starts_with("and") {
            let prev_ok = cur == 0
                || s[..cur]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_js_word_char(c));
            let next_ok = rem[3..]
                .chars()
                .next()
                .is_none_or(|c| !is_js_word_char(c));
            if prev_ok && next_ok {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(clen) = matched_conj {
            let after_conj = cur + clen;
            let ws2 = match_ws_star(&s[after_conj..]);
            out.push_str(", ");
            i = after_conj + ws2;
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Check `/[\p{Lu}]\.,/u` or `/,\s*[\p{Lu}]\.\s*(?:[\p{Lu}]\.)?\s*(?:,|$)/u`.
fn is_comma_initials_style(cleaned: &str) -> bool {
    let mut prev: Option<char> = None;
    let mut chars = cleaned.char_indices().peekable();
    while let Some((idx, c)) = chars.next() {
        if c == '.' && prev.is_some_and(char::is_uppercase) {
            if cleaned[idx + 1..].starts_with(',') {
                return true;
            }
        }
        if c == ',' {
            let rest = &cleaned[idx + 1..];
            let rest = &rest[match_ws_star(rest)..];
            if let Some(c1) = rest.chars().next() {
                if c1.is_uppercase() {
                    let after_c1 = &rest[c1.len_utf8()..];
                    if let Some(after_dot) = after_c1.strip_prefix('.') {
                        let mut r = &after_dot[match_ws_star(after_dot)..];
                        if let Some(c2) = r.chars().next() {
                            if c2.is_uppercase() && r[c2.len_utf8()..].starts_with('.') {
                                let after_dot2 = &r[c2.len_utf8() + 1..];
                                r = &after_dot2[match_ws_star(after_dot2)..];
                            }
                        }
                        if r.is_empty() || r.starts_with(',') {
                            return true;
                        }
                    }
                }
            }
        }
        prev = Some(c);
    }
    false
}

/// Split by `/(?<=\.)\s*,\s*(?=[\p{Lu}])/u`.
fn split_after_dot_comma_upper(cleaned: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < cleaned.len() {
        if cleaned.as_bytes()[i] == b'.' {
            let ws1 = match_ws_star(&cleaned[i + 1..]);
            let comma_pos = i + 1 + ws1;
            if comma_pos < cleaned.len() && cleaned.as_bytes()[comma_pos] == b',' {
                let ws2 = match_ws_star(&cleaned[comma_pos + 1..]);
                let next_pos = comma_pos + 1 + ws2;
                if cleaned[next_pos..].chars().next().is_some_and(char::is_uppercase) {
                    parts.push(&cleaned[start..i + 1]);
                    start = next_pos;
                    i = next_pos;
                    continue;
                }
            }
        }
        let ch_len = cleaned[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    parts.push(&cleaned[start..]);
    parts
}

/// Check `/^[\p{Lu}][\p{L}'’\- ]+\s[\p{Lu}]{1,3}$/u`.
fn is_vancouver_author(t: &str) -> bool {
    let mut chars = t.char_indices();
    let Some((_, first)) = chars.next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    // Find the last whitespace separator before 1..=3 trailing uppercase letters.
    let char_list: Vec<(usize, char)> = t.char_indices().collect();
    if char_list.len() < 4 {
        return false;
    }
    let mut upper_tail = 0usize;
    for &(_, c) in char_list.iter().rev() {
        if upper_tail < 3 && c.is_uppercase() {
            upper_tail += 1;
        } else {
            break;
        }
    }
    // Try tail sizes 1..=upper_tail (greedy prefix means smallest tail that leaves a valid ws).
    for tail_len in 1..=upper_tail {
        let ws_idx = char_list.len() - tail_len - 1;
        if ws_idx >= 2 && is_js_whitespace(char_list[ws_idx].1) {
            let prefix_ok = char_list[1..ws_idx]
                .iter()
                .all(|&(_, c)| c.is_alphabetic() || matches!(c, '\'' | '’' | '-' | ' '));
            if prefix_ok {
                return true;
            }
        }
    }
    false
}

fn author_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let no_et_al = strip_first_et_al(s);
    let cleaned = normalize_author_conjunctions(&no_et_al);

    if is_comma_initials_style(&cleaned) {
        for p in split_after_dot_comma_upper(&cleaned) {
            let pt = js_trim(p);
            if let Some(comma) = pt.find(',') {
                let surname = js_trim(&pt[..comma]);
                let after = &pt[comma + 1..];
                let rest = &after[match_ws_star(after)..];
                if !rest.is_empty() && !rest.chars().any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')) {
                    let initials: String = rest.chars().filter(|c| c.is_uppercase()).collect();
                    out.push(format!("{surname} {initials}"));
                }
            }
        }
    }

    if out.is_empty() {
        for p in cleaned.split(',') {
            let t = js_trim(p);
            let t = t.strip_suffix('.').unwrap_or(t);
            if is_vancouver_author(t) {
                out.push(t.to_owned());
            }
        }
    }

    out.truncate(6);
    out
}

/// Find first `/10\.\d{4,9}\/[^\s"<>]+/` in `raw`.
fn find_raw_doi_slice(raw: &str) -> Option<&str> {
    let b = raw.as_bytes();
    let mut i = 0usize;
    while i + 8 <= b.len() {
        if b[i] == b'1' && b[i + 1] == b'0' && b[i + 2] == b'.' {
            let mut j = i + 3;
            let mut digits = 0usize;
            while j < b.len() && digits < 9 && b[j].is_ascii_digit() {
                digits += 1;
                j += 1;
            }
            if digits >= 4 && j < b.len() && b[j] == b'/' {
                let body_start = j + 1;
                let tail = &raw[body_start..];
                let body_len = tail
                    .char_indices()
                    .find(|&(_, c)| is_js_whitespace(c) || matches!(c, '"' | '<' | '>'))
                    .map(|(idx, _)| idx)
                    .unwrap_or(tail.len());
                if body_len > 0 {
                    return Some(&raw[i..body_start + body_len]);
                }
            }
        }
        let ch_len = raw[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    None
}

/// Remove `/(?:https?:\/\/(?:dx\.)?doi\.org\/|doi:\s*)?10\.\d{4,9}\/\S+/gi` and `/https?:\/\/\S+/g`.
fn strip_dois_and_urls(raw: &str) -> String {
    // Pass 1: strip DOI expressions
    let mut pass1 = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let rest = &raw[i..];
        let lower_rest = rest.to_ascii_lowercase();
        let mut prefix_len = 0usize;
        if lower_rest.starts_with("https://") {
            let after_s = &lower_rest[8..];
            if after_s.starts_with("dx.doi.org/") {
                prefix_len = 8 + 11;
            } else if after_s.starts_with("doi.org/") {
                prefix_len = 8 + 8;
            }
        } else if lower_rest.starts_with("http://") {
            let after_s = &lower_rest[7..];
            if after_s.starts_with("dx.doi.org/") {
                prefix_len = 7 + 11;
            } else if after_s.starts_with("doi.org/") {
                prefix_len = 7 + 8;
            }
        } else if lower_rest.starts_with("doi:") {
            prefix_len = 4 + match_ws_star(&rest[4..]);
        }

        let candidate_start = i + prefix_len;
        let cand = rest[prefix_len..].as_bytes();
        let mut matched_end = None;
        if cand.len() >= 8 && cand[0] == b'1' && cand[1] == b'0' && cand[2] == b'.' {
            let mut j = 3usize;
            let mut digits = 0usize;
            while j < cand.len() && digits < 9 && cand[j].is_ascii_digit() {
                digits += 1;
                j += 1;
            }
            if digits >= 4 && j < cand.len() && cand[j] == b'/' {
                let tail = &raw[candidate_start + j + 1..];
                let non_ws_len = tail
                    .char_indices()
                    .find(|&(_, c)| is_js_whitespace(c))
                    .map(|(idx, _)| idx)
                    .unwrap_or(tail.len());
                if non_ws_len > 0 {
                    matched_end = Some(candidate_start + j + 1 + non_ws_len);
                }
            }
        }

        if let Some(end) = matched_end {
            pass1.push(' ');
            i = end;
        } else {
            let ch = rest.chars().next().unwrap();
            pass1.push(ch);
            i += ch.len_utf8();
        }
    }

    // Pass 2: strip `https?://\S+` (case-sensitive)
    let mut pass2 = String::with_capacity(pass1.len());
    let mut j = 0usize;
    while j < pass1.len() {
        let rest = &pass1[j..];
        let scheme_len = if rest.starts_with("https://") {
            Some(8)
        } else if rest.starts_with("http://") {
            Some(7)
        } else {
            None
        };
        if let Some(slen) = scheme_len {
            let tail = &rest[slen..];
            let non_ws_len = tail
                .char_indices()
                .find(|&(_, c)| is_js_whitespace(c))
                .map(|(idx, _)| idx)
                .unwrap_or(tail.len());
            if non_ws_len > 0 {
                pass2.push(' ');
                j += slen + non_ws_len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        pass2.push(ch);
        j += ch.len_utf8();
    }

    collapse_ws_trim(&pass2)
}

/// Match `/\(((?:19|20)\d{2})[a-z]?\)\.?/`.
fn find_paren_year(text: &str) -> Option<(usize, usize, i64)> {
    let b = text.as_bytes();
    let mut i = 0usize;
    while i + 6 <= b.len() {
        if b[i] == b'('
            && ((b[i + 1] == b'1' && b[i + 2] == b'9') || (b[i + 1] == b'2' && b[i + 2] == b'0'))
            && b[i + 3].is_ascii_digit()
            && b[i + 4].is_ascii_digit()
        {
            let mut close = i + 5;
            if close < b.len() && b[close].is_ascii_lowercase() {
                close += 1;
            }
            if close < b.len() && b[close] == b')' {
                let mut end = close + 1;
                if end < b.len() && b[end] == b'.' {
                    end += 1;
                }
                if let Ok(y) = text[i + 1..i + 5].parse::<i64>() {
                    return Some((i, end, y));
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    None
}

/// Match `/[.;,]\s*((?:19|20)\d{2})[a-z]?\s*[;:,.)]/`.
fn find_punct_year(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if matches!(b[i], b'.' | b';' | b',') {
            let ws1 = match_ws_star(&text[i + 1..]);
            let ystart = i + 1 + ws1;
            let yb = &b[ystart..];
            if yb.len() >= 5
                && ((yb[0] == b'1' && yb[1] == b'9') || (yb[0] == b'2' && yb[1] == b'0'))
                && yb[2].is_ascii_digit()
                && yb[3].is_ascii_digit()
            {
                let mut pos = ystart + 4;
                if pos < b.len() && b[pos].is_ascii_lowercase() {
                    pos += 1;
                }
                pos += match_ws_star(&text[pos..]);
                if pos < b.len() && matches!(b[pos], b';' | b':' | b',' | b'.' | b')') {
                    if let Ok(y) = text[ystart..ystart + 4].parse::<i64>() {
                        return Some(y);
                    }
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    None
}

fn first_sentence(s: &str) -> String {
    // Match `/^(.+?[a-z0-9)?'’"”])\.(?:\s|$)/u`
    let mut chars = s.char_indices().peekable();
    let Some((_, _first)) = chars.next() else {
        return String::new();
    };
    let mut prev_ok = false;
    while let Some((idx, c)) = chars.next() {
        if c == '.' && prev_ok {
            let after = &s[idx + 1..];
            if after.chars().next().is_none_or(is_js_whitespace) {
                return js_trim(&s[..idx]).to_owned();
            }
        }
        prev_ok = matches!(c, 'a'..='z' | '0'..='9' | ')' | '?' | '\'' | '’' | '"' | '”');
    }
    js_trim(s).to_owned()
}

/// Split on `/\.\s+(?=[\p{Lu}\d])/u`.
fn split_sentences_upper_digit(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'.' {
            if let Some(ws) = match_ws_plus(&text[i + 1..]) {
                let next_pos = i + 1 + ws;
                if let Some(nc) = text[next_pos..].chars().next() {
                    if nc.is_uppercase() || nc.is_ascii_digit() {
                        out.push(&text[start..i]);
                        start = next_pos;
                        i = next_pos;
                        continue;
                    }
                }
            }
        }
        let ch_len = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }
    out.push(&text[start..]);
    out
}

fn has_word_1_to_3_upper(s: &str) -> bool {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].1.is_uppercase() {
            let prev_ok = i == 0 || !is_js_word_char(chars[i - 1].1);
            if prev_ok {
                let mut len = 1usize;
                while i + len < chars.len() && len <= 3 && chars[i + len].1.is_uppercase() {
                    len += 1;
                }
                if len <= 3 {
                    let next_ok = i + len == chars.len() || !is_js_word_char(chars[i + len].1);
                    if next_ok {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn has_word_et_al(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("et al") {
        let idx = from + rel;
        let prev_ok = idx == 0
            || s[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !is_js_word_char(c));
        let next_ok = idx + 5 == s.len()
            || s[idx + 5..]
                .chars()
                .next()
                .is_none_or(|c| !is_js_word_char(c));
        if prev_ok && next_ok {
            return true;
        }
        from = idx + 1;
    }
    false
}

fn looks_like_authors(s: &str) -> bool {
    s.contains(',') || has_word_1_to_3_upper(s) || has_word_et_al(s)
}

/// Pull DOI / year / title / authors out of one printed reference using layout heuristics.
pub fn parse_entry(raw: &str) -> ParsedEntry {
    let mut entry = ParsedEntry {
        raw: raw.to_owned(),
        doi: None,
        year: None,
        title: None,
        authors: None,
    };

    if let Some(doi) = find_raw_doi_slice(raw).and_then(normalize_doi) {
        entry.doi = Some(doi);
    }

    let text = strip_dois_and_urls(raw);
    let mut title: Option<String>;
    let mut author_part = "";

    if let Some((p_start, p_end, year)) = find_paren_year(&text) {
        entry.year = Some(year);
        author_part = js_trim(&text[..p_start]);
        let rest = js_trim(&text[p_end..]);
        title = Some(first_sentence(rest));
    } else {
        let segs = split_sentences_upper_digit(&text);
        if segs.len() > 1 && looks_like_authors(segs[0]) {
            author_part = segs[0];
            title = Some(segs[1].to_owned());
        } else {
            title = Some(segs[0].to_owned());
        }
        entry.year = find_punct_year(&text).or_else(|| find_year_word(&text).map(|(_, _, y)| y));
    }

    if let Some(t) = title.take() {
        let cleaned = js_trim(t.trim_matches(|c| matches!(c, '"' | '“' | '”' | '\'')));
        let len = utf16_len(cleaned);
        if (12..=400).contains(&len) {
            entry.title = Some(cleaned.to_owned());
        }
    }

    let authors = author_list(author_part);
    if !authors.is_empty() {
        entry.authors = Some(authors);
    }

    entry
}

/// Full pipeline: text -> list of parsed entries (empty when no references section is found).
pub fn parse_bibliography(text: &str) -> Vec<ParsedEntry> {
    let Some(section) = find_references_section(text) else {
        return Vec::new();
    };
    split_entries(&section).into_iter().map(|e| parse_entry(&e)).collect()
}

pub fn split_entries_json(section: &str) -> String {
    serde_json::to_string(&split_entries(section)).unwrap_or_else(|_| "[]".to_owned())
}

pub fn parse_entry_json(raw: &str) -> String {
    serde_json::to_string(&parse_entry(raw)).unwrap_or_else(|_| "{}".to_owned())
}

pub fn parse_bibliography_json(text: &str) -> String {
    serde_json::to_string(&parse_bibliography(text)).unwrap_or_else(|_| "[]".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_references_with_wrapped_lines_and_dois() {
        let text = "Discussion text.\n\nReferences\n1. Smith J, Jones AB. Liver transplant outcomes in the modern era.\nLancet. 2019;393(10):100-9. doi:10.1016/S0140-6736(19)30001-1.\n2. Lee K, Park S, Kim Y. Machine-\nlearning prediction of graft failure. J Hepatol. 2020;73:1-10.\n3. World Health Organization. Global report on transplantation. Geneva: WHO; 2018.\n4. Chen L. A fourth entry that is long enough. Hepatology. 2021;1:2-3.\n";
        let refs = parse_bibliography(text);
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].doi.as_deref(), Some("10.1016/s0140-6736(19)30001-1"));
        assert_eq!(refs[0].year, Some(2019));
        assert_eq!(
            refs[0].title.as_deref(),
            Some("Liver transplant outcomes in the modern era")
        );
        assert_eq!(
            refs[0].authors.as_deref(),
            Some(&["Smith J".to_owned(), "Jones AB".to_owned()][..])
        );
        assert!(refs[1].raw.contains("prediction of graft"));
        assert_eq!(refs[1].year, Some(2020));
    }

    #[test]
    fn numbered_entries_run_together_in_one_paragraph() {
        let text = "References\n1. Boyd NF, Pater JL. Observer variation in records. J Chronic Dis 1979;32:327-32. 2. Horwitz RI, Yu EC. Assessing the reliability of data. J Chronic Dis 1984;37:825-31. 3. Schulz KF, Grimes DA. Case-control studies: research in reverse. Lancet 2002;359:431-4.";
        let years: Vec<Option<i64>> = parse_bibliography(text).into_iter().map(|r| r.year).collect();
        assert_eq!(years, vec![Some(1979), Some(1984), Some(2002)]);
    }

    #[test]
    fn bracketed_numbering() {
        let text = "REFERENCES\n[1] Foo A. First title of a paper here. Nature. 2010;1:1-2.\n[2] Bar B. Second title of a paper here. Science. 2011;2:3-4.\n[3] Baz C. Third title of a paper here. Cell. 2012;3:5-6.";
        let years: Vec<Option<i64>> = parse_bibliography(text).into_iter().map(|r| r.year).collect();
        assert_eq!(years, vec![Some(2010), Some(2011), Some(2012)]);
    }

    #[test]
    fn author_year_style() {
        let text = [
            "Body of the paper.",
            "References",
            "Anderson, J., & Brown, K. (2018). Surgical outcomes after liver resection. Journal of Surgery, 12(3), 45-60.",
            "Clark, P. (2020). Predicting graft survival with neural networks. Transplantation, 104, 1-10.",
            "https://doi.org/10.1097/TP.0000000000003000",
            "Davis, M., Evans, R., & Foster, T. (2015). A long study title that wraps across",
            "two lines in the PDF. Annals of Hepatology, 14, 200-210.",
        ]
        .join("\n");
        let refs = parse_bibliography(&text);
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].year, Some(2018));
        assert_eq!(
            refs[0].title.as_deref(),
            Some("Surgical outcomes after liver resection")
        );
        assert_eq!(
            refs[0].authors.as_deref(),
            Some(&["Anderson J".to_owned(), "Brown K".to_owned()][..])
        );
        assert_eq!(refs[1].doi.as_deref(), Some("10.1097/tp.0000000000003000"));
        assert!(refs[2]
            .title
            .as_deref()
            .unwrap()
            .contains("two lines in the PDF"));
    }

    #[test]
    fn no_references_heading_yields_nothing() {
        assert_eq!(find_references_section("just some text without a list"), None);
        assert!(parse_bibliography("nothing").is_empty());
        assert_eq!(parse_entry("x").raw, "x");
    }

    #[test]
    fn heading_and_end_heading_edge_cases() {
        let long_refs = "1. Alpha A. Something long enough here. J Med. 2020;1:1.\n".repeat(20);
        let text = format!(
            "1. References\nToo short\n\n2. Bibliography:\n{long_refs}\nAcknowledgments\nGrant support from XYZ."
        );
        let sec = find_references_section(&text).unwrap();
        assert!(sec.contains("Alpha A."));
        assert!(!sec.contains("Grant support"));
    }

    #[test]
    fn arbitrary_utf8_fuzz_never_panics() {
        for s in [
            "",
            "\0\r\n\u{2028}\u{2029}",
            "References\n1. 🦀. café-\nétude. 2020.\n2. 日本語.\n3. αβγ.",
            "References\n[1] 𐐷\0[2] 𐐷\0[3] 𐐷",
            "References\nSmith AB, van der Berg CD (2020a). “Title”. 10.1000/x",
        ] {
            let _ = find_references_section(s);
            let _ = parse_bibliography(s);
            let _ = parse_entry(s);
        }
    }

    #[test]
    fn json_wrappers() {
        let j = parse_entry_json("Doe J. A study of livers. J Hepatol. 2017;66:1-9.");
        let v: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["year"], 2017);
        assert_eq!(v["title"], "A study of livers");
        assert!(v.get("doi").is_none());
    }
}
