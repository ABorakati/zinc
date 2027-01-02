//! Date parsing and SQLite multipart date formatting (`"YYYY-MM-DD <raw>"`).
//!
//! Supports:
//! - Extended Date/Time Format (EDTF) subset: ISO-8601 dates, negative/BCE and CE/AD era
//!   notations, approximate/uncertain qualifiers (`~`, `?`, `%`, `c.`, `ca.`, `circa`, `about`,
//!   `around`), short year ranges (`1995-96`), and slash-delimited intervals (`2020-05/2020-06`).
//! - Free-form English date strings: numeric slash/dash/dot/CJK dates (`YYYY-MM-DD`, `MM/DD/YYYY`,
//!   `DD/MM/YYYY`, `2019年5月3日`), month names/abbreviations, ordinal days (`1st`, `2nd`, `26th`),
//!   and standalone or era-qualified years.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Extracted calendar components of a parsed date string.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DateParts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    /// Zero-indexed month (`0..=11`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
}

/// Compact allocation-free parsed representation used internally before materializing `DateParts`
/// or formatting multipart strings.
#[derive(Clone, Copy, Default)]
enum ParsedYear<'a> {
    #[default]
    None,
    Numeric(i32),
    Text(&'a str),
}

#[derive(Clone, Copy, Default)]
struct RawDate<'a> {
    year: ParsedYear<'a>,
    month: Option<u32>,
    day: Option<u32>,
}

impl RawDate<'_> {
    #[inline]
    fn into_date_parts(self) -> DateParts {
        let year = match self.year {
            ParsedYear::None => None,
            ParsedYear::Numeric(y) => Some(y.to_string()),
            ParsedYear::Text(s) => Some(s.to_owned()),
        };
        DateParts {
            year,
            month: self.month,
            day: self.day,
        }
    }
}

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_word_boundary(bytes: &[u8], pos: usize) -> bool {
    let prev = pos > 0 && is_word_byte(bytes[pos - 1]);
    let next = pos < bytes.len() && is_word_byte(bytes[pos]);
    prev != next
}

#[inline]
fn is_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

#[inline]
fn contains_any_ws(s: &str) -> bool {
    if s.is_ascii() {
        s.as_bytes().iter().any(|&b| is_ascii_ws(b))
    } else {
        s.chars().any(is_ws)
    }
}

/// Trims leading/trailing whitespace (including U+FEFF) and collapses internal whitespace runs
/// into single ASCII spaces, borrowing `input` without allocation when already normalized.
fn collapse_ws(input: &str) -> Cow<'_, str> {
    if input.is_ascii() {
        let bytes = input.as_bytes();
        let mut already_clean = true;
        if let Some(&first) = bytes.first()
            && (is_ascii_ws(first) || is_ascii_ws(bytes[bytes.len() - 1]))
        {
            already_clean = false;
        }
        if already_clean {
            let mut prev_space = false;
            for &b in bytes {
                if b == b' ' {
                    if prev_space {
                        already_clean = false;
                        break;
                    }
                    prev_space = true;
                } else if is_ascii_ws(b) {
                    already_clean = false;
                    break;
                } else {
                    prev_space = false;
                }
            }
        }
        if already_clean {
            return Cow::Borrowed(input);
        }
    }

    let mut out = String::with_capacity(input.len());
    let mut in_ws = true;
    for c in input.chars() {
        if is_ws(c) {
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
    Cow::Owned(out)
}

#[inline]
fn count_digits(bytes: &[u8], start: usize, max: usize) -> usize {
    let limit = max.min(bytes.len().saturating_sub(start));
    let mut n = 0;
    while n < limit && bytes[start + n].is_ascii_digit() {
        n += 1;
    }
    n
}

#[inline]
fn parse_ascii_u32(bytes: &[u8]) -> u32 {
    let mut val = 0u32;
    for &b in bytes {
        val = val * 10 + u32::from(b - b'0');
    }
    val
}

#[inline]
fn starts_with_ascii_ci(bytes: &[u8], pos: usize, lit: &[u8]) -> bool {
    bytes
        .get(pos..pos + lit.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(lit))
}

#[inline]
fn lookup_month_prefix(b0: u8, b1: u8, b2: u8) -> Option<u32> {
    let key = [
        b0.to_ascii_lowercase(),
        b1.to_ascii_lowercase(),
        b2.to_ascii_lowercase(),
    ];
    match &key {
        b"jan" => Some(0),
        b"feb" => Some(1),
        b"mar" => Some(2),
        b"apr" => Some(3),
        b"may" => Some(4),
        b"jun" => Some(5),
        b"jul" => Some(6),
        b"aug" => Some(7),
        b"sep" => Some(8),
        b"oct" => Some(9),
        b"nov" => Some(10),
        b"dec" => Some(11),
        _ => None,
    }
}

// ----------------------------------------------------------------- Free-form date parsing

/// Fixed-capacity list of remaining unconsumed text slices (at most 4 during `str_to_date`).
struct TextSpans<'a> {
    items: [&'a str; 4],
    len: usize,
}

impl<'a> TextSpans<'a> {
    #[inline]
    fn from_one(s: &'a str) -> Self {
        Self {
            items: [s, "", "", ""],
            len: 1,
        }
    }

    #[inline]
    fn from_two(a: &'a str, b: &'a str) -> Self {
        Self {
            items: [a, b, "", ""],
            len: 2,
        }
    }

    #[inline]
    fn as_slice(&self) -> &[&'a str] {
        &self.items[..self.len]
    }

    /// Replaces `items[idx]` with `[before, after]`, shifting later elements right.
    #[inline]
    fn replace_with_pair(&mut self, idx: usize, before: &'a str, after: &'a str) {
        let mut i = self.len;
        while i > idx + 1 {
            self.items[i] = self.items[i - 1];
            i -= 1;
        }
        self.items[idx] = before;
        self.items[idx + 1] = after;
        self.len += 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumSep {
    Dash,
    Slash,
    Dot,
    YearCjk,
    MonthCjk,
}

impl NumSep {
    #[inline]
    fn len(self) -> usize {
        match self {
            NumSep::Dash | NumSep::Slash | NumSep::Dot => 1,
            NumSep::YearCjk | NumSep::MonthCjk => 3,
        }
    }
}

#[inline]
fn first_sep_at(bytes: &[u8], pos: usize) -> Option<NumSep> {
    match *bytes.get(pos)? {
        b'-' => Some(NumSep::Dash),
        b'/' => Some(NumSep::Slash),
        b'.' => Some(NumSep::Dot),
        // '年' in UTF-8: [0xE5, 0xB9, 0xB4]
        0xE5 if bytes.get(pos..pos + 3) == Some(&[0xE5, 0xB9, 0xB4]) => Some(NumSep::YearCjk),
        _ => None,
    }
}

#[inline]
fn second_sep_at(bytes: &[u8], pos: usize) -> Option<NumSep> {
    match *bytes.get(pos)? {
        b'-' => Some(NumSep::Dash),
        b'/' => Some(NumSep::Slash),
        b'.' => Some(NumSep::Dot),
        // '月' in UTF-8: [0xE6, 0x9C, 0x88]
        0xE6 if bytes.get(pos..pos + 3) == Some(&[0xE6, 0x9C, 0x88]) => Some(NumSep::MonthCjk),
        _ => None,
    }
}

struct NumericDateMatch<'a> {
    before: &'a str,
    first: &'a str,
    sep1: Option<NumSep>,
    second: Option<&'a str>,
    sep2: Option<NumSep>,
    third: Option<&'a str>,
    after: &'a str,
}

/// Scans `s` for the first numeric date sequence of the form
/// `d{1,4}(?:[-/.年]d{1,2})?(?:[-/.月]d{1,4})?` not preceded by a word byte and not followed by
/// an ASCII digit, using greedy longest-field matching.
fn find_numeric_date(s: &str) -> Option<NumericDateMatch<'_>> {
    let bytes = s.as_bytes();
    for pos in 0..bytes.len() {
        if !bytes[pos].is_ascii_digit() {
            continue;
        }
        if pos > 0 && is_word_byte(bytes[pos - 1]) {
            continue;
        }
        let max_d1 = count_digits(bytes, pos, 4);
        for d1 in (1..=max_d1).rev() {
            let p1 = pos + d1;
            if let Some(s1) = first_sep_at(bytes, p1) {
                let p2 = p1 + s1.len();
                let max_d2 = count_digits(bytes, p2, 2);
                for d2 in (1..=max_d2).rev() {
                    let p3 = p2 + d2;
                    if let Some(s2) = second_sep_at(bytes, p3) {
                        let p4 = p3 + s2.len();
                        let max_d3 = count_digits(bytes, p4, 4);
                        for d3 in (1..=max_d3).rev() {
                            let end = p4 + d3;
                            if end == bytes.len() || !bytes[end].is_ascii_digit() {
                                return Some(NumericDateMatch {
                                    before: &s[..pos],
                                    first: &s[pos..p1],
                                    sep1: Some(s1),
                                    second: Some(&s[p2..p3]),
                                    sep2: Some(s2),
                                    third: Some(&s[p4..end]),
                                    after: &s[end..],
                                });
                            }
                        }
                    }
                    if p3 == bytes.len() || !bytes[p3].is_ascii_digit() {
                        return Some(NumericDateMatch {
                            before: &s[..pos],
                            first: &s[pos..p1],
                            sep1: Some(s1),
                            second: Some(&s[p2..p3]),
                            sep2: None,
                            third: None,
                            after: &s[p3..],
                        });
                    }
                }
            }
            if let Some(s2) = second_sep_at(bytes, p1) {
                let p4 = p1 + s2.len();
                let max_d3 = count_digits(bytes, p4, 4);
                for d3 in (1..=max_d3).rev() {
                    let end = p4 + d3;
                    if end == bytes.len() || !bytes[end].is_ascii_digit() {
                        return Some(NumericDateMatch {
                            before: &s[..pos],
                            first: &s[pos..p1],
                            sep1: None,
                            second: None,
                            sep2: Some(s2),
                            third: Some(&s[p4..end]),
                            after: &s[end..],
                        });
                    }
                }
            }
            if p1 == bytes.len() || !bytes[p1].is_ascii_digit() {
                return Some(NumericDateMatch {
                    before: &s[..pos],
                    first: &s[pos..p1],
                    sep1: None,
                    second: None,
                    sep2: None,
                    third: None,
                    after: &s[p1..],
                });
            }
        }
    }
    None
}

/// Returns candidate digit-start offsets after an optional approximate prefix (`circa `,
/// `around `, `about `, `c.`, `c `, `c`, or empty) at `pos`, stored on the stack.
#[inline]
fn circa_digit_starts(bytes: &[u8], pos: usize) -> ([usize; 4], usize) {
    let mut buf = [0usize; 4];
    let mut len = 0usize;
    if starts_with_ascii_ci(bytes, pos, b"circa ") {
        buf[len] = pos + 6;
        len += 1;
    } else if starts_with_ascii_ci(bytes, pos, b"around ") {
        buf[len] = pos + 7;
        len += 1;
    } else if starts_with_ascii_ci(bytes, pos, b"about ") {
        buf[len] = pos + 6;
        len += 1;
    }
    if bytes.get(pos).is_some_and(|b| b.to_ascii_lowercase() == b'c') {
        let mut p = pos + 1;
        if bytes.get(p) == Some(&b'.') {
            p += 1;
        }
        if bytes.get(p) == Some(&b' ') {
            buf[len] = p + 1;
            len += 1;
        }
        buf[len] = p;
        len += 1;
    }
    buf[len] = pos;
    len += 1;
    (buf, len)
}

/// Finds the greediest era suffix (`BC`/`BCE`/`CE`/`AD`, with optional single spaces and periods)
/// starting at `pos` that ends on a word boundary.
fn find_era_suffix_boundary(bytes: &[u8], pos: usize) -> Option<usize> {
    let has_lead_sp = bytes.get(pos) == Some(&b' ');
    let sp_range = if has_lead_sp { [1usize, 0] } else { [0, 0] };
    let sp_count = if has_lead_sp { 2 } else { 1 };

    for &sp in &sp_range[..sp_count] {
        let p = pos + sp;
        if p >= bytes.len() {
            continue;
        }
        let c0 = bytes[p].to_ascii_lowercase();
        if c0 == b'b' {
            let dot1 = bytes.get(p + 1) == Some(&b'.');
            let pb_list = if dot1 { [p + 2, p + 1] } else { [p + 1, 0] };
            let pb_cnt = if dot1 { 2 } else { 1 };
            for &pb in &pb_list[..pb_cnt] {
                let sp2_flag = bytes.get(pb) == Some(&b' ');
                let sp2_list = if sp2_flag { [1usize, 0] } else { [0, 0] };
                let sp2_cnt = if sp2_flag { 2 } else { 1 };
                for &sp2 in &sp2_list[..sp2_cnt] {
                    let pc = pb + sp2;
                    if bytes.get(pc).is_some_and(|b| b.to_ascii_lowercase() == b'c') {
                        let dot2 = bytes.get(pc + 1) == Some(&b'.');
                        let pce_list = if dot2 { [pc + 2, pc + 1] } else { [pc + 1, 0] };
                        let pce_cnt = if dot2 { 2 } else { 1 };
                        for &pce in &pce_list[..pce_cnt] {
                            let sp3_flag = bytes.get(pce) == Some(&b' ');
                            let sp3_list = if sp3_flag { [1usize, 0] } else { [0, 0] };
                            let sp3_cnt = if sp3_flag { 2 } else { 1 };
                            for &sp3 in &sp3_list[..sp3_cnt] {
                                let pe = pce + sp3;
                                if bytes.get(pe).is_some_and(|b| b.to_ascii_lowercase() == b'e') {
                                    if bytes.get(pe + 1) == Some(&b'.')
                                        && is_word_boundary(bytes, pe + 2)
                                    {
                                        return Some(pe + 2);
                                    }
                                    if is_word_boundary(bytes, pe + 1) {
                                        return Some(pe + 1);
                                    }
                                }
                            }
                            if is_word_boundary(bytes, pce) {
                                return Some(pce);
                            }
                        }
                    }
                }
            }
        } else if c0 == b'c' || c0 == b'a' {
            let expected = if c0 == b'c' { b'e' } else { b'd' };
            let dot1 = bytes.get(p + 1) == Some(&b'.');
            let pf_list = if dot1 { [p + 2, p + 1] } else { [p + 1, 0] };
            let pf_cnt = if dot1 { 2 } else { 1 };
            for &pf in &pf_list[..pf_cnt] {
                let sp2_flag = bytes.get(pf) == Some(&b' ');
                let sp2_list = if sp2_flag { [1usize, 0] } else { [0, 0] };
                let sp2_cnt = if sp2_flag { 2 } else { 1 };
                for &sp2 in &sp2_list[..sp2_cnt] {
                    let ps = pf + sp2;
                    if bytes
                        .get(ps)
                        .is_some_and(|b| b.to_ascii_lowercase() == expected)
                    {
                        if bytes.get(ps + 1) == Some(&b'.') && is_word_boundary(bytes, ps + 2) {
                            return Some(ps + 2);
                        }
                        if is_word_boundary(bytes, ps + 1) {
                            return Some(ps + 1);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Finds the first year token in `s`: either an optional approximate prefix + 1..=4 digits +
/// era suffix, or a standalone 3..=4 digit number, both bounded by word boundaries.
fn find_year_token(s: &str) -> Option<(&str, &str, &str)> {
    let bytes = s.as_bytes();
    for pos in 0..bytes.len() {
        let b = bytes[pos];
        if !is_word_byte(b) {
            continue;
        }
        if pos > 0 && is_word_byte(bytes[pos - 1]) {
            continue;
        }

        // Branch 1: optional approximate prefix + 1..=4 digits + era suffix + word boundary.
        let can_start_circa = matches!(b, b'0'..=b'9' | b'c' | b'C' | b'a' | b'A');
        if can_start_circa {
            let (starts, count) = circa_digit_starts(bytes, pos);
            for &d_start in &starts[..count] {
                let max_d = count_digits(bytes, d_start, 4);
                for d in (1..=max_d).rev() {
                    if let Some(end) = find_era_suffix_boundary(bytes, d_start + d) {
                        return Some((&s[..pos], &s[pos..end], &s[end..]));
                    }
                }
            }
        }

        // Branch 2: standalone 3..=4 digit year + word boundary.
        if b.is_ascii_digit() {
            let max_d = count_digits(bytes, pos, 4);
            if max_d >= 3 {
                for d in (3..=max_d).rev() {
                    let end = pos + d;
                    if is_word_boundary(bytes, end) {
                        return Some((&s[..pos], &s[pos..end], &s[end..]));
                    }
                }
            }
        }
    }
    None
}

/// Finds the rightmost English 3-letter month prefix in `s` not preceded by an alphabetic char.
fn find_last_month(s: &str) -> Option<(&str, u32, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() < 3 {
        return None;
    }
    for idx in (0..=bytes.len() - 3).rev() {
        let b0 = bytes[idx];
        let b1 = bytes[idx + 1];
        let b2 = bytes[idx + 2];
        if !b0.is_ascii_alphabetic() || !b1.is_ascii_alphabetic() || !b2.is_ascii_alphabetic() {
            continue;
        }
        let Some(month_idx) = lookup_month_prefix(b0, b1, b2) else {
            continue;
        };
        let (boundary_ok, before_end) = if idx == 0 {
            (true, 0)
        } else if bytes[idx - 1] < 0x80 {
            (!bytes[idx - 1].is_ascii_alphabetic(), idx - 1)
        } else {
            let prev_ch = s[..idx].chars().next_back().unwrap();
            (!prev_ch.is_alphabetic(), idx - prev_ch.len_utf8())
        };
        if !boundary_ok {
            continue;
        }
        let mut rest_end = idx + 3;
        while rest_end < bytes.len() && bytes[rest_end] != b' ' {
            rest_end += 1;
        }
        let after = if rest_end < bytes.len() && bytes[rest_end] == b' ' {
            &s[rest_end + 1..]
        } else {
            ""
        };
        return Some((&s[..before_end], month_idx, after));
    }
    None
}

/// Finds the first 1..=2 digit day token (with optional English ordinal suffix `st`/`nd`/`rd`/`th`)
/// bounded by word boundaries.
fn find_day_token(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        if i > 0 && is_word_byte(bytes[i - 1]) {
            continue;
        }
        let max_d = count_digits(bytes, i, 2);
        for d in (1..=max_d).rev() {
            let p = i + d;
            if p + 2 <= bytes.len() {
                let s0 = bytes[p].to_ascii_lowercase();
                let s1 = bytes[p + 1].to_ascii_lowercase();
                if matches!((s0, s1), (b's', b't') | (b'n', b'd') | (b'r', b'd') | (b't', b'h'))
                    && is_word_boundary(bytes, p + 2)
                {
                    return Some(parse_ascii_u32(&bytes[i..p]));
                }
            }
            if is_word_boundary(bytes, p) {
                return Some(parse_ascii_u32(&bytes[i..p]));
            }
        }
    }
    None
}

fn str_to_date_raw<'a>(normalized: &'a str, current_year: i32) -> RawDate<'a> {
    let mut date = RawDate::default();
    if normalized.is_empty() {
        return date;
    }

    let mut spans: Option<TextSpans<'a>> = None;
    let mut slash_year_num: Option<i32> = None;

    if let Some(m) = find_numeric_date(normalized) {
        let sep_ok = m.sep2.is_none()
            || m.sep1.is_none()
            || m.sep1 == m.sep2
            || (m.sep1 == Some(NumSep::YearCjk) && m.sep2 == Some(NumSep::MonthCjk));
        let span_ok =
            (m.second.is_some() && m.third.is_some()) || (m.before.is_empty() && m.after.is_empty());
        if sep_ok && span_ok {
            let (year_tok, month_tok, day_tok) = if m.first.len() == 3
                || m.first.len() == 4
                || m.sep1 == Some(NumSep::YearCjk)
            {
                (Some(m.first), m.second, m.third)
            } else if m.second.is_none() && m.third.is_some() {
                (m.third, Some(m.first), None)
            } else {
                (m.third, Some(m.first), m.second)
            };

            let long_year = year_tok.is_some_and(|y| y.len() > 2);
            let mut y = year_tok.map(|s| parse_ascii_u32(s.as_bytes()) as i32);
            let mut d = day_tok.map(|s| parse_ascii_u32(s.as_bytes()));
            let mut mo = month_tok.map(|s| parse_ascii_u32(s.as_bytes()));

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
                    y = Some(complete_year(yv, current_year));
                }
                if let Some(yv) = y {
                    slash_year_num = Some(yv);
                    date.year = ParsedYear::Numeric(yv);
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
                spans = Some(TextSpans::from_two(m.before, m.after));
            }
        }
    }

    let mut spans = spans.unwrap_or_else(|| TextSpans::from_one(normalized));

    if slash_year_num.is_none_or(|y| y == 0) {
        for i in 0..spans.len {
            if let Some((before, yr, after)) = find_year_token(spans.items[i]) {
                date.year = ParsedYear::Text(yr);
                spans.replace_with_pair(i, before, after);
                break;
            }
        }
    }

    if date.month.is_none() {
        for i in 0..spans.len {
            if let Some((before, mi, after)) = find_last_month(spans.items[i]) {
                date.month = Some(mi);
                spans.replace_with_pair(i, before, after);
                break;
            }
        }
    }

    if date.day.is_none_or(|d| d == 0) {
        for &span in spans.as_slice() {
            if let Some(dv) = find_day_token(span)
                && dv <= 31
            {
                date.day = Some(dv);
                break;
            }
        }
    }

    date
}

/// The full year that a year of two digits means: up to the current year it is in this century,
/// otherwise in the last one (`26` is 2026 and `94` is 1994).
pub fn complete_year(two_digits: i32, current_year: i32) -> i32 {
    let this_year = current_year.rem_euclid(100);
    let century = current_year - this_year;
    if two_digits <= this_year {
        century + two_digits
    } else {
        century - 100 + two_digits
    }
}

/// Extracts year (as string), 0-indexed month (`0..=11`), and day from a free-form English date
/// string. Two-digit years are resolved relative to `current_year`.
pub fn str_to_date(input: &str, current_year: i32) -> DateParts {
    let normalized = collapse_ws(input);
    str_to_date_raw(&normalized, current_year).into_date_parts()
}

// ----------------------------------------------------------------- EDTF subset & era notation

/// Replaces en-dash, em-dash, and minus sign with ASCII `'-'` and collapses consecutive dashes,
/// borrowing `s` when no normalization is needed.
fn collapse_dashes(s: &str) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    let mut needs_work = false;
    let mut prev_dash = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' {
            if prev_dash {
                needs_work = true;
                break;
            }
            prev_dash = true;
            i += 1;
        } else if b == 0xE2
            && i + 2 < bytes.len()
            && ((bytes[i + 1] == 0x80 && (bytes[i + 2] == 0x93 || bytes[i + 2] == 0x94))
                || (bytes[i + 1] == 0x88 && bytes[i + 2] == 0x92))
        {
            needs_work = true;
            break;
        } else {
            prev_dash = false;
            i += 1;
        }
    }
    if !needs_work {
        return Cow::Borrowed(s);
    }

    let mut out = String::with_capacity(s.len());
    let mut prev = false;
    for c in s.chars() {
        match c {
            '–' | '—' | '−' | '-' => {
                if !prev {
                    out.push('-');
                    prev = true;
                }
            }
            other => {
                prev = false;
                out.push(other);
            }
        }
    }
    Cow::Owned(out)
}

/// Strips a leading approximate qualifier (`~`, `circa `, `about `, `around `, `ca.`, `ca `,
/// `ca`, `c.`) plus any following whitespace.
fn strip_approximate_prefix(s: &str) -> (&str, bool) {
    let bytes = s.as_bytes();
    let prefix_len = match bytes.first().copied() {
        Some(b'~') => 1,
        Some(b'c' | b'C') => {
            if starts_with_ascii_ci(bytes, 0, b"circa ") {
                6
            } else if starts_with_ascii_ci(bytes, 0, b"ca.") {
                3 + usize::from(bytes.get(3) == Some(&b' '))
            } else if starts_with_ascii_ci(bytes, 0, b"ca ") {
                3
            } else if bytes.len() == 2 && starts_with_ascii_ci(bytes, 0, b"ca") {
                2
            } else if starts_with_ascii_ci(bytes, 0, b"c.") {
                2 + usize::from(bytes.get(2) == Some(&b' '))
            } else {
                0
            }
        }
        Some(b'a' | b'A') => {
            if starts_with_ascii_ci(bytes, 0, b"about ") {
                6
            } else if starts_with_ascii_ci(bytes, 0, b"around ") {
                7
            } else {
                0
            }
        }
        _ => 0,
    };
    if prefix_len == 0 {
        return (s, false);
    }
    (s[prefix_len..].trim_start_matches(is_ws), true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    Bce,
    Ce,
}

#[inline]
fn skip_one_dot_and_ws(rest: &str, mut off: usize) -> usize {
    let bytes = rest.as_bytes();
    if bytes.get(off) == Some(&b'.') {
        off += 1;
    }
    if off < bytes.len() {
        let b = bytes[off];
        if b < 0x80 {
            if is_ascii_ws(b) {
                off += 1;
            }
        } else if let Some(ch) = rest[off..].chars().next()
            && is_ws(ch)
        {
            off += ch.len_utf8();
        }
    }
    off
}

#[inline]
fn skip_ws_from(s: &str, mut pos: usize) -> usize {
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 {
            if is_ascii_ws(b) {
                pos += 1;
            } else {
                break;
            }
        } else if let Some(ch) = s[pos..].chars().next()
            && is_ws(ch)
        {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}

/// Parses an era marker (`B.C.`, `B.C.E.`, `C.E.`, `A.D.`, with optional dots and single
/// spaces) starting at byte offset `pos`.
fn parse_era_marker_at(s: &str, pos: usize) -> Option<(usize, Era)> {
    let rest = s.get(pos..)?;
    let bytes = rest.as_bytes();
    let c0 = bytes.first()?.to_ascii_lowercase();
    if c0 == b'b' {
        let p = skip_one_dot_and_ws(rest, 1);
        if bytes.get(p).map(u8::to_ascii_lowercase) != Some(b'c') {
            return None;
        }
        let mut p_c = p + 1;
        if bytes.get(p_c) == Some(&b'.') {
            p_c += 1;
        }
        let mut p_sp = p_c;
        if p_sp < bytes.len() {
            let b = bytes[p_sp];
            if b < 0x80 {
                if is_ascii_ws(b) {
                    p_sp += 1;
                }
            } else if let Some(ch) = rest[p_sp..].chars().next()
                && is_ws(ch)
            {
                p_sp += ch.len_utf8();
            }
        }
        if bytes.get(p_sp).map(u8::to_ascii_lowercase) == Some(b'e') {
            let mut pe = p_sp + 1;
            if bytes.get(pe) == Some(&b'.') {
                pe += 1;
            }
            return Some((pos + pe, Era::Bce));
        }
        return Some((pos + p_c, Era::Bce));
    }

    if c0 == b'c' || c0 == b'a' {
        let expected = if c0 == b'c' { b'e' } else { b'd' };
        let p = skip_one_dot_and_ws(rest, 1);
        if bytes.get(p).map(u8::to_ascii_lowercase) != Some(expected) {
            return None;
        }
        let mut pe = p + 1;
        if bytes.get(pe) == Some(&b'.') {
            pe += 1;
        }
        return Some((pos + pe, Era::Ce));
    }

    None
}

/// Parses an era-qualified year or year range (e.g. `429 CE`, `AD 429`, `1000-900 BCE`) directly
/// into `(begin_signed_year, optional_end_signed_year)` without intermediate string formatting.
fn parse_era_year_or_range(s: &str) -> Option<(i32, Option<i32>)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !matches!(first, b'0'..=b'9' | b'a' | b'A' | b'c' | b'C') {
        return None;
    }

    let mut pos = 0;
    let mut prefix: Option<Era> = None;
    if let Some((end, kind)) = parse_era_marker_at(s, 0)
        && kind == Era::Ce
    {
        prefix = Some(kind);
        pos = skip_ws_from(s, end);
    }

    let d1 = count_digits(bytes, pos, 4);
    if d1 == 0 {
        return None;
    }
    let begin_digits = &bytes[pos..pos + d1];
    pos += d1;

    let ws_after_d1 = skip_ws_from(s, pos);
    let mut begin_marker0: Option<Era> = None;
    if let Some((end, kind)) = parse_era_marker_at(s, ws_after_d1) {
        begin_marker0 = Some(kind);
        pos = end;
    }

    if prefix.is_some() && begin_marker0.is_some() {
        return None;
    }
    let begin_marker = prefix.or(begin_marker0);

    let to_signed = |val: u32, era: Era| -> i32 {
        let y = val as i32;
        if era == Era::Bce { -y } else { y }
    };

    if pos == bytes.len() {
        let bm = begin_marker?;
        let begin_val = parse_ascii_u32(begin_digits);
        if begin_val == 0 {
            return None;
        }
        return Some((to_signed(begin_val, bm), None));
    }

    let p_dash = skip_ws_from(s, pos);
    if bytes.get(p_dash) != Some(&b'-') {
        return None;
    }
    let p_end_year = skip_ws_from(s, p_dash + 1);
    let d2 = count_digits(bytes, p_end_year, 4);
    if d2 == 0 {
        return None;
    }
    let end_digits = &bytes[p_end_year..p_end_year + d2];
    let p_end_marker = skip_ws_from(s, p_end_year + d2);
    let (end_pos, end_marker) = if p_end_marker == bytes.len() {
        (p_end_marker, None)
    } else {
        let (end, kind) = parse_era_marker_at(s, p_end_marker)?;
        (end, Some(kind))
    };

    if end_pos != bytes.len() {
        return None;
    }
    let bm = begin_marker.or(end_marker)?;
    let em = end_marker.or(begin_marker)?;
    let begin_val = parse_ascii_u32(begin_digits);
    let end_val = parse_ascii_u32(end_digits);
    if begin_val == 0 || end_val == 0 {
        return None;
    }
    Some((to_signed(begin_val, bm), Some(to_signed(end_val, em))))
}

#[inline]
/// Days of `month` (`1..=12`).
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Checks whether a failed-EDTF string still carries explicit negative-year or era notation
/// (e.g. `-500/-750`, `500-750 BCE`) and should therefore not fall back to free-form parsing.
fn has_era_notation(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'-'
            && (i == 0 || bytes[i - 1] == b'/')
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            return true;
        }
    }

    let mut has_marker = false;
    for (idx, _) in s.char_indices() {
        let b = bytes[idx].to_ascii_lowercase();
        if !matches!(b, b'b' | b'c' | b'a') {
            continue;
        }
        if let Some((end, kind)) = parse_era_marker_at(s, idx) {
            if idx > 0 {
                let mut before = idx;
                while before > 0 {
                    let prev_char = s[..before].chars().next_back().unwrap();
                    if is_ws(prev_char) {
                        before -= prev_char.len_utf8();
                    } else {
                        if prev_char.is_ascii_digit() {
                            has_marker = true;
                        }
                        break;
                    }
                }
            }
            if !has_marker && kind == Era::Ce {
                let after = skip_ws_from(s, end);
                if bytes.get(after).is_some_and(u8::is_ascii_digit) {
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

    // Verify all characters outside era markers belong to the EDTF character set.
    let mut i = 0;
    while i < bytes.len() {
        if let Some((end, _)) = parse_era_marker_at(s, i) {
            i = end;
            continue;
        }
        let b = bytes[i];
        if b < 0x80 {
            let ok = b.is_ascii_digit()
                || matches!(
                    b,
                    b'-' | b'T'
                        | b't'
                        | b':'
                        | b'+'
                        | b'Z'
                        | b'z'
                        | b'~'
                        | b'?'
                        | b'%'
                        | b'/'
                        | b'.'
                )
                || is_ascii_ws(b);
            if !ok {
                return false;
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next().unwrap();
            if !is_ws(ch) {
                return false;
            }
            i += ch.len_utf8();
        }
    }
    true
}

/// Parses a single EDTF endpoint (`[-]YYYY[-MM[-DD]][~|?|%]`, allowing 1..=3 digit negative years).
fn parse_edtf_endpoint(part: &str) -> Option<(i32, Option<u32>, Option<u32>)> {
    let bytes = part.as_bytes();
    let (neg, rest) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(_) => (false, bytes),
        None => return None,
    };

    let year_digits = if neg {
        let d = count_digits(rest, 0, 4);
        if d == 0 {
            return None;
        }
        if d < 4 && rest.get(d).is_some_and(|&b| !matches!(b, b'-' | b'~' | b'?' | b'%')) {
            return None;
        }
        d
    } else {
        if rest.len() < 4 || !rest[..4].iter().all(u8::is_ascii_digit) {
            return None;
        }
        4
    };

    let mut year = parse_ascii_u32(&rest[..year_digits]) as i32;
    if neg {
        year = -year;
    }

    let mut tail = &rest[year_digits..];
    if let Some(&last) = tail.last()
        && matches!(last, b'~' | b'?' | b'%')
    {
        tail = &tail[..tail.len() - 1];
    }

    match tail.len() {
        0 => Some((year, None, None)),
        3 => {
            if tail[0] != b'-' || !tail[1].is_ascii_digit() || !tail[2].is_ascii_digit() {
                return None;
            }
            let m = parse_ascii_u32(&tail[1..3]);
            if !(1..=12).contains(&m) {
                return None;
            }
            Some((year, Some(m - 1), None))
        }
        6 => {
            if tail[0] != b'-'
                || tail[3] != b'-'
                || !tail[1].is_ascii_digit()
                || !tail[2].is_ascii_digit()
                || !tail[4].is_ascii_digit()
                || !tail[5].is_ascii_digit()
            {
                return None;
            }
            let m = parse_ascii_u32(&tail[1..3]);
            if !(1..=12).contains(&m) {
                return None;
            }
            let d = parse_ascii_u32(&tail[4..6]);
            if d < 1 || d > days_in_month(year, m) {
                return None;
            }
            Some((year, Some(m - 1), Some(d)))
        }
        _ => None,
    }
}

#[inline]
fn edtf_sort_key(year: i32, month: Option<u32>, day: Option<u32>) -> i64 {
    i64::from(year) * 10_000
        + month.map_or(0, |m| i64::from(m + 1) * 100)
        + i64::from(day.unwrap_or(0))
}

fn parse_edtf_from_stripped(after_circa: &str) -> Option<(i32, Option<u32>, Option<u32>)> {
    if let Some((begin_y, end_y)) = parse_era_year_or_range(after_circa) {
        if let Some(ey) = end_y
            && ey <= begin_y
        {
            return None;
        }
        return Some((begin_y, None, None));
    }

    let bytes = after_circa.as_bytes();
    let first = *bytes.first()?;
    if first != b'-' && !first.is_ascii_digit() {
        return None;
    }
    if contains_any_ws(after_circa) {
        return None;
    }

    // Year-range shorthand: `YYYY-YY` (with YY > 12) or `YYYY-YYYY` where end > begin.
    if (bytes.len() == 7 || bytes.len() == 9)
        && bytes[4] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..].iter().all(u8::is_ascii_digit)
    {
        let begin = parse_ascii_u32(&bytes[..4]) as i32;
        let mut end = parse_ascii_u32(&bytes[5..]) as i32;
        if bytes.len() == 7 {
            end = if end > 12 { (begin / 100) * 100 + end } else { 0 };
        }
        if end > begin {
            return Some((begin, None, None));
        }
    }

    let (begin_str, end_str) = match after_circa.split_once('/') {
        Some((left, right)) => {
            if right.contains('/') {
                return None;
            }
            (left, Some(right))
        }
        None => (after_circa, None),
    };

    let (by, bm, bd) = parse_edtf_endpoint(begin_str)?;
    if let Some(es) = end_str {
        let (ey, em, ed) = parse_edtf_endpoint(es)?;
        if edtf_sort_key(ey, em, ed) <= edtf_sort_key(by, bm, bd) {
            return None;
        }
    }
    Some((by, bm, bd))
}

/// Parses the beginning of an EDTF date or interval, returning `None` if `input` is outside
/// the supported EDTF subset.
pub fn parse_edtf_begin(input: &str) -> Option<DateParts> {
    let normalized = collapse_dashes(input.trim());
    let (after_circa, _) = strip_approximate_prefix(&normalized);
    let (year, month, day) = parse_edtf_from_stripped(after_circa)?;
    Some(DateParts {
        year: Some(year.to_string()),
        month,
        day,
    })
}

#[inline]
fn write_two_digits(dst: &mut [u8], val: u32) {
    dst[0] = b'0' + (val / 10) as u8;
    dst[1] = b'0' + (val % 10) as u8;
}

#[inline]
fn format_multipart(year: ParsedYear<'_>, month: Option<u32>, day: Option<u32>, input: &str) -> String {
    let mut prefix = *b"0000-00-00 ";
    match year {
        ParsedYear::Numeric(y) if (1..=9999).contains(&y) => {
            let y = y as u32;
            prefix[0] = b'0' + (y / 1000) as u8;
            prefix[1] = b'0' + ((y / 100) % 10) as u8;
            prefix[2] = b'0' + ((y / 10) % 10) as u8;
            prefix[3] = b'0' + (y % 10) as u8;
        }
        ParsedYear::Text(s)
            if (1..=4).contains(&s.len())
                && s != "0"
                && s.as_bytes().iter().all(u8::is_ascii_digit) =>
        {
            let b = s.as_bytes();
            let offset = 4 - b.len();
            prefix[offset..4].copy_from_slice(b);
        }
        _ => {}
    }
    if let Some(m) = month {
        write_two_digits(&mut prefix[5..7], m + 1);
    }
    if let Some(d) = day
        && d != 0
    {
        write_two_digits(&mut prefix[8..10], d);
    }

    let mut out = String::with_capacity(prefix.len() + input.len());
    // SAFETY: `prefix` contains only ASCII digits, '-', and ' '.
    out.push_str(std::str::from_utf8(&prefix).unwrap());
    out.push_str(input);
    out
}

/// Formats `input` into the `"YYYY-MM-DD <original text>"` SQLite multipart representation,
/// using `00` for missing month/day, `0000` when no usable positive year exists, and `""` for
/// empty input.
pub fn str_to_multipart(input: &str, current_year: i32) -> String {
    if input.is_empty() {
        return String::new();
    }

    let dash_norm = collapse_dashes(input.trim());
    let (stripped, _) = strip_approximate_prefix(&dash_norm);

    if let Some((y, m, d)) = parse_edtf_from_stripped(stripped) {
        return format_multipart(ParsedYear::Numeric(y), m, d, input);
    }

    if has_era_notation(stripped) {
        return format_multipart(ParsedYear::None, None, None, input);
    }

    let ws_norm = collapse_ws(input);
    let raw = str_to_date_raw(&ws_norm, current_year);
    format_multipart(raw.year, raw.month, raw.day, input)
}

/// What is stored for a date, as numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarDate {
    /// `1..=9999`
    pub year: i32,
    /// `1..=12`
    pub month: Option<u32>,
    /// `1..=31`; the month can have fewer days, as in `Feb 30, 2023`.
    pub day: Option<u32>,
}

/// The date that [`str_to_multipart`] finds in `input`. `None` without a year.
pub fn calendar_date(input: &str, current_year: i32) -> Option<CalendarDate> {
    let stored = str_to_multipart(input, current_year);
    let number = |range: std::ops::Range<usize>| stored.get(range)?.parse().ok().filter(|n| *n != 0);
    Some(CalendarDate {
        year: number(0..4)? as i32,
        month: number(5..7),
        day: number(8..10),
    })
}

/// The other way to read a date such as `03/04/2024`, which [`calendar_date`] reads month first.
/// `None` when the numbers can be read in one way only.
pub fn day_first_date(input: &str, current_year: i32) -> Option<CalendarDate> {
    let text = collapse_ws(input);
    let m = find_numeric_date(&text)?;
    let small = |s: &str| (s.len() <= 2).then(|| parse_ascii_u32(s.as_bytes())).filter(|n| (1..=12).contains(n));
    let (first, second) = (small(m.first)?, small(m.second?)?);
    m.third?;
    let read = calendar_date(input, current_year)?;
    (first != second && read.month == Some(first) && read.day == Some(second)).then_some(CalendarDate {
        month: Some(second),
        day: Some(first),
        ..read
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn current_utc_year() -> i32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    utc_year(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    )
}

/// The year at `secs` seconds after 1970-01-01.
pub fn utc_year(secs: i64) -> i32 {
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

// ----------------------------------------------------------------- Multipart prefix helpers

fn is_sql_time_only(tail: &str) -> bool {
    let b = tail.as_bytes();
    if b.len() < 5
        || !b[0].is_ascii_digit()
        || !b[1].is_ascii_digit()
        || b[2] != b':'
        || !b[3].is_ascii_digit()
        || !b[4].is_ascii_digit()
    {
        return false;
    }
    let mut p = 5;
    if p < b.len() && b[p] == b':' {
        if p + 2 >= b.len() || !b[p + 1].is_ascii_digit() || !b[p + 2].is_ascii_digit() {
            return false;
        }
        p += 3;
    }
    if p < b.len() && b[p] == b'.' {
        p += 1;
        let start = p;
        while p < b.len() && b[p].is_ascii_digit() {
            p += 1;
        }
        if p == start {
            return false;
        }
    }
    if p == b.len() {
        return true;
    }
    match b[p] {
        b'Z' | b'z' => p + 1 == b.len(),
        b'+' | b'-' => {
            let rest = &b[p + 1..];
            (rest.len() == 2 && rest.iter().all(u8::is_ascii_digit))
                || (rest.len() == 4 && rest.iter().all(u8::is_ascii_digit))
                || (rest.len() == 5
                    && rest[0..2].iter().all(u8::is_ascii_digit)
                    && rest[2] == b':'
                    && rest[3..5].iter().all(u8::is_ascii_digit))
        }
        _ => false,
    }
}

fn is_range_connector_tail(tail: &str) -> bool {
    let t = tail.trim_start_matches(is_ws);
    t.starts_with('-')
        || t.starts_with('\u{2013}')
        || t.starts_with('\u{2014}')
        || t.starts_with('/')
        || (t.len() >= 3 && t.as_bytes()[..3].eq_ignore_ascii_case(b"to "))
        || (t.len() >= 8 && t.as_bytes()[..8].eq_ignore_ascii_case(b"through "))
        || (t.len() >= 6 && t.as_bytes()[..6].eq_ignore_ascii_case(b"until "))
}

/// True when `v` carries Zotero's `"YYYY-MM-DD <original text>"` sortable prefix.
/// Plain SQL timestamps (`"2020-05-04 10:00:00"`) and user ranges (`"2020-05-04 - 2020-05-06"`)
/// are not multipart dates.
pub fn is_multipart_date(v: &str) -> bool {
    let b = v.as_bytes();
    if !(b.len() > 11
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b' ')
    {
        return false;
    }
    if &b[0..4] == b"0000" || &b[5..7] == b"00" || &b[8..10] == b"00" {
        return true;
    }
    let tail = &v[11..];
    !is_sql_time_only(tail) && !is_range_connector_tail(tail)
}

/// Strips Zotero's `"YYYY-MM-DD "` multipart prefix when present, leaving plain text untouched.
pub fn multipart_to_str(v: &str) -> &str {
    if is_multipart_date(v) { &v[11..] } else { v }
}

/// Strips a leading Zotero `"YYYY-MM-DD "` multipart prefix only when the prefix is verified:
/// either it carries Zotero's zeroed sortable components (`0000` year, `00` month, or `00` day),
/// or re-encoding the remainder reproduces the prefix (allowing DMY/MDY day-month swap).
/// Safe for display strings such as `"2020-05-04 - 2020-05-06"` or `"2020-05-04 (revised)"`.
pub fn strip_verified_multipart_prefix(v: &str) -> &str {
    if !is_multipart_date(v) {
        return v;
    }
    let prefix = &v[..10];
    let tail = &v[11..];
    if &prefix[0..4] == "0000" || &prefix[5..7] == "00" || &prefix[8..10] == "00" {
        return tail;
    }
    let Ok(prefix_year) = prefix[0..4].parse::<i32>() else {
        return v;
    };
    let mp = str_to_multipart(tail, prefix_year);
    if mp.len() >= 10
        && (&mp[..10] == prefix
            || (&mp[..4] == &prefix[..4]
                && &mp[5..7] == &prefix[8..10]
                && &mp[8..10] == &prefix[5..7]))
    {
        tail
    } else {
        v
    }
}

// ----------------------------------------------------------------- Shared CSL-JSON date rules

fn csl_circa_flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => {
            let t = s.trim();
            !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
        }
        _ => false,
    }
}

fn csl_part_i32(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .and_then(|x| i32::try_from(x).ok())
            .or_else(|| {
                n.as_f64()
                    .filter(|f| {
                        f.is_finite()
                            && *f >= f64::from(i32::MIN)
                            && *f <= f64::from(i32::MAX)
                    })
                    .map(|f| f as i32)
            }),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<i32>().ok().or_else(|| {
                    t.parse::<f64>()
                        .ok()
                        .filter(|f| {
                            f.is_finite()
                                && *f >= f64::from(i32::MIN)
                                && *f <= f64::from(i32::MAX)
                        })
                        .map(|f| f as i32)
                })
            }
        }
        _ => None,
    }
}

#[inline]
fn is_valid_calendar_day(year: i32, month: i32, day: i32) -> bool {
    (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month as u32) as i32
}

fn format_csl_date_part(part: &[Value]) -> Option<String> {
    let year = csl_part_i32(part.first()?)?;
    let month = part
        .get(1)
        .and_then(csl_part_i32)
        .filter(|&m| (1..=12).contains(&m));
    let day = month.and_then(|m| {
        part.get(2)
            .and_then(csl_part_i32)
            .filter(|&d| is_valid_calendar_day(year, m, d))
    });

    let ys = if year < 0 {
        format!("-{:04}", year.unsigned_abs())
    } else {
        format!("{year:04}")
    };

    Some(match (month, day) {
        (Some(m), Some(d)) => format!("{ys}-{m:02}-{d:02}"),
        (Some(m), None) => format!("{ys}-{m:02}"),
        _ => ys,
    })
}

/// Converts a CSL-JSON date value (`date-parts`, `raw`, `literal`, or string) into a Zotero/Zinc
/// date field string, preserving date ranges (`start/end`), `circa` (`c. ...`), and negative years.
pub fn csl_date_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim_matches(is_ws).to_owned(),
        Value::Object(obj) => {
            let circa = csl_circa_flag(obj.get("circa"));
            if let Some(Value::Array(dp)) = obj.get("date-parts")
                && let Some(start) = dp
                    .first()
                    .and_then(Value::as_array)
                    .and_then(|p| format_csl_date_part(p))
            {
                let end = dp
                    .get(1)
                    .and_then(Value::as_array)
                    .and_then(|p| format_csl_date_part(p));
                return match (end, circa) {
                    (Some(e), true) => format!("c. {start}/{e}"),
                    (Some(e), false) => format!("{start}/{e}"),
                    (None, true) => format!("c. {start}"),
                    (None, false) => start,
                };
            }

            let raw_or_lit = obj
                .get("raw")
                .filter(|x| !x.is_null())
                .or_else(|| obj.get("literal").filter(|x| !x.is_null()));
            let text = match raw_or_lit {
                Some(Value::String(s)) => s.trim_matches(is_ws).to_owned(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            if text.is_empty() {
                return String::new();
            }
            if circa {
                let (_, has_prefix) = strip_approximate_prefix(&text);
                if !has_prefix && !text.ends_with(['~', '?', '%']) {
                    return format!("c. {text}");
                }
            }
            text
        }
        _ => String::new(),
    }
}

fn strip_edtf_approx_suffix(s: &str) -> (&str, bool) {
    let t = s.trim_matches(is_ws);
    if let Some(rest) = t.strip_suffix(['~', '?', '%']) {
        (rest.trim_end_matches(is_ws), true)
    } else {
        (t, false)
    }
}

fn csl_month_num(tok: &str) -> Option<i32> {
    let t = tok.strip_suffix('.').unwrap_or(tok);
    if t.len() < 3 || !t.is_ascii() {
        return None;
    }
    match t.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn strip_csl_ordinal_suffix(tok: &str) -> &str {
    let b = tok.as_bytes();
    if b.len() > 2
        && b[..b.len() - 2].iter().all(u8::is_ascii_digit)
        && matches!(
            (
                b[b.len() - 2].to_ascii_lowercase(),
                b[b.len() - 1].to_ascii_lowercase()
            ),
            (b's', b't') | (b'n', b'd') | (b'r', b'd') | (b't', b'h')
        )
    {
        &tok[..b.len() - 2]
    } else {
        tok
    }
}

fn parse_csl_day_token(tok: &str) -> Option<i32> {
    let digits = strip_csl_ordinal_suffix(tok);
    if (1..=2).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        let d = digits.parse::<i32>().ok()?;
        if (1..=31).contains(&d) {
            return Some(d);
        }
    }
    None
}

fn parse_csl_year_tokens(tokens: &[&str]) -> Option<i32> {
    match tokens {
        [only] => {
            let (neg, digits) = match only.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, *only),
            };
            if digits.is_empty()
                || digits.len() > 4
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let y = digits.parse::<i32>().ok()?;
            if y == 0 {
                return None;
            }
            Some(if neg { -y } else { y })
        }
        many if many.len() >= 2 => {
            let joined = many.join(" ");
            let (y, end) = parse_era_year_or_range(&joined)?;
            end.is_none().then_some(y)
        }
        _ => None,
    }
}

fn parse_csl_iso_date(s: &str) -> Option<Vec<i32>> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let b = body.as_bytes();
    if b.is_empty() {
        return None;
    }
    let sep = b
        .iter()
        .copied()
        .find(|&c| matches!(c, b'-' | b'/' | b'.'));
    let parts: Vec<&str> = match sep {
        Some(sep_byte) => body.split(sep_byte as char).collect(),
        None => vec![body],
    };
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let y_str = parts[0];
    if y_str.is_empty() || y_str.len() > 4 || !y_str.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Keep 1–2 digit slash/dot forms like "05/03" from being read as years 1–99.
    if !neg && parts.len() >= 2 && sep != Some(b'-') && y_str.len() <= 2 {
        return None;
    }
    let mut year = y_str.parse::<i32>().ok()?;
    if year == 0 {
        return None;
    }
    if neg {
        year = -year;
    }
    let mut out = vec![year];
    if let Some(m_str) = parts.get(1) {
        if m_str.is_empty() || m_str.len() > 2 || !m_str.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let m = m_str.parse::<i32>().ok()?;
        if m == 0 {
            if let Some(d_str) = parts.get(2)
                && (d_str.is_empty()
                    || d_str.len() > 2
                    || !d_str.bytes().all(|c| c.is_ascii_digit())
                    || d_str.parse::<i32>().ok()? != 0)
            {
                return None;
            }
            return Some(out);
        }
        if !(1..=12).contains(&m) {
            return None;
        }
        out.push(m);
        if let Some(d_str) = parts.get(2) {
            if d_str.is_empty() || d_str.len() > 2 || !d_str.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let d = d_str.parse::<i32>().ok()?;
            if d == 0 {
                return Some(out);
            }
            if !is_valid_calendar_day(year, m, d) {
                return None;
            }
            out.push(d);
        }
    }
    Some(out)
}

fn parse_csl_single_date(raw: &str) -> Option<Vec<i32>> {
    let mut s = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.trim_matches(is_ws).chars() {
        if ch == ',' || is_ws(ch) {
            if !s.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                s.push(' ');
                in_ws = false;
            }
            s.push(ch);
        }
    }
    if s.is_empty() {
        return None;
    }

    // 1. ISO timestamp ("YYYY-MM-DDTHH:MM...", "2020-5-4T10:00:00Z") or SQL datetime
    let sb = s.as_bytes();
    if let Some((head, tail)) = s.split_once(['T', 't'])
        && head.contains('-')
        && is_sql_time_only(tail)
        && let Some(parts) = parse_csl_iso_date(head)
    {
        return Some(parts);
    }
    if let Some((head, tail)) = s.split_once(' ')
        && is_sql_time_only(tail)
        && let Some(parts) = parse_csl_iso_date(head)
    {
        return Some(parts);
    }

    // 2. Pure ISO / numeric year-first date ("2020", "2020-02-29", "-0429", "2020/05/03")
    if let Some(parts) = parse_csl_iso_date(&s) {
        return Some(parts);
    }

    // 3. Era-qualified single year ("429 BCE", "429 B.C.E.", "429 CE", "AD 429")
    if let Some((y, None)) = parse_era_year_or_range(&s) {
        return Some(vec![y]);
    }

    // 4. Numeric slash/dot/dash: MM/DD/YYYY, DD/MM/YYYY, or MM/YYYY
    if !s.contains(' ')
        && let Some(sep_byte) = sb.iter().copied().find(|&c| matches!(c, b'/' | b'.' | b'-'))
    {
        let segs: Vec<&str> = s.split(sep_byte as char).collect();
        if segs.len() == 3
            && segs[2].len() == 4
            && segs
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
            && segs[0].len() <= 2
            && segs[1].len() <= 2
        {
            let a = segs[0].parse::<i32>().ok()?;
            let b = segs[1].parse::<i32>().ok()?;
            let y = segs[2].parse::<i32>().ok()?;
            if a > 12 && is_valid_calendar_day(y, b, a) {
                return Some(vec![y, b, a]);
            }
            if is_valid_calendar_day(y, a, b) {
                return Some(vec![y, a, b]);
            }
        } else if segs.len() == 2
            && sep_byte != b'-'
            && (1..=2).contains(&segs[0].len())
            && segs[1].len() == 4
            && segs[0].bytes().all(|c| c.is_ascii_digit())
            && segs[1].bytes().all(|c| c.is_ascii_digit())
        {
            let m = segs[0].parse::<i32>().ok()?;
            let y = segs[1].parse::<i32>().ok()?;
            if (1..=12).contains(&m) {
                return Some(vec![y, m]);
            }
        }
    }

    // 5. English month-name forms, with optional era ("March 5, 2019", "5 Mar 2019",
    //    "May 2019", "January 10, 200 BCE")
    let words: Vec<&str> = s.split(' ').collect();
    if words.len() >= 3 {
        if let (Some(mo), Some(day), Some(yr)) = (
            csl_month_num(words[0]),
            parse_csl_day_token(words[1]),
            parse_csl_year_tokens(&words[2..]),
        ) && is_valid_calendar_day(yr, mo, day)
        {
            return Some(vec![yr, mo, day]);
        }
        if let (Some(day), Some(mo), Some(yr)) = (
            parse_csl_day_token(words[0]),
            csl_month_num(words[1]),
            parse_csl_year_tokens(&words[2..]),
        ) && is_valid_calendar_day(yr, mo, day)
        {
            return Some(vec![yr, mo, day]);
        }
    }
    if words.len() >= 2
        && let (Some(mo), Some(yr)) = (
            csl_month_num(words[0]),
            parse_csl_year_tokens(&words[1..]),
        )
    {
        return Some(vec![yr, mo]);
    }

    None
}

fn parse_csl_endpoint(s: &str) -> Option<(Vec<i32>, bool)> {
    let trimmed = s.trim_matches(is_ws);
    let (after_prefix, pre_circa) = strip_approximate_prefix(trimmed);
    let body = if pre_circa { after_prefix } else { trimmed };
    let (clean, suf_circa) = strip_edtf_approx_suffix(body);
    let parts = parse_csl_single_date(clean)?;
    Some((parts, pre_circa || suf_circa))
}

fn split_csl_range_dash(s: &str) -> Option<(&str, &str)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut split: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < chars.len() {
        if is_ws(chars[i].1) {
            let ws1_start = chars[i].0;
            let mut j = i + 1;
            while j < chars.len() && is_ws(chars[j].1) {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j].1, '-' | '\u{2013}' | '\u{2014}') {
                let mut k = j + 1;
                let ws2_start = k;
                while k < chars.len() && is_ws(chars[k].1) {
                    k += 1;
                }
                if k > ws2_start {
                    let right_start = if k < chars.len() { chars[k].0 } else { s.len() };
                    if split.is_some() {
                        return None;
                    }
                    split = Some((ws1_start, right_start));
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    if let Some((l_end, r_start)) = split {
        return Some((&s[..l_end], &s[r_start..]));
    }
    for sep in ['\u{2013}', '\u{2014}'] {
        if let Some((left, right)) = s.split_once(sep)
            && !right.contains(sep)
        {
            return Some((left, right));
        }
    }
    None
}

fn make_csl_date_obj(parts: Vec<Vec<i32>>, circa: bool) -> Value {
    let mut obj = Map::new();
    let arr = parts
        .into_iter()
        .map(|p| Value::Array(p.into_iter().map(Value::from).collect()))
        .collect();
    obj.insert("date-parts".to_owned(), Value::Array(arr));
    if circa {
        obj.insert("circa".to_owned(), Value::Bool(true));
    }
    Value::Object(obj)
}

fn has_four_consecutive_digits(s: &str) -> bool {
    s.as_bytes()
        .windows(4)
        .any(|w| w.iter().all(u8::is_ascii_digit))
}

/// Converts a Zotero/Zinc date string into a CSL-JSON date object (`{"date-parts": ...}`,
/// optionally with `"circa": true`, or `{"raw": ...}` / `{"literal": ...}`).
pub fn to_csl_date(raw: &str) -> Option<Value> {
    let trimmed = raw.trim_matches(is_ws);
    if trimmed.is_empty() {
        return None;
    }

    // If a verified Zotero multipart sortable prefix is present, parse the original text after
    // it so ranges, approximations, and ancient dates are not truncated, while preserving
    // display strings that merely begin with "YYYY-MM-DD " (such as "2020-05-04 - 2020-05-06"
    // or "2020-05-04 (revised)").
    let s = strip_verified_multipart_prefix(trimmed).trim_matches(is_ws);
    if s.is_empty() {
        return None;
    }

    // Quoted literal dates ("Spring 2020", "2020-05-01", or curly “c. 1850”) stay verbatim.
    if let Some(inner) = s
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|inner| !inner.contains('"'))
        .or_else(|| {
            s.strip_prefix('\u{201c}')
                .and_then(|rest| rest.strip_suffix('\u{201d}'))
                .filter(|inner| !inner.contains(['\u{201c}', '\u{201d}']))
        })
        && !inner.trim_matches(is_ws).is_empty()
    {
        let mut obj = Map::new();
        obj.insert("literal".to_owned(), Value::String(inner.to_owned()));
        return Some(Value::Object(obj));
    }

    let (after_prefix, prefix_circa) = strip_approximate_prefix(s);
    let body = if prefix_circa { after_prefix } else { s };

    let (single_body, suffix_circa) = strip_edtf_approx_suffix(body);
    if let Some(single) = parse_csl_single_date(single_body) {
        return Some(make_csl_date_obj(
            vec![single],
            prefix_circa || suffix_circa,
        ));
    }

    let dash_norm = collapse_dashes(single_body);
    if let Some((by, Some(ey))) = parse_era_year_or_range(&dash_norm)
        && ey > by
    {
        return Some(make_csl_date_obj(
            vec![vec![by], vec![ey]],
            prefix_circa || suffix_circa,
        ));
    }

    // Slash-delimited EDTF interval ("2019/2021", "2019-05/2021-06", "-0500/-0400", "2019~/2021~")
    if let Some((left, right)) = body.split_once('/')
        && !right.contains('/')
        && let (Some((a, l_approx)), Some((b, r_approx))) =
            (parse_csl_endpoint(left), parse_csl_endpoint(right))
    {
        return Some(make_csl_date_obj(
            vec![a, b],
            prefix_circa || l_approx || r_approx,
        ));
    }

    // Spaced dash or en/em-dash range ("May 3, 2020 - May 5, 2020", "2019–2021")
    if let Some((left, right)) = split_csl_range_dash(body)
        && let (Some((a, l_approx)), Some((b, r_approx))) =
            (parse_csl_endpoint(left), parse_csl_endpoint(right))
    {
        return Some(make_csl_date_obj(
            vec![a, b],
            prefix_circa || l_approx || r_approx,
        ));
    }

    // Tight hyphen year range ("2019-2021", "1995-96")
    if let Some((left, right)) = body.split_once('-')
        && !right.contains('-')
    {
        let (l_clean, l_approx) = strip_edtf_approx_suffix(left);
        let (r_clean, r_approx) = strip_edtf_approx_suffix(right);
        if l_clean.len() == 4
            && l_clean.bytes().all(|b| b.is_ascii_digit())
            && let Ok(y1) = l_clean.parse::<i32>()
        {
            if r_clean.len() == 4
                && r_clean.bytes().all(|b| b.is_ascii_digit())
                && let Ok(y2) = r_clean.parse::<i32>()
            {
                return Some(make_csl_date_obj(
                    vec![vec![y1], vec![y2]],
                    prefix_circa || l_approx || r_approx,
                ));
            }
            if r_clean.len() == 2
                && r_clean.bytes().all(|b| b.is_ascii_digit())
                && let Ok(short) = r_clean.parse::<i32>()
                && short > 12
            {
                let y2 = (y1 / 100) * 100 + short;
                if y2 > y1 {
                    return Some(make_csl_date_obj(
                        vec![vec![y1], vec![y2]],
                        prefix_circa || l_approx || r_approx,
                    ));
                }
            }
        }
    }

    let mut obj = Map::new();
    if has_four_consecutive_digits(s) {
        obj.insert("raw".to_owned(), Value::String(s.to_owned()));
    } else {
        obj.insert("literal".to_owned(), Value::String(s.to_owned()));
    }
    Some(Value::Object(obj))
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
    fn calendar_dates_are_what_is_stored() {
        let read = |s: &str| calendar_date(s, REF_YEAR).map(|d| (d.year, d.month, d.day));
        assert_eq!(read("03/04/2024"), Some((2024, Some(3), Some(4))));
        assert_eq!(read("17/5/94"), Some((1994, Some(5), Some(17))));
        assert_eq!(read("May 2026"), Some((2026, Some(5), None)));
        assert_eq!(read("Spring 2020"), Some((2020, None, None)));
        assert_eq!(read("Feb 30, 2023"), Some((2023, Some(2), Some(30))));
        for none in ["", "in press", "429 BCE", "may 94"] {
            assert_eq!(read(none), None, "{none:?}");
        }
    }

    #[test]
    fn only_numbers_that_can_be_swapped_have_a_second_reading() {
        let other = |s: &str| day_first_date(s, REF_YEAR).map(|d| (d.year, d.month, d.day));
        assert_eq!(other("03/04/2024"), Some((2024, Some(4), Some(3))));
        assert_eq!(other("3.4.24"), Some((2024, Some(4), Some(3))));
        for one in ["17/05/2024", "05/17/2024", "04/04/2024", "2024-03-04", "3/2024", "May 3, 2024", "in press", ""] {
            assert_eq!(other(one), None, "{one:?}");
        }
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

    #[test]
    fn multipart_prefix_detection_preserves_plain_text_and_sql_timestamps() {
        assert!(is_multipart_date("2016-05-17 May 17, 2016"));
        assert!(is_multipart_date("2021-00-00 2021/2026"));
        assert!(is_multipart_date("0000-00-00 in press"));
        assert!(is_multipart_date("2020-05-04 2020-05-04 10:00:00"));
        assert!(is_multipart_date("0000-00-00 10:00:00"));
        assert_eq!(multipart_to_str("2016-05-17 May 17, 2016"), "May 17, 2016");
        assert_eq!(
            multipart_to_str("2020-05-04 2020-05-04 10:00:00"),
            "2020-05-04 10:00:00"
        );

        for plain in [
            "1859",
            "May 17, 2016",
            "2020-05-04",
            "2020-05-04 10:00:00",
            "2036-02-29 23:58:04",
            "2020-05-04 10:00",
            "2020-05-04 ",
            "2020-05-04 - 2020-05-06",
            "2020-05-04 \u{2013} 2020-05-06",
            "2020-05-04 to 2020-05-06",
        ] {
            assert!(!is_multipart_date(plain), "plain value {plain:?}");
            assert_eq!(multipart_to_str(plain), plain);
        }
        assert_eq!(
            strip_verified_multipart_prefix("2020-05-04 (revised)"),
            "2020-05-04 (revised)"
        );
        assert_eq!(
            strip_verified_multipart_prefix("2020-05-04 2020-05-04 (revised)"),
            "2020-05-04 (revised)"
        );
        assert_eq!(
            strip_verified_multipart_prefix("2020-05-04 2020-05-04 - 2020-05-06"),
            "2020-05-04 - 2020-05-06"
        );
        assert_eq!(
            strip_verified_multipart_prefix("2016-05-17 May 17, 2016"),
            "May 17, 2016"
        );
    }

    #[test]
    fn csl_date_round_trips_ranges_circa_and_negative_years() {
        use serde_json::json;

        for (csl, text) in [
            (json!({"date-parts": [[2020, 3, 4]]}), "2020-03-04"),
            (json!({"date-parts": [[2019], [2021]]}), "2019/2021"),
            (
                json!({"date-parts": [[2019, 5], [2021, 6]]}),
                "2019-05/2021-06",
            ),
            (
                json!({"date-parts": [[2019, 5, 1], [2019, 5, 10]]}),
                "2019-05-01/2019-05-10",
            ),
            (json!({"date-parts": [[1850]], "circa": true}), "c. 1850"),
            (
                json!({"date-parts": [[1850, 5]], "circa": true}),
                "c. 1850-05",
            ),
            (
                json!({"date-parts": [[2019], [2021]], "circa": true}),
                "c. 2019/2021",
            ),
            (json!({"date-parts": [[-429]]}), "-0429"),
            (json!({"date-parts": [[-50]]}), "-0050"),
            (json!({"date-parts": [[-50]], "circa": true}), "c. -0050"),
            (json!({"date-parts": [[-500], [-400]]}), "-0500/-0400"),
            (
                json!({"date-parts": [[-500], [-400]], "circa": true}),
                "c. -0500/-0400",
            ),
        ] {
            assert_eq!(csl_date_to_string(&csl), text, "to string: {csl}");
            assert_eq!(to_csl_date(text), Some(csl.clone()), "from string: {text}");
        }

        // Non-boolean truthy circa flags and string date-parts
        assert_eq!(
            csl_date_to_string(&json!({"date-parts": [["1850"]], "circa": 1})),
            "c. 1850"
        );
        assert_eq!(
            csl_date_to_string(&json!({"date-parts": [[1850]], "circa": "1"})),
            "c. 1850"
        );
        assert_eq!(
            csl_date_to_string(&json!({"date-parts": [[1850]], "circa": false})),
            "1850"
        );
        assert_eq!(
            csl_date_to_string(&json!({"date-parts": [[2019], []]})),
            "2019"
        );
        // Legacy EDTF tilde approximations are still accepted as input.
        assert_eq!(
            to_csl_date("1850~"),
            Some(json!({"date-parts": [[1850]], "circa": true}))
        );
        assert_eq!(
            to_csl_date("2019~/2021~"),
            Some(json!({"date-parts": [[2019], [2021]], "circa": true}))
        );
        // Quoted literal dates keep their inner text verbatim.
        assert_eq!(
            to_csl_date("\"Spring 2020\""),
            Some(json!({"literal": "Spring 2020"}))
        );
        assert_eq!(
            to_csl_date("\"2020-05-01\""),
            Some(json!({"literal": "2020-05-01"}))
        );
        assert_eq!(
            to_csl_date("\u{201c}c. 1850\u{201d}"),
            Some(json!({"literal": "c. 1850"}))
        );
        // Impossible calendar days must not emit bogus date-parts.
        for bad in ["2020-02-31", "2021-02-29", "2020-04-31", "February 30, 2020"] {
            assert_eq!(to_csl_date(bad), Some(json!({"raw": bad})), "bad: {bad}");
        }
    }

    #[test]
    fn to_csl_date_handles_multipart_era_circa_and_slash_dates() {
        use serde_json::json;

        assert_eq!(
            to_csl_date("2021-00-00 2021/2026"),
            Some(json!({"date-parts": [[2021], [2026]]}))
        );
        assert_eq!(
            to_csl_date("1900-00-00 ca. 1900"),
            Some(json!({"date-parts": [[1900]], "circa": true}))
        );
        assert_eq!(
            to_csl_date("0000-00-00 -429"),
            Some(json!({"date-parts": [[-429]]}))
        );
        assert_eq!(
            to_csl_date("0000-00-00 in press"),
            Some(json!({"literal": "in press"}))
        );
        assert_eq!(
            to_csl_date("2036-02-29 23:58:04"),
            Some(json!({"date-parts": [[2036, 2, 29]]}))
        );
        assert_eq!(
            to_csl_date("c. 1890"),
            Some(json!({"date-parts": [[1890]], "circa": true}))
        );
        assert_eq!(
            to_csl_date("429 BCE"),
            Some(json!({"date-parts": [[-429]]}))
        );
        assert_eq!(
            to_csl_date("January 10, 200 BCE"),
            Some(json!({"date-parts": [[-200, 1, 10]]}))
        );
        assert_eq!(
            to_csl_date("1000-900 BCE"),
            Some(json!({"date-parts": [[-1000], [-900]]}))
        );
        assert_eq!(
            to_csl_date("08/2020"),
            Some(json!({"date-parts": [[2020, 8]]}))
        );
        assert_eq!(
            to_csl_date("1995-96"),
            Some(json!({"date-parts": [[1995], [1996]]}))
        );
        // Display strings starting with "YYYY-MM-DD " are never truncated as multipart prefixes.
        assert_eq!(
            to_csl_date("2020-05-04 - 2020-05-06"),
            Some(json!({"date-parts": [[2020, 5, 4], [2020, 5, 6]]}))
        );
        assert_eq!(
            to_csl_date("2020-05-04 \u{2013} 2020-05-06"),
            Some(json!({"date-parts": [[2020, 5, 4], [2020, 5, 6]]}))
        );
        assert_eq!(
            to_csl_date("2020-05-04 2020-05-04 - 2020-05-06"),
            Some(json!({"date-parts": [[2020, 5, 4], [2020, 5, 6]]}))
        );
        assert_eq!(
            to_csl_date("2020-05-04 (revised)"),
            Some(json!({"raw": "2020-05-04 (revised)"}))
        );
        assert_eq!(
            to_csl_date("2020-05-04 to 2020-05-06"),
            Some(json!({"raw": "2020-05-04 to 2020-05-06"}))
        );
        // 1–3 digit positive years and unpadded ISO/SQL timestamps.
        assert_eq!(to_csl_date("800"), Some(json!({"date-parts": [[800]]})));
        assert_eq!(to_csl_date("429"), Some(json!({"date-parts": [[429]]})));
        assert_eq!(
            to_csl_date("May 800"),
            Some(json!({"date-parts": [[800, 5]]}))
        );
        assert_eq!(
            to_csl_date("800-05-01"),
            Some(json!({"date-parts": [[800, 5, 1]]}))
        );
        assert_eq!(
            to_csl_date("2020-5-4T10:00:00Z"),
            Some(json!({"date-parts": [[2020, 5, 4]]}))
        );
        assert_eq!(
            to_csl_date("2020-5-4 10:00:00"),
            Some(json!({"date-parts": [[2020, 5, 4]]}))
        );
        assert_eq!(
            to_csl_date("10th May 2020"),
            Some(json!({"date-parts": [[2020, 5, 10]]}))
        );
    }
}
