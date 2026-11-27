//! English-locale port of `Zotero.Date.strToDate` / `parseEDTF` / `strToMultipart`
//! (`core/src/zotero-db/zotero-date.ts`), so the `"YYYY-MM-DD <original text>"` value
//! written into `zotero.sqlite` matches what Zotero itself stores.

use serde::{Deserialize, Serialize};

const MONTHS_SHORT: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DateParts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    /// 0-indexed month (`0..=11`), as in Zotero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
}

#[inline]
fn is_js_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn normalize_ws_trim(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_ws = true; // trim leading whitespace
    for c in input.chars() {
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

fn count_ascii_digits(bytes: &[u8], start: usize, max: usize) -> usize {
    let mut n = 0;
    while n < max && start + n < bytes.len() && bytes[start + n].is_ascii_digit() {
        n += 1;
    }
    n
}

struct SlashMatch<'a> {
    m1: &'a str,
    m2: &'a str,
    m3: Option<&'a str>,
    m4: Option<&'a str>,
    m5: Option<&'a str>,
    m6: Option<&'a str>,
    m7: &'a str,
}

fn sep1_at(s: &str, pos: usize) -> Option<&str> {
    let rest = s.get(pos..)?;
    if rest.starts_with('-') || rest.starts_with('/') || rest.starts_with('.') {
        Some(&rest[..1])
    } else if rest.starts_with('年') {
        Some(&rest[..'年'.len_utf8()])
    } else {
        None
    }
}

fn sep2_at(s: &str, pos: usize) -> Option<&str> {
    let rest = s.get(pos..)?;
    if rest.starts_with('-') || rest.starts_with('/') || rest.starts_with('.') {
        Some(&rest[..1])
    } else if rest.starts_with('月') {
        Some(&rest[..'月'.len_utf8()])
    } else {
        None
    }
}

fn match_slash_re(s: &str) -> Option<SlashMatch<'_>> {
    let bytes = s.as_bytes();
    for (pos, ch) in s.char_indices() {
        if !ch.is_ascii_digit() {
            continue;
        }
        if pos > 0 && is_js_word(bytes[pos - 1]) {
            continue;
        }
        let max_d1 = count_ascii_digits(bytes, pos, 4);
        for d1 in (1..=max_d1).rev() {
            let p1 = pos + d1;
            // Try (m3, m4) present first, then absent.
            if let Some(s1) = sep1_at(s, p1) {
                let p2 = p1 + s1.len();
                let max_d2 = count_ascii_digits(bytes, p2, 2);
                for d2 in (1..=max_d2).rev() {
                    let p3 = p2 + d2;
                    // Try (m5, m6) present
                    if let Some(s2) = sep2_at(s, p3) {
                        let p4 = p3 + s2.len();
                        let max_d3 = count_ascii_digits(bytes, p4, 4);
                        for d3 in (1..=max_d3).rev() {
                            let end = p4 + d3;
                            if end == bytes.len() || !bytes[end].is_ascii_digit() {
                                return Some(SlashMatch {
                                    m1: &s[..pos],
                                    m2: &s[pos..p1],
                                    m3: Some(s1),
                                    m4: Some(&s[p2..p3]),
                                    m5: Some(s2),
                                    m6: Some(&s[p4..end]),
                                    m7: &s[end..],
                                });
                            }
                        }
                    }
                    // Try (m5, m6) absent
                    if p3 == bytes.len() || !bytes[p3].is_ascii_digit() {
                        return Some(SlashMatch {
                            m1: &s[..pos],
                            m2: &s[pos..p1],
                            m3: Some(s1),
                            m4: Some(&s[p2..p3]),
                            m5: None,
                            m6: None,
                            m7: &s[p3..],
                        });
                    }
                }
            }
            // (m3, m4) absent; try (m5, m6) present
            if let Some(s2) = sep2_at(s, p1) {
                let p4 = p1 + s2.len();
                let max_d3 = count_ascii_digits(bytes, p4, 4);
                for d3 in (1..=max_d3).rev() {
                    let end = p4 + d3;
                    if end == bytes.len() || !bytes[end].is_ascii_digit() {
                        return Some(SlashMatch {
                            m1: &s[..pos],
                            m2: &s[pos..p1],
                            m3: None,
                            m4: None,
                            m5: Some(s2),
                            m6: Some(&s[p4..end]),
                            m7: &s[end..],
                        });
                    }
                }
            }
            // Both absent
            if p1 == bytes.len() || !bytes[p1].is_ascii_digit() {
                return Some(SlashMatch {
                    m1: &s[..pos],
                    m2: &s[pos..p1],
                    m3: None,
                    m4: None,
                    m5: None,
                    m6: None,
                    m7: &s[p1..],
                });
            }
        }
    }
    None
}

/// Matches `( ?B\.? ?C\.?(?: ?E\.?)? | ?C\.? ?E\.? | ?A\.? ?D\.? )` at `pos`,
/// returning all candidate end offsets in regex backtracking (greedy) order.
fn era_suffix_ends(bytes: &[u8], pos: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    let max_sp = usize::from(pos < bytes.len() && bytes[pos] == b' ');
    // Try with space first, then without (greedy ` ?`).
    for sp in (0..=max_sp).rev() {
        let p = pos + sp;
        if p >= bytes.len() {
            continue;
        }
        let c0 = bytes[p].to_ascii_lowercase();
        if c0 == b'b' {
            // `B\.? ?C\.?(?: ?E\.?)?`
            let mut after_b = vec![p + 1];
            if p + 1 < bytes.len() && bytes[p + 1] == b'.' {
                after_b.insert(0, p + 2);
            }
            for pb in after_b {
                let max_sp2 = usize::from(pb < bytes.len() && bytes[pb] == b' ');
                for sp2 in (0..=max_sp2).rev() {
                    let pc = pb + sp2;
                    if pc < bytes.len() && bytes[pc].to_ascii_lowercase() == b'c' {
                        let mut after_c = vec![pc + 1];
                        if pc + 1 < bytes.len() && bytes[pc + 1] == b'.' {
                            after_c.insert(0, pc + 2);
                        }
                        for pce in after_c {
                            // Optional `(?: ?E\.?)?` (greedy: try present first)
                            let max_sp3 = usize::from(pce < bytes.len() && bytes[pce] == b' ');
                            for sp3 in (0..=max_sp3).rev() {
                                let pe = pce + sp3;
                                if pe < bytes.len() && bytes[pe].to_ascii_lowercase() == b'e' {
                                    if pe + 1 < bytes.len() && bytes[pe + 1] == b'.' {
                                        ends.push(pe + 2);
                                    }
                                    ends.push(pe + 1);
                                }
                            }
                            ends.push(pce);
                        }
                    }
                }
            }
        } else if c0 == b'c' || c0 == b'a' {
            // `C\.? ?E\.?` or `A\.? ?D\.?`
            let second = if c0 == b'c' { b'e' } else { b'd' };
            let mut after_first = vec![p + 1];
            if p + 1 < bytes.len() && bytes[p + 1] == b'.' {
                after_first.insert(0, p + 2);
            }
            for pf in after_first {
                let max_sp2 = usize::from(pf < bytes.len() && bytes[pf] == b' ');
                for sp2 in (0..=max_sp2).rev() {
                    let ps = pf + sp2;
                    if ps < bytes.len() && bytes[ps].to_ascii_lowercase() == second {
                        if ps + 1 < bytes.len() && bytes[ps + 1] == b'.' {
                            ends.push(ps + 2);
                        }
                        ends.push(ps + 1);
                    }
                }
            }
        }
    }
    ends
}

#[inline]
fn starts_with_ci(bytes: &[u8], pos: usize, lit: &[u8]) -> bool {
    bytes
        .get(pos..pos + lit.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(lit))
}

fn year_circa_prefixes(bytes: &[u8], pos: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for lit in [b"circa ".as_slice(), b"around ".as_slice(), b"about ".as_slice()] {
        if starts_with_ci(bytes, pos, lit) {
            out.push(pos + lit.len());
        }
    }
    if bytes.get(pos).is_some_and(|b| b.to_ascii_lowercase() == b'c') {
        let mut p = pos + 1;
        let has_dot = bytes.get(p) == Some(&b'.');
        if has_dot {
            p += 1;
        }
        let has_sp = bytes.get(p) == Some(&b' ');
        if has_sp {
            out.push(p + 1);
        }
        out.push(p);
    }
    out.push(pos);
    out
}

fn word_boundary_at(bytes: &[u8], pos: usize) -> bool {
    let prev = pos > 0 && is_js_word(bytes[pos - 1]);
    let next = pos < bytes.len() && is_js_word(bytes[pos]);
    prev != next
}

fn match_year_re(s: &str) -> Option<(&str, &str, &str)> {
    let bytes = s.as_bytes();
    for (pos, ch) in s.char_indices() {
        if !ch.is_ascii() || !is_js_word(ch as u8) {
            continue;
        }
        if pos > 0 && is_js_word(bytes[pos - 1]) {
            continue;
        }
        // Branch 1: optional circa prefix + 1..=4 digits + era suffix + \b
        for d_start in year_circa_prefixes(bytes, pos) {
            let max_d = count_ascii_digits(bytes, d_start, 4);
            for d in (1..=max_d).rev() {
                let suf_start = d_start + d;
                for end in era_suffix_ends(bytes, suf_start) {
                    if word_boundary_at(bytes, end) {
                        return Some((&s[..pos], &s[pos..end], &s[end..]));
                    }
                }
            }
        }
        // Branch 2: [0-9]{3,4} + \b
        let max_d = count_ascii_digits(bytes, pos, 4);
        if max_d >= 3 {
            for d in (3..=max_d).rev() {
                let end = pos + d;
                if word_boundary_at(bytes, end) {
                    return Some((&s[..pos], &s[pos..end], &s[end..]));
                }
            }
        }
    }
    None
}

fn match_month_re(s: &str) -> Option<(&str, usize, &str)> {
    let bytes = s.as_bytes();
    let mut last_match: Option<(&str, usize, &str)> = None;
    let mut prev_char: Option<(usize, char)> = None;
    for (idx, ch) in s.char_indices() {
        let boundary_ok = match prev_char {
            None => true,
            Some((_, pc)) => !pc.is_alphabetic(),
        };
        if boundary_ok && idx + 3 <= bytes.len() {
            let prefix = &bytes[idx..idx + 3];
            if let Some(mi) = MONTHS_SHORT.iter().position(|m| prefix.eq_ignore_ascii_case(m.as_bytes())) {
                let m1_end = prev_char.map_or(0, |(pi, _)| pi);
                let mut rest_end = idx + 3;
                while rest_end < bytes.len() && bytes[rest_end] != b' ' {
                    rest_end += 1;
                }
                let m3 = if rest_end < bytes.len() && bytes[rest_end] == b' ' {
                    &s[rest_end + 1..]
                } else {
                    ""
                };
                last_match = Some((&s[..m1_end], mi, m3));
            }
        }
        prev_char = Some((idx, ch));
    }
    last_match
}

fn match_day_re(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        if i > 0 && is_js_word(bytes[i - 1]) {
            continue;
        }
        let max_d = count_ascii_digits(bytes, i, 2);
        for d in (1..=max_d).rev() {
            let p = i + d;
            // Try ordinal suffix first
            if p + 2 <= bytes.len() {
                let suf = &bytes[p..p + 2];
                if suf.eq_ignore_ascii_case(b"st")
                    || suf.eq_ignore_ascii_case(b"nd")
                    || suf.eq_ignore_ascii_case(b"rd")
                    || suf.eq_ignore_ascii_case(b"th")
                {
                    let end = p + 2;
                    if word_boundary_at(bytes, end) {
                        return s[i..p].parse::<u32>().ok();
                    }
                }
            }
            if word_boundary_at(bytes, p) {
                return s[i..p].parse::<u32>().ok();
            }
        }
    }
    None
}

/// Port of `Zotero.Date.strToDate` (en-US): extracts year (as string), 0-indexed month, and day
/// found in a free-form date string. `current_year` is used to resolve 2-digit years.
pub fn str_to_date(input: &str, current_year: i32) -> DateParts {
    let mut date = DateParts::default();
    let normalized = normalize_ws_trim(input);
    if normalized.is_empty() {
        return date;
    }

    let mut parts: Vec<String> = Vec::new();
    let mut handled = false;
    let mut slash_year_num: Option<i32> = None;

    if let Some(m) = match_slash_re(&normalized) {
        let sep_ok = m.m5.is_none()
            || m.m3.is_none()
            || m.m3 == m.m5
            || (m.m3 == Some("年") && m.m5 == Some("月"));
        let span_ok = (m.m4.is_some() && m.m6.is_some()) || (m.m1.is_empty() && m.m7.is_empty());
        if sep_ok && span_ok {
            let (year, mut month, mut day) = if m.m2.len() == 3 || m.m2.len() == 4 || m.m3 == Some("年") {
                (Some(m.m2), m.m4, m.m6)
            } else if m.m4.is_none() && m.m6.is_some() {
                (m.m6, Some(m.m2), None)
            } else {
                (m.m6, Some(m.m2), m.m4)
            };

            let long_year = year.is_some_and(|y| y.len() > 2);
            let mut y = year.and_then(|s| s.parse::<i32>().ok());
            let mut d = day.take().and_then(|s| s.parse::<u32>().ok());
            let mut mo = month.take().and_then(|s| s.parse::<u32>().ok());

            if let Some(mv) = mo
                && mv > 12
            {
                let old_d = d;
                d = Some(mv);
                mo = old_d;
            }
            if mo.is_none_or(|mv| mv <= 12) && d.is_none_or(|dv| dv <= 31) {
                if let Some(yv) = y
                    && yv != 0
                    && yv < 100
                    && !long_year
                {
                    let two_digit = current_year.rem_euclid(100);
                    let century = current_year - two_digit;
                    y = Some(if yv <= two_digit {
                        century + yv
                    } else {
                        century - 100 + yv
                    });
                }
                if let Some(yv) = y {
                    slash_year_num = Some(yv);
                    date.year = Some(yv.to_string());
                }
                if let Some(dv) = d
                    && dv != 0
                {
                    date.day = Some(dv);
                }
                if let Some(mv) = mo
                    && mv != 0
                {
                    date.month = Some(mv - 1);
                }
                parts.push(m.m1.to_string());
                parts.push(m.m7.to_string());
                handled = true;
            }
        }
    }

    if !handled {
        date = DateParts::default();
        parts.push(normalized);
    }

    if slash_year_num.is_none_or(|y| y == 0) {
        for i in 0..parts.len() {
            if let Some((before, yr, after)) = match_year_re(&parts[i]) {
                let before = before.to_string();
                let yr = yr.to_string();
                let after = after.to_string();
                date.year = Some(yr);
                parts.splice(i..=i, [before, after]);
                break;
            }
        }
    }

    if date.month.is_none() {
        for i in 0..parts.len() {
            if let Some((before, mi, after)) = match_month_re(&parts[i]) {
                let before = before.to_string();
                let after = after.to_string();
                date.month = Some(mi as u32);
                parts.splice(i..=i, [before, after]);
                break;
            }
        }
    }

    if date.day.is_none_or(|d| d == 0) {
        for i in 0..parts.len() {
            if let Some(dv) = match_day_re(&parts[i])
                && dv <= 31
            {
                date.day = Some(dv);
                parts[i].clear();
                break;
            }
        }
    }

    date
}

// ---------------------------------------------------------------- EDTF subset (Zotero.Date.parseEDTF)

fn normalize_dashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for c in s.chars() {
        let mapped = match c {
            '–' | '—' | '−' | '-' => '-',
            other => {
                prev_dash = false;
                out.push(other);
                continue;
            }
        };
        if !prev_dash {
            out.push(mapped);
            prev_dash = true;
        }
    }
    out
}

fn strip_circa_prefix(s: &str) -> (&str, bool) {
    let bytes = s.as_bytes();
    let prefix_len = if bytes.starts_with(b"~") {
        1
    } else if starts_with_ci(bytes, 0, b"circa ") {
        6
    } else if starts_with_ci(bytes, 0, b"about ") {
        6
    } else if starts_with_ci(bytes, 0, b"around ") {
        7
    } else if starts_with_ci(bytes, 0, b"ca.") {
        let p = 3;
        p + usize::from(bytes.get(p) == Some(&b' '))
    } else if starts_with_ci(bytes, 0, b"ca ") {
        3
    } else if starts_with_ci(bytes, 0, b"ca") && bytes.len() == 2 {
        2
    } else if starts_with_ci(bytes, 0, b"c.") {
        let p = 2;
        p + usize::from(bytes.get(p) == Some(&b' '))
    } else {
        0
    };
    if prefix_len == 0 {
        return (s, false);
    }
    let rest = s[prefix_len..].trim_start_matches(|c: char| is_js_whitespace(c));
    (rest, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EraKind {
    Bce,
    Ce,
}

/// Match `B\.?\s?C\.?(?:\s?E\.?)?` or `C\.?\s?E\.?|A\.?\s?D\.?` at `pos`, returning `(end, EraKind)`.
fn parse_era_marker_at(s: &str, pos: usize) -> Option<(usize, EraKind)> {
    let rest = s.get(pos..)?;
    let mut chars = rest.char_indices();
    let (_, c0) = chars.next()?;
    let c0l = c0.to_ascii_lowercase();

    let consume_opt_dot_and_space = |s_rest: &str, mut off: usize| -> usize {
        if s_rest[off..].starts_with('.') {
            off += 1;
        }
        if let Some((_, ws)) = s_rest[off..].char_indices().next()
            && is_js_whitespace(ws)
        {
            off += ws.len_utf8();
        }
        off
    };

    if c0l == 'b' {
        let p = consume_opt_dot_and_space(rest, c0.len_utf8());
        let c1 = rest[p..].chars().next()?;
        if c1.to_ascii_lowercase() != 'c' {
            return None;
        }
        let mut p_c = p + c1.len_utf8();
        if rest[p_c..].starts_with('.') {
            p_c += 1;
        }
        // Optional `(?:\s?E\.?)?`
        let mut p_sp = p_c;
        if let Some((_, ws)) = rest[p_sp..].char_indices().next()
            && is_js_whitespace(ws)
        {
            p_sp += ws.len_utf8();
        }
        if let Some(ce) = rest[p_sp..].chars().next()
            && ce.to_ascii_lowercase() == 'e'
        {
            let mut pe = p_sp + ce.len_utf8();
            if rest[pe..].starts_with('.') {
                pe += 1;
            }
            return Some((pos + pe, EraKind::Bce));
        }
        return Some((pos + p_c, EraKind::Bce));
    }

    if c0l == 'c' || c0l == 'a' {
        let expected = if c0l == 'c' { 'e' } else { 'd' };
        let p = consume_opt_dot_and_space(rest, c0.len_utf8());
        let c1 = rest[p..].chars().next()?;
        if c1.to_ascii_lowercase() != expected {
            return None;
        }
        let mut pe = p + c1.len_utf8();
        if rest[pe..].starts_with('.') {
            pe += 1;
        }
        return Some((pos + pe, EraKind::Ce));
    }

    None
}

fn skip_ws(s: &str, mut pos: usize) -> usize {
    while let Some(c) = s[pos..].chars().next() {
        if is_js_whitespace(c) {
            pos += c.len_utf8();
        } else {
            break;
        }
    }
    pos
}

fn format_year_with_era(year: &str, era: EraKind) -> String {
    let padded = format!("{:0>4}", year);
    if era == EraKind::Bce {
        format!("-{padded}")
    } else {
        padded
    }
}

fn era_to_edtf(s: &str) -> Option<String> {
    let mut pos = 0;
    let mut prefix: Option<EraKind> = None;
    if let Some((end, kind)) = parse_era_marker_at(s, pos)
        && kind == EraKind::Ce
    {
        prefix = Some(kind);
        pos = skip_ws(s, end);
    }

    let d1 = count_ascii_digits(s.as_bytes(), pos, 4);
    if d1 == 0 {
        return None;
    }
    let begin_year = &s[pos..pos + d1];
    pos += d1;

    let ws_after_d1 = skip_ws(s, pos);
    let mut begin_marker0: Option<EraKind> = None;
    if let Some((end, kind)) = parse_era_marker_at(s, ws_after_d1) {
        begin_marker0 = Some(kind);
        pos = end;
    }

    if prefix.is_some() && begin_marker0.is_some() {
        return None;
    }
    let begin_marker = prefix.or(begin_marker0);

    if pos == s.len() {
        let bm = begin_marker?;
        if begin_year.bytes().all(|b| b == b'0') {
            return None;
        }
        return Some(format_year_with_era(begin_year, bm));
    }

    // Try range: `\s*-\s*([0-9]{1,4})(?:\s*(BCE|CE))?$`
    let p_dash = skip_ws(s, pos);
    if !s[p_dash..].starts_with('-') {
        return None;
    }
    let p_end_year = skip_ws(s, p_dash + 1);
    let d2 = count_ascii_digits(s.as_bytes(), p_end_year, 4);
    if d2 == 0 {
        return None;
    }
    let end_year = &s[p_end_year..p_end_year + d2];
    let p_after_d2 = p_end_year + d2;
    let p_end_marker = skip_ws(s, p_after_d2);
    let (end_pos, end_marker) = if p_end_marker == s.len() {
        (p_end_marker, None)
    } else {
        let (end, kind) = parse_era_marker_at(s, p_end_marker)?;
        (end, Some(kind))
    };

    if end_pos != s.len() {
        return None;
    }
    if begin_marker.is_none() && end_marker.is_none() {
        return None;
    }
    if begin_year.bytes().all(|b| b == b'0') || end_year.bytes().all(|b| b == b'0') {
        return None;
    }
    let bm = begin_marker.or(end_marker)?;
    let em = end_marker.or(begin_marker)?;
    Some(format!(
        "{}/{}",
        format_year_with_era(begin_year, bm),
        format_year_with_era(end_year, em)
    ))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    if month == 2 {
        if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
            29
        } else {
            28
        }
    } else if matches!(month, 4 | 6 | 9 | 11) {
        30
    } else {
        31
    }
}

fn has_era_notation(s: &str) -> bool {
    let bytes = s.as_bytes();
    // NEGATIVE_YEAR_RE = /(?:^|\/)-[0-9]/
    for i in 0..bytes.len() {
        if bytes[i] == b'-'
            && (i == 0 || bytes[i - 1] == b'/')
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
        {
            return true;
        }
    }

    // ERA_MARKER_RE: `[0-9]\s*(?:BCE|CE)` or `(?:CE)\s*[0-9]`
    let mut has_marker = false;
    for (idx, _) in s.char_indices() {
        if let Some((end, kind)) = parse_era_marker_at(s, idx) {
            if idx > 0 {
                let mut before = idx;
                while before > 0 {
                    let prev_char = s[..before].chars().next_back().unwrap();
                    if is_js_whitespace(prev_char) {
                        before -= prev_char.len_utf8();
                    } else {
                        if prev_char.is_ascii_digit() {
                            has_marker = true;
                        }
                        break;
                    }
                }
            }
            if !has_marker && kind == EraKind::Ce {
                let after = skip_ws(s, end);
                if after < bytes.len() && bytes[after].is_ascii_digit() {
                    has_marker = true;
                }
            }
            if has_marker {
                break;
            }
        }
    }
    if !has_marker {
        return false;
    }

    // Strip all era markers and check EDTF_CHARS_RE = /^[-0-9T:+Z~?%/\s.]*$/i
    let mut stripped = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some((end, _)) = parse_era_marker_at(s, i) {
            i = end;
        } else {
            let ch = s[i..].chars().next().unwrap();
            stripped.push(ch);
            i += ch.len_utf8();
        }
    }
    stripped.chars().all(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                '-' | 'T' | 't' | ':' | '+' | 'Z' | 'z' | '~' | '?' | '%' | '/' | '.'
            )
            || is_js_whitespace(c)
    })
}

fn pad_negative_years(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 4);
    let mut i = 0;
    while i < bytes.len() {
        if (i == 0 || bytes[i - 1] == b'/') && bytes[i] == b'-' {
            let d = count_ascii_digits(bytes, i + 1, 4);
            if (1..=3).contains(&d) {
                let after = i + 1 + d;
                if after == bytes.len() || matches!(bytes[after], b'-' | b'~' | b'?' | b'%' | b'/') {
                    out.push('-');
                    for _ in 0..(4 - d) {
                        out.push('0');
                    }
                    out.push_str(&s[i + 1..after]);
                    i = after;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_edtf_part_shape(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    if rest.len() < 4 || !rest.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return false;
    }
    rest[4..]
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'~' | b'?' | b'%'))
}

fn parse_edtf_single(s: &str) -> Option<(i32, DateParts)> {
    let s = s.strip_suffix(['~', '?', '%']).unwrap_or(s);
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    if rest.len() < 4 || !rest.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut year = rest[..4].parse::<i32>().ok()?;
    if neg {
        year = -year;
    }
    let tail = &rest[4..];
    let mut month: Option<u32> = None;
    let mut day: Option<u32> = None;
    if !tail.is_empty() {
        let after_m = tail.strip_prefix('-')?;
        if after_m.len() < 2 || !after_m.as_bytes()[..2].iter().all(u8::is_ascii_digit) {
            return None;
        }
        let m_val = after_m[..2].parse::<u32>().ok()?;
        if !(1..=12).contains(&m_val) {
            return None;
        }
        month = Some(m_val - 1);
        let tail2 = &after_m[2..];
        if !tail2.is_empty() {
            let after_d = tail2.strip_prefix('-')?;
            if after_d.len() != 2 || !after_d.as_bytes().iter().all(u8::is_ascii_digit) {
                return None;
            }
            let d_val = after_d.parse::<u32>().ok()?;
            if d_val < 1 || d_val > days_in_month(year, m_val) {
                return None;
            }
            day = Some(d_val);
        }
    }
    Some((
        year,
        DateParts {
            year: Some(year.to_string()),
            month,
            day,
        },
    ))
}

/// Port of `parseEdtfBegin`: returns the start of an EDTF date or interval,
/// or `None` if `input` is not in the supported subset.
pub fn parse_edtf_begin(input: &str) -> Option<DateParts> {
    let normalized = normalize_dashes(input.trim());
    let (after_circa, circa) = strip_circa_prefix(&normalized);
    let mut str_val = match era_to_edtf(after_circa) {
        Some(era) => era,
        None => after_circa.to_string(),
    };

    let first = str_val.bytes().next()?;
    if !(first == b'-' || first.is_ascii_digit()) {
        return None;
    }
    if str_val.chars().any(is_js_whitespace) {
        return None;
    }

    str_val = pad_negative_years(&str_val);

    // `^([0-9]{4})-([0-9]{2}|[0-9]{4})$`
    let b = str_val.as_bytes();
    if (b.len() == 7 || b.len() == 9)
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..].iter().all(u8::is_ascii_digit)
    {
        let begin: i32 = str_val[..4].parse().ok()?;
        let mut end: i32 = str_val[5..].parse().ok()?;
        if b.len() == 7 {
            end = if end > 12 { (begin / 100) * 100 + end } else { 0 };
        }
        if end > begin {
            str_val = format!("{}/{:04}", &str_val[..4], end);
        }
    }

    if circa && !str_val.ends_with(['~', '?', '%']) {
        str_val.push('~');
    }

    let mut slash_parts = str_val.split('/');
    let begin_str = slash_parts.next()?;
    let end_str = slash_parts.next();
    if slash_parts.next().is_some() {
        return None;
    }
    if !is_edtf_part_shape(begin_str) || end_str.is_some_and(|e| !is_edtf_part_shape(e)) {
        return None;
    }

    let (begin_y, begin_parts) = parse_edtf_single(begin_str)?;
    if let Some(es) = end_str {
        let (end_y, end_parts) = parse_edtf_single(es)?;
        let key = |y: i32, p: &DateParts| -> i64 {
            i64::from(y) * 10000
                + p.month.map_or(0, |m| i64::from(m + 1) * 100)
                + i64::from(p.day.unwrap_or(0))
        };
        if key(end_y, &end_parts) <= key(begin_y, &begin_parts) {
            return None;
        }
    }
    Some(begin_parts)
}

/// Port of `Zotero.Date.strToMultipart`: `"YYYY-MM-DD <original text>"`,
/// `00` for missing month/day, `0000` when there is no usable year, and `""` for empty input.
pub fn str_to_multipart(input: &str, current_year: i32) -> String {
    if input.is_empty() {
        return String::new();
    }
    let parts = if let Some(edtf) = parse_edtf_begin(input) {
        edtf
    } else {
        let norm = normalize_dashes(input.trim());
        let (stripped, _) = strip_circa_prefix(&norm);
        if has_era_notation(stripped) {
            DateParts::default()
        } else {
            str_to_date(input, current_year)
        }
    };

    let year_raw = parts.year.as_deref().unwrap_or("");
    let year = if (1..=4).contains(&year_raw.len()) && year_raw.bytes().all(|b| b.is_ascii_digit()) && year_raw != "0" {
        format!("{:0>4}", year_raw)
    } else {
        "0000".to_string()
    };
    let month = match parts.month {
        Some(m) => format!("{:02}", m + 1),
        None => "00".to_string(),
    };
    let day = match parts.day {
        Some(d) if d != 0 => format!("{:02}", d),
        _ => "00".to_string(),
    };
    format!("{year}-{month}-{day} {input}")
}

#[cfg(not(target_arch = "wasm32"))]
pub fn current_utc_year() -> i32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400) + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2)) as i32
}

#[cfg(not(target_arch = "wasm32"))]
pub fn str_to_date_now(input: &str) -> DateParts {
    str_to_date(input, current_utc_year())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn str_to_multipart_now(input: &str) -> String {
    str_to_multipart(input, current_utc_year())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REF_YEAR: i32 = 2026;

    #[test]
    fn edtf_and_multipart_utilities() {
        assert_eq!(str_to_multipart("2021-05-13", REF_YEAR), "2021-05-13 2021-05-13");
        assert_eq!(str_to_multipart("2021/2026", REF_YEAR), "2021-00-00 2021/2026");
        assert_eq!(str_to_multipart("2021-05/2021-06", REF_YEAR), "2021-05-00 2021-05/2021-06");
        assert_eq!(str_to_multipart("2004-06~", REF_YEAR), "2004-06-00 2004-06~");
        assert_eq!(str_to_multipart("ca. 1900", REF_YEAR), "1900-00-00 ca. 1900");
        assert_eq!(str_to_multipart("429 CE", REF_YEAR), "0429-00-00 429 CE");
        assert_eq!(str_to_multipart("-500/-750", REF_YEAR), "0000-00-00 -500/-750");
        assert_eq!(str_to_multipart("500-750 BCE", REF_YEAR), "0000-00-00 500-750 BCE");
        assert_eq!(str_to_multipart("1996-1995", REF_YEAR), "1996-00-00 1996-1995");
        assert_eq!(str_to_multipart("-0429", REF_YEAR), "0000-00-00 -0429");
        assert_eq!(str_to_multipart("429 BCE", REF_YEAR), "0000-00-00 429 BCE");
        assert_eq!(str_to_multipart("", REF_YEAR), "");
    }

    #[test]
    fn str_to_date_basics() {
        assert_eq!(str_to_date("", REF_YEAR), DateParts::default());
        assert_eq!(str_to_date(" ", REF_YEAR), DateParts::default());

        let o = str_to_date("June 26, 2010", REF_YEAR);
        assert_eq!(o.month, Some(5));
        assert_eq!(o.day, Some(26));
        assert_eq!(o.year.as_deref(), Some("2010"));

        let o = str_to_date("26 June 2010", REF_YEAR);
        assert_eq!(o.month, Some(5));
        assert_eq!(o.day, Some(26));
        assert_eq!(o.year.as_deref(), Some("2010"));
    }

    #[test]
    fn str_to_date_leading_zeros_and_two_digit_years() {
        assert_eq!(str_to_date("001", REF_YEAR).year.as_deref(), Some("1"));
        assert_eq!(str_to_date("0001", REF_YEAR).year.as_deref(), Some("1"));
        assert_eq!(str_to_date("012", REF_YEAR).year.as_deref(), Some("12"));
        assert_eq!(str_to_date("0012", REF_YEAR).year.as_deref(), Some("12"));
        assert_eq!(str_to_date("0123", REF_YEAR).year.as_deref(), Some("123"));
        assert_eq!(str_to_date("01/01/08", REF_YEAR).year.as_deref(), Some("2008"));

        assert_eq!(str_to_date("1/1/68", 2026).year.as_deref(), Some("1968"));
        assert_eq!(str_to_date("1/1/19", 2026).year.as_deref(), Some("2019"));
        assert_eq!(str_to_date("1/1/26", 2026).year.as_deref(), Some("2026"));
        assert_eq!(str_to_date("1/1/27", 2026).year.as_deref(), Some("1927"));
    }

    #[test]
    fn str_to_date_partial_dates() {
        let o = str_to_date("8/2020", REF_YEAR);
        assert_eq!(o.month, Some(7));
        assert_eq!(o.day, None);
        assert_eq!(o.year.as_deref(), Some("2020"));

        let o = str_to_date("08/2020", REF_YEAR);
        assert_eq!(o.month, Some(7));
        assert_eq!(o.day, None);
        assert_eq!(o.year.as_deref(), Some("2020"));

        let o = str_to_date("1", REF_YEAR);
        assert_eq!(o.month, Some(0));
        assert_eq!(o.year, None);

        let o = str_to_date("25", REF_YEAR);
        assert_eq!(o.day, Some(25));
        assert_eq!(o.month, None);
        assert_eq!(o.year, None);
    }

    #[test]
    fn corpus_matches_zotero_compat() {
        let cases = [
            ("2021-05-13", "2021-05-13 2021-05-13"),
            ("Spring 2020", "2020-00-00 Spring 2020"),
            ("in press", "0000-00-00 in press"),
            ("forthcoming 2021", "2021-00-00 forthcoming 2021"),
            ("2020 Feb 15", "2020-02-15 2020 Feb 15"),
            ("15 Feb 2020", "2020-02-15 15 Feb 2020"),
            ("Feb. 15, 2020", "2020-02-15 Feb. 15, 2020"),
            ("Sept 5, 2019", "2019-09-05 Sept 5, 2019"),
            ("Sep. 2019", "2019-09-00 Sep. 2019"),
            ("2019-5-3", "2019-05-03 2019-5-3"),
            ("2019/05/03", "2019-05-03 2019/05/03"),
            ("13/05/2019", "2019-05-13 13/05/2019"),
            ("05/13/2019", "2019-05-13 05/13/2019"),
            ("12/25/2019", "2019-12-25 12/25/2019"),
            ("25/12/2019", "2019-12-25 25/12/2019"),
            ("May 2020-June 2020", "2020-05-00 May 2020-June 2020"),
            ("2019-2020", "2019-00-00 2019-2020"),
            ("c. 1950", "1950-00-00 c. 1950"),
            ("1950s", "0000-00-00 1950s"),
            ("n.d.", "0000-00-00 n.d."),
            ("Winter 2019", "2019-00-00 Winter 2019"),
            ("2020-02", "2020-02-00 2020-02"),
            ("2020-02-30", "2020-02-30 2020-02-30"),
            ("  2020  ", "2020-00-00   2020  "),
            ("2020-05-04T10:00:00Z", "2020-05-04 2020-05-04T10:00:00Z"),
            ("2020-05-04 10:00:00", "2020-05-04 2020-05-04 10:00:00"),
            ("Monday, June 3, 2019", "2019-06-03 Monday, June 3, 2019"),
            ("3 June, 2019", "2019-06-03 3 June, 2019"),
            ("Mar 3", "0000-03-03 Mar 3"),
            ("2012, March 3", "2012-03-03 2012, March 3"),
            ("1000-900 BCE", "0000-00-00 1000-900 BCE"),
            ("AD 429", "0429-00-00 AD 429"),
            ("~1995", "1995-00-00 ~1995"),
            ("1995-96", "1995-00-00 1995-96"),
            ("1995–1996", "1995-00-00 1995–1996"),
            ("2024-02-29", "2024-02-29 2024-02-29"),
            ("2023-02-29", "2023-02-29 2023-02-29"),
            ("2021-13", "2021-00-13 2021-13"),
            ("196X", "0000-00-00 196X"),
            ("2021/..", "2021-00-00 2021/.."),
            ("Summer 429 BCE", "0000-00-00 Summer 429 BCE"),
            ("January 10, 200 BCE", "0000-01-10 January 10, 200 BCE"),
            ("12 March", "0000-03-12 12 March"),
            ("March 12", "0000-03-12 March 12"),
            ("Sunday", "0000-00-00 Sunday"),
            ("Q3 2019", "2019-00-00 Q3 2019"),
            ("2019 Q3", "2019-00-00 2019 Q3"),
            ("2019年5月3日", "2019-05-03 2019年5月3日"),
            ("26th June 2010", "2010-06-26 26th June 2010"),
            ("429 B.C.E.", "0000-00-00 429 B.C.E."),
            ("circa 429 B.C.E.", "0000-00-00 circa 429 B.C.E."),
            ("0000-01-01", "0000-01-01 0000-01-01"),
            ("01/01/00", "0000-01-01 01/01/00"),
            ("01/01/00 2020", "2020-01-01 01/01/00 2020"),
            ("Published March 13, 2005.", "2005-03-13 Published March 13, 2005."),
            ("Spring/March 2020", "2020-03-00 Spring/March 2020"),
            ("May-June 2020", "2020-06-00 May-June 2020"),
            ("January February 2020", "2020-02-00 January February 2020"),
        ];
        for (input, expected) in cases {
            assert_eq!(str_to_multipart(input, REF_YEAR), expected, "input: {input:?}");
        }
        assert_eq!(str_to_date("429 B.C.E.", REF_YEAR).year.as_deref(), Some("429 B.C.E"));
        assert_eq!(str_to_date("circa 429 B.C.E.", REF_YEAR).year.as_deref(), Some("circa 429 B.C.E"));
        assert_eq!(str_to_date("01/01/00", REF_YEAR).year.as_deref(), Some("0"));
        assert_eq!(str_to_date("01/01/00 2020", REF_YEAR).year.as_deref(), Some("2020"));
    }

    #[test]
    fn fuzz_arbitrary_utf8_and_nul_no_panic() {
        let nasty = [
            "\0\0\0",
            "📅 2020年5月3日 — café ☕",
            "429 B.C.E.",
            "circa 429 B.C.E.",
            "----",
            "/",
            "-/",
            "9999999999999999999999999",
            "ééé/éé/éé",
            "2020-05-04\u{FEFF}10:00",
        ];
        for s in nasty {
            let _ = str_to_date(s, REF_YEAR);
            let _ = parse_edtf_begin(s);
            let _ = str_to_multipart(s, REF_YEAR);
        }
    }

    #[test]
    fn generated_dates_matrix_matches_zotero() {
        let months = [
            "January", "Feb", "March", "Apr.", "May", "June", "Jul", "August", "Sept", "Oct", "November", "Dec",
        ];
        let mut count = 0;
        for (mi, m) in months.iter().enumerate() {
            let mm = mi + 1;
            for (d, y) in [(1usize, 1999usize), (13, 2005), (28, 2020), (31, 1870)] {
                let forms = [
                    (format!("{m} {d}, {y}"), format!("{y:04}-{mm:02}-{d:02}")),
                    (format!("{d} {m} {y}"), format!("{y:04}-{mm:02}-{d:02}")),
                    (format!("{m} {y}"), format!("{y:04}-{mm:02}-00")),
                    (format!("{y} {m} {d}"), format!("{y:04}-{mm:02}-{d:02}")),
                    (format!("{y}-{mm:02}-{d:02}"), format!("{y:04}-{mm:02}-{d:02}")),
                    (format!("{mm}/{d}/{y}"), format!("{y:04}-{mm:02}-{d:02}")),
                    (
                        format!("{d}/{mm}/{y}"),
                        if d > 12 {
                            format!("{y:04}-{mm:02}-{d:02}")
                        } else {
                            format!("{y:04}-{d:02}-{mm:02}")
                        },
                    ),
                    (format!("{mm}/{y}"), format!("{y:04}-{mm:02}-00")),
                    (format!("Published {m} {d}, {y}."), format!("{y:04}-{mm:02}-{d:02}")),
                    (format!("Spring/{m} {y}"), format!("{y:04}-{mm:02}-00")),
                ];
                for (input, prefix) in forms {
                    let expected = format!("{prefix} {input}");
                    assert_eq!(str_to_multipart(&input, REF_YEAR), expected, "input: {input:?}");
                    count += 1;
                }
            }
        }
        assert_eq!(count, 480);
    }
}
