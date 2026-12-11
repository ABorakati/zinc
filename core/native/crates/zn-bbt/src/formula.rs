use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::text::{
    TitleWordOptions, TranslitMode, is_js_ws, is_ll, is_ln, is_lu, is_lt, nopunct, norm_label,
    parse_extra, strip_html, title_words, transliterate, ExtraFields,
};
use crate::types::BbtSettings;
use zn_io::common::normalize_date;
use zn_base::schema::get_schema;

pub const MARK: char = '\u{001a}';
const MAX_LENGTH: usize = 2000;
const MAX_DEPTH: usize = 64;
const MAX_POSTFIX_WIDTH: usize = 16;
const REGEX_STEP_LIMIT: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormulaError {
    pub message: String,
    pub position: isize,
}

impl FormulaError {
    pub fn new(message: impl Into<String>, position: isize) -> Self {
        Self {
            message: message.into(),
            position,
        }
    }
}

impl fmt::Display for FormulaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for FormulaError {}

// ---------------------------------------------------------------- date_parts helper

pub(crate) fn date_parts(raw: &str) -> Option<Vec<u32>> {
    let s = normalize_date(raw);
    let b = s.as_bytes();
    if b.len() >= 4 && b[..4].iter().all(|c| c.is_ascii_digit()) {
        let mut idx = 4;
        let mut m: Option<u32> = None;
        let mut d: Option<u32> = None;
        if b.len() >= idx + 3 && b[idx] == b'-' && b[idx + 1].is_ascii_digit() && b[idx + 2].is_ascii_digit() {
            m = s[idx + 1..idx + 3].parse().ok();
            idx += 3;
            if b.len() >= idx + 3 && b[idx] == b'-' && b[idx + 1].is_ascii_digit() && b[idx + 2].is_ascii_digit() {
                d = s[idx + 1..idx + 3].parse().ok();
                idx += 3;
            }
        }
        let boundary_ok = idx == b.len() || s[idx..].chars().next().is_some_and(is_js_ws);
        if boundary_ok {
            let y: u32 = s[..4].parse().ok()?;
            let mut out = vec![y];
            if let Some(mo) = m {
                if mo > 0 {
                    out.push(mo);
                    if let Some(day) = d {
                        if day > 0 {
                            out.push(day);
                        }
                    }
                }
            }
            return Some(out);
        }
    }
    // Fallback: \b(\d{4})\b
    let mut i = 0;
    while i + 4 <= b.len() {
        let prev_word = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if !prev_word && b[i..i + 4].iter().all(|c| c.is_ascii_digit()) {
            let next_word = i + 4 < b.len() && (b[i + 4].is_ascii_alphanumeric() || b[i + 4] == b'_');
            if !next_word {
                if let Ok(y) = s[i..i + 4].parse::<u32>() {
                    return Some(vec![y]);
                }
            }
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------- regex engine (wasm32-clean, bounded)

#[derive(Debug, Clone)]
pub struct FormulaRegex {
    source: String,
    flags_str: String,
    global: bool,
    ignore_case: bool,
    multiline: bool,
    dot_all: bool,
    num_groups: usize,
    root: ReNode,
}

#[derive(Debug, Clone)]
enum ReNode {
    Empty,
    Concat(Vec<ReNode>),
    Alt(Vec<ReNode>),
    Group {
        idx: Option<usize>,
        inner: Box<ReNode>,
    },
    Atom(ReAtom),
    Quant {
        inner: Box<ReNode>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Anchor(AnchorKind),
    Look {
        positive: bool,
        ahead: bool,
        inner: Box<ReNode>,
    },
}

#[derive(Debug, Clone, Copy)]
enum AnchorKind {
    Start,
    End,
    WordBoundary,
    NonWordBoundary,
}

#[derive(Debug, Clone)]
enum ReAtom {
    Any,
    Lit(char),
    Class { negated: bool, items: Vec<ClassItem> },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
    UnicodeProp { negated: bool, kind: UnicodeProp },
}

#[derive(Debug, Clone, Copy)]
enum UnicodeProp {
    Letter,
    Upper,
    Lower,
    Number,
    Punct,
    Space,
}

impl FormulaRegex {
    pub fn compile(pattern: &str, flags: &str) -> Result<Self, String> {
        let mut global = false;
        let mut ignore_case = false;
        let mut multiline = false;
        let mut dot_all = false;
        let mut unicode = false;
        let mut unicode_sets = false;
        let mut seen = [false; 256];
        for b in flags.bytes() {
            if seen[b as usize] {
                return Err(format!("duplicate flag '{}'", b as char));
            }
            seen[b as usize] = true;
            match b {
                b'g' => global = true,
                b'i' => ignore_case = true,
                b'm' => multiline = true,
                b's' => dot_all = true,
                b'u' => unicode = true,
                b'v' => unicode_sets = true,
                b'd' | b'y' => {}
                _ => return Err(format!("invalid flag '{}'", b as char)),
            }
        }
        if unicode && unicode_sets {
            return Err("cannot combine u and v flags".to_owned());
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = ReParser {
            chars: &chars,
            pos: 0,
            num_groups: 0,
            depth: 0,
        };
        let root = parser.parse_alt()?;
        if parser.pos < parser.chars.len() {
            return Err("unmatched ')'".to_owned());
        }
        Ok(Self {
            source: pattern.to_owned(),
            flags_str: flags.to_owned(),
            global,
            ignore_case,
            multiline,
            dot_all,
            num_groups: parser.num_groups,
            root,
        })
    }

    pub fn repr(&self) -> String {
        format!("/{}/{}", self.source, self.flags_str)
    }

    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        self.find_first(&chars).is_some()
    }

    pub fn find_first(&self, chars: &[char]) -> Option<Vec<Option<(usize, usize)>>> {
        for start in 0..=chars.len() {
            if let Some(caps) = self.match_at(chars, start) {
                return Some(caps);
            }
        }
        None
    }

    pub fn find_all(&self, chars: &[char]) -> Vec<Vec<Option<(usize, usize)>>> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= chars.len() {
            let mut found = None;
            for start in pos..=chars.len() {
                if let Some(caps) = self.match_at(chars, start) {
                    found = Some(caps);
                    break;
                }
            }
            let Some(caps) = found else {
                break;
            };
            let (s, e) = caps[0].unwrap();
            out.push(caps);
            pos = if e > s { e } else { e + 1 };
        }
        out
    }

    fn match_at(&self, chars: &[char], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        let mut caps = vec![None; self.num_groups + 1];
        let mut steps = 0usize;
        let end = self.exec_node(&self.root, chars, start, &mut caps, &mut steps)?;
        caps[0] = Some((start, end));
        Some(caps)
    }

    fn exec_node(
        &self,
        node: &ReNode,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > REGEX_STEP_LIMIT {
            return None;
        }
        match node {
            ReNode::Empty => Some(pos),
            ReNode::Concat(parts) => self.exec_seq(parts, 0, chars, pos, caps, steps),
            ReNode::Alt(branches) => {
                for b in branches {
                    let saved = caps.clone();
                    if let Some(end) = self.exec_node(b, chars, pos, caps, steps) {
                        return Some(end);
                    }
                    *caps = saved;
                }
                None
            }
            ReNode::Group { idx, inner } => {
                let saved = caps.clone();
                let end = self.exec_node(inner, chars, pos, caps, steps)?;
                if let Some(gi) = idx {
                    caps[*gi] = Some((pos, end));
                }
                let _ = saved;
                Some(end)
            }
            ReNode::Atom(atom) => {
                let ch = *chars.get(pos)?;
                if self.match_atom(atom, ch) {
                    Some(pos + 1)
                } else {
                    None
                }
            }
            ReNode::Anchor(kind) => {
                let ok = match kind {
                    AnchorKind::Start => {
                        pos == 0 || (self.multiline && pos > 0 && is_line_term(chars[pos - 1]))
                    }
                    AnchorKind::End => {
                        pos == chars.len() || (self.multiline && pos < chars.len() && is_line_term(chars[pos]))
                    }
                    AnchorKind::WordBoundary => {
                        let prev = pos > 0 && is_word_char(chars[pos - 1]);
                        let curr = pos < chars.len() && is_word_char(chars[pos]);
                        prev != curr
                    }
                    AnchorKind::NonWordBoundary => {
                        let prev = pos > 0 && is_word_char(chars[pos - 1]);
                        let curr = pos < chars.len() && is_word_char(chars[pos]);
                        prev == curr
                    }
                };
                if ok { Some(pos) } else { None }
            }
            ReNode::Look {
                positive,
                ahead,
                inner,
            } => {
                let matched = if *ahead {
                    let mut sub_caps = caps.clone();
                    if self.exec_node(inner, chars, pos, &mut sub_caps, steps).is_some() {
                        if *positive {
                            *caps = sub_caps;
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    // Lookbehind: try all start positions 0..=pos where inner ends at pos
                    let mut ok = false;
                    for s in (0..=pos).rev() {
                        let mut sub_caps = caps.clone();
                        if self.exec_node(inner, chars, s, &mut sub_caps, steps) == Some(pos) {
                            if *positive {
                                *caps = sub_caps;
                            }
                            ok = true;
                            break;
                        }
                    }
                    ok
                };
                if matched == *positive { Some(pos) } else { None }
            }
            ReNode::Quant {
                inner,
                min,
                max,
                greedy,
            } => self.exec_quant(inner, *min, *max, *greedy, &[], chars, pos, caps, steps),
        }
    }

    fn exec_seq(
        &self,
        parts: &[ReNode],
        idx: usize,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        if idx >= parts.len() {
            return Some(pos);
        }
        *steps += 1;
        if *steps > REGEX_STEP_LIMIT {
            return None;
        }
        match &parts[idx] {
            ReNode::Quant {
                inner,
                min,
                max,
                greedy,
            } => self.exec_quant(inner, *min, *max, *greedy, &parts[idx + 1..], chars, pos, caps, steps),
            ReNode::Alt(branches) => {
                for b in branches {
                    let saved = caps.clone();
                    if let Some(mid) = self.exec_node(b, chars, pos, caps, steps) {
                        if let Some(end) = self.exec_seq(parts, idx + 1, chars, mid, caps, steps) {
                            return Some(end);
                        }
                    }
                    *caps = saved;
                }
                None
            }
            ReNode::Group { idx: gi, inner } => {
                // Simple backtracking for single group followed by rest
                let saved = caps.clone();
                if let Some(mid) = self.exec_node(inner, chars, pos, caps, steps) {
                    if let Some(g) = gi {
                        caps[*g] = Some((pos, mid));
                    }
                    if let Some(end) = self.exec_seq(parts, idx + 1, chars, mid, caps, steps) {
                        return Some(end);
                    }
                }
                *caps = saved;
                None
            }
            other => {
                let mid = self.exec_node(other, chars, pos, caps, steps)?;
                self.exec_seq(parts, idx + 1, chars, mid, caps, steps)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_quant(
        &self,
        inner: &ReNode,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        tail: &[ReNode],
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        let mut cur_pos = pos;
        let mut states: Vec<(usize, Vec<Option<(usize, usize)>>)> = Vec::new();
        if min == 0 {
            states.push((cur_pos, caps.clone()));
        }
        let mut count = 0usize;
        while max.is_none_or(|m| count < m) {
            *steps += 1;
            if *steps > REGEX_STEP_LIMIT {
                break;
            }
            let mut next_caps = caps.clone();
            let Some(next_pos) = self.exec_node(inner, chars, cur_pos, &mut next_caps, steps) else {
                break;
            };
            count += 1;
            if next_pos == cur_pos {
                if count >= min {
                    states.push((cur_pos, next_caps));
                } else {
                    // Zero-width match repeats identically up to `min`
                    states.push((cur_pos, next_caps));
                    count = min;
                }
                break;
            }
            cur_pos = next_pos;
            *caps = next_caps.clone();
            if count >= min {
                states.push((cur_pos, next_caps));
            }
            if !greedy && count >= min {
                let mut try_caps = caps.clone();
                if let Some(end) = self.exec_seq(tail, 0, chars, cur_pos, &mut try_caps, steps) {
                    *caps = try_caps;
                    return Some(end);
                }
            }
        }
        if count < min {
            return None;
        }
        if greedy {
            for (st_pos, st_caps) in states.into_iter().rev() {
                let mut try_caps = st_caps;
                if let Some(end) = self.exec_seq(tail, 0, chars, st_pos, &mut try_caps, steps) {
                    *caps = try_caps;
                    return Some(end);
                }
            }
            None
        } else {
            for (st_pos, st_caps) in states {
                let mut try_caps = st_caps;
                if let Some(end) = self.exec_seq(tail, 0, chars, st_pos, &mut try_caps, steps) {
                    *caps = try_caps;
                    return Some(end);
                }
            }
            None
        }
    }

    fn match_atom(&self, atom: &ReAtom, ch: char) -> bool {
        match atom {
            ReAtom::Any => self.dot_all || !is_line_term(ch),
            ReAtom::Lit(target) => self.chars_eq(ch, *target),
            ReAtom::Class { negated, items } => {
                let mut matched = false;
                for item in items {
                    let hit = match item {
                        ClassItem::Single(c) => self.chars_eq(ch, *c),
                        ClassItem::Range(lo, hi) => self.char_in_range(ch, *lo, *hi),
                        ClassItem::Digit(neg) => ch.is_ascii_digit() ^ *neg,
                        ClassItem::Word(neg) => is_word_char(ch) ^ *neg,
                        ClassItem::Space(neg) => is_js_ws(ch) ^ *neg,
                        ClassItem::UnicodeProp { negated: pn, kind } => {
                            let ok = match kind {
                                UnicodeProp::Letter => is_lu(ch) || is_ll(ch) || is_lt(ch) || (is_ln(ch) && !ch.is_numeric()),
                                UnicodeProp::Upper => is_lu(ch),
                                UnicodeProp::Lower => is_ll(ch),
                                UnicodeProp::Number => ch.is_numeric(),
                                UnicodeProp::Punct => crate::text::is_punct(ch) || crate::text::is_dash(ch),
                                UnicodeProp::Space => is_js_ws(ch),
                            };
                            ok ^ *pn
                        }
                    };
                    if hit {
                        matched = true;
                        break;
                    }
                }
                matched ^ *negated
            }
        }
    }

    #[inline]
    fn chars_eq(&self, a: char, b: char) -> bool {
        if a == b {
            return true;
        }
        if !self.ignore_case {
            return false;
        }
        if a.is_ascii() && b.is_ascii() {
            return a.eq_ignore_ascii_case(&b);
        }
        a.to_lowercase().eq(b.to_lowercase())
    }

    #[inline]
    fn char_in_range(&self, ch: char, lo: char, hi: char) -> bool {
        if ch >= lo && ch <= hi {
            return true;
        }
        if !self.ignore_case {
            return false;
        }
        let lc = ch.to_ascii_lowercase();
        let uc = ch.to_ascii_uppercase();
        (lc >= lo && lc <= hi) || (uc >= lo && uc <= hi)
    }

    pub fn replace(&self, text: &str, rep: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let matches = if self.global {
            self.find_all(&chars)
        } else {
            self.find_first(&chars).into_iter().collect()
        };
        if matches.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for caps in matches {
            let (s, e) = caps[0].unwrap();
            for &ch in &chars[last..s] {
                out.push(ch);
            }
            if !rep.contains('$') {
                out.push_str(rep);
            } else {
                append_replacement(&mut out, rep, &chars, &caps);
            }
            last = e;
        }
        for &ch in &chars[last..] {
            out.push(ch);
        }
        out
    }

    pub fn replace_upper(&self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let matches = if self.global {
            self.find_all(&chars)
        } else {
            self.find_first(&chars).into_iter().collect()
        };
        if matches.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for caps in matches {
            let (s, e) = caps[0].unwrap();
            for &ch in &chars[last..s] {
                out.push(ch);
            }
            for &ch in &chars[s..e] {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
            }
            last = e;
        }
        for &ch in &chars[last..] {
            out.push(ch);
        }
        out
    }
}

fn append_replacement(out: &mut String, rep: &str, chars: &[char], caps: &[Option<(usize, usize)>]) {
    let (ms, me) = caps[0].unwrap();
    let rb = rep.as_bytes();
    let mut i = 0;
    while i < rb.len() {
        if rb[i] == b'$' && i + 1 < rb.len() {
            let nxt = rb[i + 1];
            match nxt {
                b'$' => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                b'&' => {
                    for &c in &chars[ms..me] {
                        out.push(c);
                    }
                    i += 2;
                    continue;
                }
                b'`' => {
                    for &c in &chars[..ms] {
                        out.push(c);
                    }
                    i += 2;
                    continue;
                }
                b'\'' => {
                    for &c in &chars[me..] {
                        out.push(c);
                    }
                    i += 2;
                    continue;
                }
                b'0'..=b'9' => {
                    let mut idx = (nxt - b'0') as usize;
                    let mut adv = 2;
                    if i + 2 < rb.len() && rb[i + 2].is_ascii_digit() {
                        let two = idx * 10 + (rb[i + 2] - b'0') as usize;
                        if two < caps.len() {
                            idx = two;
                            adv = 3;
                        }
                    }
                    if idx >= 1 && idx < caps.len() {
                        if let Some((gs, ge)) = caps[idx] {
                            for &c in &chars[gs..ge] {
                                out.push(c);
                            }
                        }
                        i += adv;
                        continue;
                    }
                }
                _ => {}
            }
        }
        let ch = rep[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

#[inline]
fn is_line_term(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

struct ReParser<'a> {
    chars: &'a [char],
    pos: usize,
    num_groups: usize,
    depth: usize,
}

impl<'a> ReParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<ReNode, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("regex nested too deeply".to_owned());
        }
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        self.depth -= 1;
        Ok(if branches.len() == 1 {
            branches.pop().unwrap()
        } else {
            ReNode::Alt(branches)
        })
    }

    fn parse_concat(&mut self) -> Result<ReNode, String> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            parts.push(self.parse_quantified()?);
        }
        Ok(if parts.is_empty() {
            ReNode::Empty
        } else if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            ReNode::Concat(parts)
        })
    }

    fn parse_quantified(&mut self) -> Result<ReNode, String> {
        let atom = self.parse_atom()?;
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                if let Some((min, max)) = self.try_parse_brace_quant()? {
                    (min, max)
                } else {
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        if matches!(atom, ReNode::Empty | ReNode::Anchor(_) | ReNode::Look { .. }) {
            return Err("nothing to repeat".to_owned());
        }
        let greedy = if self.peek() == Some('?') {
            self.pos += 1;
            false
        } else {
            true
        };
        Ok(ReNode::Quant {
            inner: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn try_parse_brace_quant(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let saved = self.pos;
        self.pos += 1; // '{'
        let mut min_s = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                min_s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        if min_s.is_empty() {
            self.pos = saved;
            return Ok(None);
        }
        let min = min_s.parse::<usize>().map_err(|_| "quantifier out of range".to_owned())?;
        let max = if self.peek() == Some(',') {
            self.pos += 1;
            let mut max_s = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    max_s.push(c);
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if max_s.is_empty() {
                None
            } else {
                let m = max_s.parse::<usize>().map_err(|_| "quantifier out of range".to_owned())?;
                if m < min {
                    return Err("numbers out of order in {} quantifier".to_owned());
                }
                Some(m)
            }
        } else {
            Some(min)
        };
        if self.peek() == Some('}') {
            self.pos += 1;
            Ok(Some((min, max)))
        } else {
            self.pos = saved;
            Ok(None)
        }
    }

    fn parse_atom(&mut self) -> Result<ReNode, String> {
        let c = self.next().ok_or_else(|| "unexpected end".to_owned())?;
        match c {
            '^' => Ok(ReNode::Anchor(AnchorKind::Start)),
            '$' => Ok(ReNode::Anchor(AnchorKind::End)),
            '.' => Ok(ReNode::Atom(ReAtom::Any)),
            '*' | '+' | '?' => Err("nothing to repeat".to_owned()),
            '[' => self.parse_class(),
            '(' => self.parse_group(),
            '\\' => self.parse_escape(),
            other => Ok(ReNode::Atom(ReAtom::Lit(other))),
        }
    }

    fn parse_group(&mut self) -> Result<ReNode, String> {
        let node = if self.peek() == Some('?') {
            self.pos += 1;
            match self.next() {
                Some(':') => {
                    let inner = self.parse_alt()?;
                    ReNode::Group {
                        idx: None,
                        inner: Box::new(inner),
                    }
                }
                Some('=') => ReNode::Look {
                    positive: true,
                    ahead: true,
                    inner: Box::new(self.parse_alt()?),
                },
                Some('!') => ReNode::Look {
                    positive: false,
                    ahead: true,
                    inner: Box::new(self.parse_alt()?),
                },
                Some('<') => match self.peek() {
                    Some('=') => {
                        self.pos += 1;
                        ReNode::Look {
                            positive: true,
                            ahead: false,
                            inner: Box::new(self.parse_alt()?),
                        }
                    }
                    Some('!') => {
                        self.pos += 1;
                        ReNode::Look {
                            positive: false,
                            ahead: false,
                            inner: Box::new(self.parse_alt()?),
                        }
                    }
                    _ => {
                        // Named capturing group (?<name>...)
                        while let Some(c) = self.next() {
                            if c == '>' {
                                break;
                            }
                            if self.pos >= self.chars.len() {
                                return Err("unterminated group name".to_owned());
                            }
                        }
                        self.num_groups += 1;
                        let gi = self.num_groups;
                        let inner = self.parse_alt()?;
                        ReNode::Group {
                            idx: Some(gi),
                            inner: Box::new(inner),
                        }
                    }
                },
                _ => return Err("invalid group".to_owned()),
            }
        } else {
            self.num_groups += 1;
            let gi = self.num_groups;
            let inner = self.parse_alt()?;
            ReNode::Group {
                idx: Some(gi),
                inner: Box::new(inner),
            }
        };
        if self.next() != Some(')') {
            return Err("unterminated group".to_owned());
        }
        Ok(node)
    }

    fn parse_escape(&mut self) -> Result<ReNode, String> {
        let c = self.next().ok_or_else(|| "trailing backslash".to_owned())?;
        match c {
            'b' => Ok(ReNode::Anchor(AnchorKind::WordBoundary)),
            'B' => Ok(ReNode::Anchor(AnchorKind::NonWordBoundary)),
            'd' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Digit(false)],
            })),
            'D' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Digit(true)],
            })),
            'w' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Word(false)],
            })),
            'W' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Word(true)],
            })),
            's' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Space(false)],
            })),
            'S' => Ok(ReNode::Atom(ReAtom::Class {
                negated: false,
                items: vec![ClassItem::Space(true)],
            })),
            'p' | 'P' => {
                let item = self.parse_unicode_prop(c == 'P')?;
                Ok(ReNode::Atom(ReAtom::Class {
                    negated: false,
                    items: vec![item],
                }))
            }
            _ => Ok(ReNode::Atom(ReAtom::Lit(self.parse_escaped_char(c)?))),
        }
    }

    fn parse_escaped_char(&mut self, c: char) -> Result<char, String> {
        match c {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'f' => Ok('\u{000c}'),
            'v' => Ok('\u{000b}'),
            '0' => Ok('\0'),
            'x' => self.read_hex(2),
            'u' => {
                if self.peek() == Some('{') {
                    self.pos += 1;
                    let mut hex = String::new();
                    while let Some(d) = self.next() {
                        if d == '}' {
                            break;
                        }
                        hex.push(d);
                    }
                    let cp = u32::from_str_radix(&hex, 16).map_err(|_| "invalid unicode escape".to_owned())?;
                    char::from_u32(cp).ok_or_else(|| "invalid unicode codepoint".to_owned())
                } else {
                    self.read_hex(4)
                }
            }
            other => Ok(other),
        }
    }

    fn read_hex(&mut self, len: usize) -> Result<char, String> {
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let c = self.next().ok_or_else(|| "incomplete hex escape".to_owned())?;
            s.push(c);
        }
        let cp = u32::from_str_radix(&s, 16).map_err(|_| "invalid hex escape".to_owned())?;
        char::from_u32(cp).ok_or_else(|| "invalid codepoint".to_owned())
    }

    fn parse_unicode_prop(&mut self, negated: bool) -> Result<ClassItem, String> {
        if self.next() != Some('{') {
            return Err("invalid unicode property escape".to_owned());
        }
        let mut name = String::new();
        loop {
            let c = self.next().ok_or_else(|| "unterminated unicode property".to_owned())?;
            if c == '}' {
                break;
            }
            name.push(c);
        }
        let kind = match name.as_str() {
            "L" | "Letter" => UnicodeProp::Letter,
            "Lu" | "Uppercase_Letter" => UnicodeProp::Upper,
            "Ll" | "Lowercase_Letter" => UnicodeProp::Lower,
            "N" | "Number" | "Nd" => UnicodeProp::Number,
            "P" | "Punctuation" => UnicodeProp::Punct,
            "Z" | "Space_Separator" => UnicodeProp::Space,
            _ => return Err(format!("unsupported unicode property {name}")),
        };
        Ok(ClassItem::UnicodeProp { negated, kind })
    }

    fn parse_class(&mut self) -> Result<ReNode, String> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        loop {
            let c = self.next().ok_or_else(|| "unterminated character class".to_owned())?;
            if c == ']' {
                break;
            }
            let item = if c == '\\' {
                let esc = self.next().ok_or_else(|| "trailing backslash in class".to_owned())?;
                match esc {
                    'd' => ClassItem::Digit(false),
                    'D' => ClassItem::Digit(true),
                    'w' => ClassItem::Word(false),
                    'W' => ClassItem::Word(true),
                    's' => ClassItem::Space(false),
                    'S' => ClassItem::Space(true),
                    'p' | 'P' => self.parse_unicode_prop(esc == 'P')?,
                    other => ClassItem::Single(self.parse_escaped_char(other)?),
                }
            } else {
                ClassItem::Single(c)
            };
            if let ClassItem::Single(lo) = item {
                if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                    self.pos += 1; // '-'
                    let r = self.next().ok_or_else(|| "unterminated character class".to_owned())?;
                    let hi = if r == '\\' {
                        let esc = self.next().ok_or_else(|| "trailing backslash".to_owned())?;
                        self.parse_escaped_char(esc)?
                    } else {
                        r
                    };
                    if lo > hi {
                        return Err("range out of order in character class".to_owned());
                    }
                    items.push(ClassItem::Range(lo, hi));
                    continue;
                }
            }
            items.push(item);
        }
        Ok(ReNode::Atom(ReAtom::Class { negated, items }))
    }
}

// ---------------------------------------------------------------- tokens

#[derive(Debug, Clone)]
enum Tok {
    Num { v: f64, at: isize },
    Str { v: String, at: isize },
    Re { v: FormulaRegex, at: isize },
    Id { v: String, at: isize },
    Punct { v: String, at: isize },
    End { at: isize },
}

impl Tok {
    fn at(&self) -> isize {
        match self {
            Tok::Num { at, .. }
            | Tok::Str { at, .. }
            | Tok::Re { at, .. }
            | Tok::Id { at, .. }
            | Tok::Punct { at, .. }
            | Tok::End { at } => *at,
        }
    }

    fn text_for_err(&self) -> String {
        match self {
            Tok::Num { v, .. } => js_num_to_string(*v),
            Tok::Str { v, .. } => v.clone(),
            Tok::Re { v, .. } => v.repr(),
            Tok::Id { v, .. } => v.clone(),
            Tok::Punct { v, .. } => v.clone(),
            Tok::End { .. } => String::new(),
        }
    }
}

fn tokenize(src: &str) -> Result<Vec<Tok>, FormulaError> {
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    let b = src.as_bytes();
    let prev_allows_regex = |out: &[Tok]| -> bool {
        match out.last() {
            None => true,
            Some(Tok::Punct { v, .. }) => matches!(v.as_str(), "(" | "," | "="),
            _ => false,
        }
    };

    while i < src.len() {
        let c = src[i..].chars().next().unwrap();
        if is_js_ws(c) {
            i += c.len_utf8();
            continue;
        }
        let at = i as isize;
        if c == '"' || c == '\'' {
            let quote = c;
            let mut s = String::new();
            i += 1;
            loop {
                if i >= src.len() {
                    return Err(FormulaError::new("unterminated string", at));
                }
                let d = src[i..].chars().next().unwrap();
                let dlen = d.len_utf8();
                if d == '\\' && i + 1 < src.len() {
                    let n = src[i + 1..].chars().next().unwrap();
                    let nlen = n.len_utf8();
                    s.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        _ => n,
                    });
                    i += 1 + nlen;
                    continue;
                }
                if d == quote {
                    i += 1;
                    break;
                }
                s.push(d);
                i += dlen;
            }
            out.push(Tok::Str { v: s, at });
            continue;
        }
        if c == '/' && prev_allows_regex(&out) {
            let mut j = i + 1;
            let mut in_class = false;
            let mut found_end = false;
            while j < src.len() {
                let d = src[j..].chars().next().unwrap();
                let dlen = d.len_utf8();
                if d == '\\' {
                    j += 1;
                    if j < src.len() {
                        let esc = src[j..].chars().next().unwrap();
                        j += esc.len_utf8();
                    }
                    continue;
                } else if d == '[' {
                    in_class = true;
                } else if d == ']' {
                    in_class = false;
                } else if d == '/' && !in_class {
                    found_end = true;
                    break;
                }
                j += dlen;
            }
            if !found_end {
                return Err(FormulaError::new("unterminated regular expression", at));
            }
            let body = &src[i + 1..j];
            let mut k = j + 1;
            let mut flags = String::new();
            while k < b.len() && b[k].is_ascii_lowercase() {
                flags.push(b[k] as char);
                k += 1;
            }
            let re = FormulaRegex::compile(body, &flags)
                .map_err(|e| FormulaError::new(format!("bad regular expression: {e}"), at))?;
            out.push(Tok::Re { v: re, at });
            i = k;
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num: f64 = src[start..i].parse().unwrap_or(f64::NAN);
            out.push(Tok::Num { v: num, at });
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            out.push(Tok::Id {
                v: src[start..i].to_owned(),
                at,
            });
            continue;
        }
        if i + 2 <= b.len() {
            let two = src.get(i..i + 2).unwrap_or("");
            if matches!(two, "||" | "&&" | ">=" | "<=" | "==" | "!=") {
                out.push(Tok::Punct {
                    v: two.to_owned(),
                    at,
                });
                i += 2;
                continue;
            }
        }
        if "+.(),?:><[]|;=-".contains(c) {
            out.push(Tok::Punct {
                v: c.to_string(),
                at,
            });
            i += 1;
            continue;
        }
        let quoted = serde_json::to_string(&c.to_string()).unwrap_or_else(|_| format!("{c:?}"));
        return Err(FormulaError::new(format!("unexpected character {quoted}"), at));
    }
    out.push(Tok::End { at: src.len() as isize });
    Ok(out)
}

// ---------------------------------------------------------------- AST & Parser

#[derive(Debug, Clone)]
enum ArgVal {
    Num(f64),
    Str(String),
    Bool(bool),
    Re(FormulaRegex),
    Array(Vec<ArgVal>),
}

impl ArgVal {
    fn as_str(&self) -> String {
        match self {
            ArgVal::Str(s) => s.clone(),
            ArgVal::Num(n) => js_num_to_string(*n),
            ArgVal::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            ArgVal::Re(r) => r.repr(),
            ArgVal::Array(arr) => arr.iter().map(ArgVal::as_str).collect::<Vec<_>>().join(","),
        }
    }

    fn as_num(&self) -> f64 {
        match self {
            ArgVal::Num(n) => *n,
            ArgVal::Bool(b) => if *b { 1.0 } else { 0.0 },
            ArgVal::Str(s) => {
                let t = s.trim();
                if t.is_empty() { 0.0 } else { t.parse().unwrap_or(f64::NAN) }
            }
            ArgVal::Re(_) => f64::NAN,
            ArgVal::Array(a) => match a.as_slice() {
                [] => 0.0,
                [one] => one.as_num(),
                _ => f64::NAN,
            },
        }
    }

    fn as_bool(&self) -> bool {
        match self {
            ArgVal::Bool(b) => *b,
            ArgVal::Num(n) => *n != 0.0 && !n.is_nan(),
            ArgVal::Str(s) => !s.is_empty(),
            ArgVal::Re(_) | ArgVal::Array(_) => true,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Args {
    pos: Vec<ArgVal>,
    named: Vec<(String, ArgVal)>,
}

#[derive(Debug, Clone)]
enum Node {
    Call { name: String, args: Args, at: isize },
    Field { name: String },
    Str(String),
    Filter { input: Box<Node>, name: String, args: Args, at: isize },
    Cat(Vec<Node>),
    Or(Vec<Node>),
    And(Vec<Node>),
    Cond { test: Box<Node>, yes: Box<Node>, no: Box<Node> },
    Cmp { input: Box<Node>, op: String, n: f64 },
}

#[derive(Debug, Clone)]
pub struct Compiled {
    pub source: String,
    alternatives: Vec<Node>,
}

impl Compiled {
    pub fn alternatives_len(&self) -> usize {
        self.alternatives.len()
    }
}

struct Parser {
    toks: Vec<Tok>,
    i: usize,
    depth: usize,
}

impl Parser {
    fn cur(&self) -> &Tok {
        &self.toks[self.i]
    }

    fn is_p(&self, v: &str) -> bool {
        matches!(self.cur(), Tok::Punct { v: tv, .. } if tv == v)
    }

    fn eat(&mut self, v: &str) -> Result<(), FormulaError> {
        if !self.is_p(v) {
            let msg = if matches!(self.cur(), Tok::End { .. }) {
                format!("expected \"{v}\" but the formula ended")
            } else {
                format!("expected \"{v}\" but found \"{}\"", self.cur().text_for_err())
            };
            return Err(FormulaError::new(msg, self.cur().at()));
        }
        self.i += 1;
        Ok(())
    }

    fn formulas(&mut self) -> Result<Vec<Node>, FormulaError> {
        let mut alts = Vec::new();
        loop {
            if matches!(self.cur(), Tok::End { .. }) || self.is_p("|") || self.is_p(";") {
                if !matches!(self.cur(), Tok::End { .. }) {
                    self.i += 1;
                    continue;
                }
                break;
            }
            alts.push(self.expression()?);
            if self.is_p("|") || self.is_p(";") {
                self.i += 1;
                continue;
            }
            if !matches!(self.cur(), Tok::End { .. }) {
                return Err(FormulaError::new(
                    format!("unexpected \"{}\"", self.cur().text_for_err()),
                    self.cur().at(),
                ));
            }
            break;
        }
        if alts.is_empty() {
            return Err(FormulaError::new("the formula is empty", 0));
        }
        Ok(alts)
    }

    fn enter_nested(&mut self) -> Result<(), FormulaError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(FormulaError::new("the formula is nested too deeply", self.cur().at()));
        }
        Ok(())
    }

    fn expression(&mut self) -> Result<Node, FormulaError> {
        self.enter_nested()?;
        let res = self.expression_inner();
        self.depth -= 1;
        res
    }

    fn expression_inner(&mut self) -> Result<Node, FormulaError> {
        let test = self.or_expr()?;
        if self.is_p("?") {
            self.i += 1;
            let yes = self.expression()?;
            self.eat(":")?;
            let no = self.expression()?;
            return Ok(Node::Cond {
                test: Box::new(test),
                yes: Box::new(yes),
                no: Box::new(no),
            });
        }
        Ok(test)
    }

    fn or_expr(&mut self) -> Result<Node, FormulaError> {
        let mut parts = vec![self.and_expr()?];
        while self.is_p("||") {
            self.i += 1;
            parts.push(self.and_expr()?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            Node::Or(parts)
        })
    }

    fn and_expr(&mut self) -> Result<Node, FormulaError> {
        let mut parts = vec![self.cmp_expr()?];
        while self.is_p("&&") {
            self.i += 1;
            parts.push(self.cmp_expr()?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            Node::And(parts)
        })
    }

    fn cmp_expr(&mut self) -> Result<Node, FormulaError> {
        let left = self.sum()?;
        if let Tok::Punct { v, .. } = self.cur() {
            if matches!(v.as_str(), ">" | "<" | ">=" | "<=" | "==" | "!=") {
                let op = v.clone();
                self.i += 1;
                if let Tok::Num { v: n, .. } = self.cur() {
                    let num = *n;
                    self.i += 1;
                    return Ok(Node::Cmp {
                        input: Box::new(left),
                        op,
                        n: num,
                    });
                }
                return Err(FormulaError::new("a comparison needs a number on the right", self.cur().at()));
            }
        }
        Ok(left)
    }

    fn sum(&mut self) -> Result<Node, FormulaError> {
        let mut parts = vec![self.postfix()?];
        while self.is_p("+") {
            self.i += 1;
            parts.push(self.postfix()?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            Node::Cat(parts)
        })
    }

    fn postfix(&mut self) -> Result<Node, FormulaError> {
        let mut node = self.primary()?;
        while self.is_p(".") {
            self.i += 1;
            let (name, at) = match self.cur() {
                Tok::Id { v, at } => (v.clone(), *at),
                other => return Err(FormulaError::new("expected a filter name after \".\"", other.at())),
            };
            self.i += 1;
            let args = if self.is_p("(") { self.args()? } else { Args::default() };
            node = Node::Filter {
                input: Box::new(node),
                name,
                args,
                at,
            };
        }
        Ok(node)
    }

    fn primary(&mut self) -> Result<Node, FormulaError> {
        match self.cur().clone() {
            Tok::Str { v, .. } => {
                self.i += 1;
                Ok(Node::Str(v))
            }
            Tok::Punct { ref v, .. } if v == "(" => {
                self.i += 1;
                let e = self.expression()?;
                self.eat(")")?;
                Ok(e)
            }
            Tok::Id { v, at } => {
                self.i += 1;
                let args = if self.is_p("(") { self.args()? } else { Args::default() };
                if v.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()) {
                    Ok(Node::Field { name: v })
                } else {
                    Ok(Node::Call { name: v, args, at })
                }
            }
            Tok::End { at } => Err(FormulaError::new("the formula ended unexpectedly", at)),
            other => Err(FormulaError::new(
                format!("unexpected \"{}\"", other.text_for_err()),
                other.at(),
            )),
        }
    }

    fn args(&mut self) -> Result<Args, FormulaError> {
        self.eat("(")?;
        let mut out = Args::default();
        if self.is_p(")") {
            self.i += 1;
            return Ok(out);
        }
        loop {
            let is_named = matches!(
                (self.toks.get(self.i), self.toks.get(self.i + 1)),
                (Some(Tok::Id { .. }), Some(Tok::Punct { v, .. })) if v == "="
            );
            if is_named {
                let name = match &self.toks[self.i] {
                    Tok::Id { v, .. } => v.clone(),
                    _ => unreachable!(),
                };
                self.i += 2;
                let val = self.arg_value()?;
                if let Some((_, slot)) = out.named.iter_mut().find(|(k, _)| k == &name) {
                    *slot = val;
                } else {
                    out.named.push((name, val));
                }
            } else {
                let val = self.arg_value()?;
                out.pos.push(val);
            }
            if self.is_p(",") {
                self.i += 1;
                continue;
            }
            break;
        }
        self.eat(")")?;
        Ok(out)
    }

    fn arg_value(&mut self) -> Result<ArgVal, FormulaError> {
        self.enter_nested()?;
        let res = self.arg_value_inner();
        self.depth -= 1;
        res
    }

    fn arg_value_inner(&mut self) -> Result<ArgVal, FormulaError> {
        match self.cur().clone() {
            Tok::Num { v, .. } => {
                self.i += 1;
                Ok(ArgVal::Num(v))
            }
            Tok::Str { v, .. } => {
                self.i += 1;
                Ok(ArgVal::Str(v))
            }
            Tok::Re { v, .. } => {
                self.i += 1;
                Ok(ArgVal::Re(v))
            }
            Tok::Punct { ref v, .. } if v == "-" => {
                self.i += 1;
                match self.cur() {
                    Tok::Num { v: n, .. } => {
                        let num = -*n;
                        self.i += 1;
                        Ok(ArgVal::Num(num))
                    }
                    other => Err(FormulaError::new("expected a number after \"-\"", other.at())),
                }
            }
            Tok::Punct { ref v, .. } if v == "[" => {
                self.i += 1;
                let mut arr = Vec::new();
                if !self.is_p("]") {
                    loop {
                        arr.push(self.arg_value()?);
                        if self.is_p(",") {
                            self.i += 1;
                            continue;
                        }
                        break;
                    }
                }
                self.eat("]")?;
                Ok(ArgVal::Array(arr))
            }
            Tok::Punct { v, .. } if matches!(v.as_str(), ">" | "<" | ">=" | "<=" | "==" | "!=") => {
                self.i += 1;
                Ok(ArgVal::Str(v))
            }
            Tok::Id { v, .. } => {
                self.i += 1;
                match v.as_str() {
                    "true" => Ok(ArgVal::Bool(true)),
                    "false" => Ok(ArgVal::Bool(false)),
                    _ => Ok(ArgVal::Str(v)),
                }
            }
            other => Err(FormulaError::new(
                format!("bad argument \"{}\"", other.text_for_err()),
                other.at(),
            )),
        }
    }
}

/// Parse a formula; returns FormulaError (with byte position) when it is not valid.
pub fn compile(source: &str) -> Result<Compiled, FormulaError> {
    if source.encode_utf16().count() > MAX_LENGTH {
        return Err(FormulaError::new(
            format!("the formula is too long ({MAX_LENGTH} characters at most)"),
            MAX_LENGTH as isize,
        ));
    }
    let toks = tokenize(source)?;
    let alternatives = Parser { toks, i: 0, depth: 0 }.formulas()?;
    validate(&alternatives)?;
    Ok(Compiled {
        source: source.to_owned(),
        alternatives,
    })
}

fn validate(alts: &[Node]) -> Result<(), FormulaError> {
    fn walk(n: &Node) -> Result<(), FormulaError> {
        match n {
            Node::Call { name, at, .. } => {
                if function_params(&name.to_ascii_lowercase()).is_none() {
                    return Err(FormulaError::new(format!("unknown function \"{name}\""), *at));
                }
            }
            Node::Filter { input, name, at, .. } => {
                if filter_params(&name.to_ascii_lowercase()).is_none() {
                    return Err(FormulaError::new(format!("unknown filter \".{name}\""), *at));
                }
                walk(input)?;
            }
            Node::Cat(parts) | Node::Or(parts) | Node::And(parts) => {
                for p in parts {
                    walk(p)?;
                }
            }
            Node::Cond { test, yes, no } => {
                walk(test)?;
                walk(yes)?;
                walk(no)?;
            }
            Node::Cmp { input, .. } => walk(input)?,
            Node::Field { .. } | Node::Str(_) => {}
        }
        Ok(())
    }
    for alt in alts {
        walk(alt)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- evaluation context

#[derive(Debug, Clone)]
pub struct FormulaConfig {
    pub skip_words: HashSet<String>,
    pub fold: bool,
    pub unsafe_chars: String,
    pub postfix: String,
}

pub fn formula_config_from_settings(s: &BbtSettings) -> FormulaConfig {
    FormulaConfig {
        skip_words: s
            .skip_words
            .split(',')
            .map(|w| w.trim().to_ascii_lowercase())
            .filter(|w| !w.is_empty())
            .collect(),
        fold: s.citekey_fold,
        unsafe_chars: s.citekey_unsafe_chars.clone(),
        postfix: if valid_postfix(&s.postfix) {
            s.postfix.clone()
        } else {
            "%(a)s".to_owned()
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreatorKind {
    Author,
    Editor,
    Translator,
    Collaborator,
    Any,
}

fn kind_arg(v: Option<&ArgVal>) -> CreatorKind {
    match v {
        Some(ArgVal::Str(s)) => match s.as_str() {
            "author" => CreatorKind::Author,
            "editor" => CreatorKind::Editor,
            "translator" => CreatorKind::Translator,
            "collaborator" => CreatorKind::Collaborator,
            _ => CreatorKind::Any,
        },
        _ => CreatorKind::Any,
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

#[derive(Debug, Clone, Default)]
struct ParsedDate {
    y_upper: String,
    y_lower: String,
    m: String,
    d: String,
    oy_upper: String,
    oy_lower: String,
    om: String,
    od: String,
    h_upper: String,
    m_upper: String,
    s_upper: String,
}

impl ParsedDate {
    fn get(&self, field: &str) -> Option<&str> {
        match field {
            "Y" => Some(&self.y_upper),
            "y" => Some(&self.y_lower),
            "m" => Some(&self.m),
            "d" => Some(&self.d),
            "oY" => Some(&self.oy_upper),
            "oy" => Some(&self.oy_lower),
            "om" => Some(&self.om),
            "od" => Some(&self.od),
            "H" => Some(&self.h_upper),
            "M" => Some(&self.m_upper),
            "S" => Some(&self.s_upper),
            _ => None,
        }
    }
}

fn parse_century(raw: &str) -> Option<String> {
    let s = raw.trim_start_matches(is_js_ws);
    let dlen = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=2).contains(&dlen) {
        return None;
    }
    let digits = &s[..dlen];
    let mut rest = &s[dlen..];
    if rest.len() >= 2 {
        let ord = &rest.as_bytes()[..2];
        if ord.eq_ignore_ascii_case(b"st")
            || ord.eq_ignore_ascii_case(b"nd")
            || ord.eq_ignore_ascii_case(b"rd")
            || ord.eq_ignore_ascii_case(b"th")
        {
            rest = &rest[2..];
        }
    }
    let ws = rest.chars().take_while(|&c| is_js_ws(c)).count();
    if ws == 0 {
        return None;
    }
    let after_ws: String = rest.chars().skip(ws).collect();
    if after_ws.len() >= 7 && after_ws.as_bytes()[..7].eq_ignore_ascii_case(b"century") {
        Some(format!("{digits}xx"))
    } else {
        None
    }
}

fn parse_date(d: &str, orig: &str) -> ParsedDate {
    let mut out = ParsedDate::default();
    let fill = |raw: &str, y_up: &mut String, y_lo: &mut String, mo: &mut String, dy: &mut String| {
        if raw.is_empty() {
            return;
        }
        let norm = normalize_date(raw);
        let Some(parts) = date_parts(&norm) else {
            if let Some(cent) = parse_century(raw) {
                *y_up = cent;
            }
            return;
        };
        *y_up = parts[0].to_string();
        *y_lo = (parts[0] % 100).to_string();
        if let Some(&m) = parts.get(1) {
            *mo = m.to_string();
        }
        if let Some(&day) = parts.get(2) {
            *dy = day.to_string();
        }
    };
    let mut y_u = String::new();
    let mut y_l = String::new();
    let mut m = String::new();
    let mut day = String::new();
    fill(d, &mut y_u, &mut y_l, &mut m, &mut day);
    let mut oy_u = String::new();
    let mut oy_l = String::new();
    let mut om = String::new();
    let mut oday = String::new();
    fill(orig, &mut oy_u, &mut oy_l, &mut om, &mut oday);

    if y_u.is_empty() {
        y_u = oy_u.clone();
        y_l = oy_l.clone();
        m = om.clone();
        day = oday.clone();
    }
    if oy_u.is_empty() {
        oy_u = y_u.clone();
        oy_l = y_l.clone();
        om = m.clone();
        oday = day.clone();
    }
    out.y_upper = y_u;
    out.y_lower = y_l;
    out.m = m;
    out.d = day;
    out.oy_upper = oy_u;
    out.oy_lower = oy_l;
    out.om = om;
    out.od = oday;
    out
}

fn pad_year(year: &str, length: usize) -> String {
    if year.is_empty() {
        return String::new();
    }
    let b = year.as_bytes();
    if let Some(start) = b.iter().position(|c| c.is_ascii_digit()) {
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        let digits = &year[start..end];
        if digits.len() >= length {
            year.to_owned()
        } else {
            let mut out = String::with_capacity(year.len() + length);
            out.push_str(&year[..start]);
            for _ in 0..(length - digits.len()) {
                out.push('0');
            }
            out.push_str(digits);
            out.push_str(&year[end..]);
            out
        }
    } else {
        year.to_owned()
    }
}

fn sprintf_vars(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let b = template.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() && b[i + 1] == b'(' {
            if let Some(close_rel) = template[i + 2..].find(')') {
                let name = &template[i + 2..i + 2 + close_rel];
                if !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                    let after_paren = i + 2 + close_rel + 1;
                    let mut prec: Option<usize> = None;
                    let mut p = after_paren;
                    if p < b.len() && b[p] == b'.' {
                        p += 1;
                        let dstart = p;
                        while p < b.len() && b[p].is_ascii_digit() {
                            p += 1;
                        }
                        if p > dstart {
                            prec = template[dstart..p].parse().ok();
                        } else {
                            p = after_paren;
                        }
                    }
                    if p < b.len() && b[p] == b's' {
                        let val = vars.iter().find(|(k, _)| *k == name).map(|(_, v)| *v).unwrap_or("");
                        if let Some(n) = prec {
                            for ch in val.chars().take(n) {
                                out.push(ch);
                            }
                        } else {
                            out.push_str(val);
                        }
                        i = p + 1;
                        continue;
                    }
                }
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_particles(last_name: &str) -> String {
    let words: Vec<&str> = last_name.split(is_js_ws).filter(|w| !w.is_empty()).collect();
    let mut i = 0;
    while i + 1 < words.len() && words[i].chars().next().is_some_and(is_ll) {
        i += 1;
    }
    words[i..].join(" ")
}

fn strip_outer_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn js_num_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_owned();
    }
    if n == 0.0 {
        return "0".to_owned();
    }
    if n.is_infinite() {
        return if n.is_sign_positive() {
            "Infinity".to_owned()
        } else {
            "-Infinity".to_owned()
        };
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn js_value_to_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                js_num_to_string(n.as_f64().unwrap_or(0.0))
            }
        }
        Some(Value::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_value_to_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

#[derive(Debug, Clone)]
struct CreatorView {
    creator_type: String,
    last_name: String,
    first_name: String,
    name: String,
}

struct PostfixSpec {
    template: String,
    offset: isize,
}

struct Ctx<'a> {
    data: &'a Value,
    cfg: &'a FormulaConfig,
    item_type: String,
    primary: String,
    creators: Vec<CreatorView>,
    extra: ExtraFields,
    date: ParsedDate,
    title: String,
    postfix: PostfixSpec,
    name_template: String,
    name_transliterate: bool,
    name_space: String,
    translit: TranslitMode,
}

impl<'a> Ctx<'a> {
    fn new(data: &'a Value, cfg: &'a FormulaConfig) -> Self {
        let item_type = match data.get("itemType") {
            Some(v) => js_value_to_string(Some(v)),
            None => "undefined".to_owned(),
        };
        let primary = get_schema()
            .item_types
            .iter()
            .find(|t| t.item_type == item_type)
            .and_then(|t| t.creator_types.iter().find(|c| c.primary))
            .map(|c| c.creator_type.clone())
            .unwrap_or_else(|| "author".to_owned());

        let extra_str = data.get("extra").and_then(Value::as_str);
        let extra = parse_extra(extra_str);

        let text_str = |v: Option<&Value>| -> String { v.and_then(Value::as_str).unwrap_or("").to_owned() };
        let creators = data
            .get("creators")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        let obj = v.as_object()?;
                        let ln_raw = match obj.get("lastName") {
                            Some(Value::Null) | None => obj.get("name"),
                            some => some,
                        };
                        let ln = strip_html(strip_outer_quotes(&text_str(ln_raw)))
                            .trim_matches(is_js_ws)
                            .to_owned();
                        let fn_ = strip_html(&text_str(obj.get("firstName")))
                            .trim_matches(is_js_ws)
                            .to_owned();
                        let nm = strip_html(&text_str(obj.get("name")))
                            .trim_matches(is_js_ws)
                            .to_owned();
                        Some(CreatorView {
                            creator_type: text_str(obj.get("creatorType")),
                            last_name: ln,
                            first_name: fn_,
                            name: nm,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let date_str = js_value_to_string(data.get("date"));
        let orig_date = extra.kv.get("originaldate").map(String::as_str).unwrap_or("");
        let date = parse_date(&date_str, orig_date);
        let title = strip_html(&js_value_to_string(data.get("title")));
        let lang = js_value_to_string(data.get("language")).to_ascii_lowercase();
        let translit = if starts_with_german(&lang) {
            TranslitMode::German
        } else {
            TranslitMode::Minimal
        };

        Self {
            data,
            cfg,
            item_type,
            primary,
            creators,
            extra,
            date,
            title,
            postfix: PostfixSpec {
                template: cfg.postfix.clone(),
                offset: 0,
            },
            name_template: "%(f)s".to_owned(),
            name_transliterate: cfg.fold,
            name_space: " ".to_owned(),
            translit,
        }
    }

    fn field(&self, name: &str) -> String {
        if let Some(direct) = self.data.get(name) {
            if let Some(s) = direct.as_str() {
                return strip_html(s);
            }
            if direct.is_number() {
                return strip_html(&js_value_to_string(Some(direct)));
            }
        }
        if let Some(t) = get_schema().item_types.iter().find(|x| x.item_type == self.item_type) {
            let f = t
                .fields
                .iter()
                .find(|x| x.field.eq_ignore_ascii_case(name))
                .or_else(|| {
                    t.fields
                        .iter()
                        .find(|x| x.base_field.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(name)))
                });
            if let Some(field_def) = f {
                if let Some(v) = self.data.get(&field_def.field) {
                    if v.is_string() || v.is_number() {
                        return strip_html(&js_value_to_string(Some(v)));
                    }
                }
                return String::new();
            }
        }
        let lc = name.to_ascii_lowercase();
        if lc == "dateadded" || lc == "datemodified" {
            let key = if lc == "dateadded" { "dateAdded" } else { "dateModified" };
            let raw = js_value_to_string(self.data.get(key));
            return match raw.find(|c| c == ' ' || c == 'T') {
                Some(idx) => raw[..idx].to_owned(),
                None => raw,
            };
        }
        self.extra.kv.get(&norm_label(name)).cloned().unwrap_or_default()
    }

    fn trans(&self, s: &str) -> String {
        transliterate(s, self.translit)
    }

    fn initials(&self, c: &CreatorView, all: bool) -> String {
        if c.first_name.is_empty() {
            return String::new();
        }
        let ini_raw: String = if all {
            c.first_name.chars().filter(|&ch| is_lu(ch) || is_lt(ch)).collect()
        } else {
            c.first_name
                .chars()
                .next()
                .filter(|&ch| is_lu(ch) || is_lt(ch))
                .into_iter()
                .collect()
        };
        self.trans(&ini_raw).chars().filter(|&ch| is_lu(ch)).collect()
    }

    fn name_of(&self, c: &CreatorView, template: &str) -> String {
        let last = if !c.last_name.is_empty() { &c.last_name } else { &c.name };
        let family_parsed = parse_particles(last);
        let family = if family_parsed.is_empty() { last } else { &family_parsed };
        let mut f_val = last.to_owned();
        let mut f_cap_val = family.to_owned();
        let mut g_val = c.first_name.clone();
        let i_cap = self.initials(c, true);
        let i_low = self.initials(c, false);
        if self.name_transliterate {
            f_val = self.trans(&f_val);
            f_cap_val = self.trans(&f_cap_val);
            g_val = self.trans(&g_val);
        }
        let mut name = sprintf_vars(
            template,
            &[
                ("f", &f_val),
                ("F", &f_cap_val),
                ("g", &g_val),
                ("I", &i_cap),
                ("i", &i_low),
            ],
        );
        if !self.name_space.trim_matches(is_js_ws).is_empty() {
            name = collapse_js_ws(&name, &self.name_space);
        }
        name
    }

    fn by_kind(&self, kind: CreatorKind, template: &str) -> Vec<String> {
        let mut author = Vec::new();
        let mut editor = Vec::new();
        let mut translator = Vec::new();
        let mut collaborator = Vec::new();
        for c in &self.creators {
            let name = self.name_of(c, template);
            if name.is_empty() {
                continue;
            }
            match c.creator_type.as_str() {
                "editor" | "seriesEditor" => editor.push(name),
                "translator" => translator.push(name),
                ct if ct == self.primary || ct == "author" => author.push(name),
                _ => collaborator.push(name),
            }
        }
        match kind {
            CreatorKind::Any => {
                if !author.is_empty() {
                    author
                } else if !editor.is_empty() {
                    editor
                } else if !translator.is_empty() {
                    translator
                } else {
                    collaborator
                }
            }
            CreatorKind::Author => author,
            CreatorKind::Editor => editor,
            CreatorKind::Translator => translator,
            CreatorKind::Collaborator => collaborator,
        }
    }

    fn words(&self, title: &str, with_nopunct: bool) -> Vec<String> {
        title_words(
            title,
            &TitleWordOptions {
                skip_words: &self.cfg.skip_words,
                nopunct: with_nopunct,
                fold: self.cfg.fold,
            },
        )
    }
}

fn starts_with_german(lang: &str) -> bool {
    if lang.starts_with("german") || lang.starts_with("deu") {
        return true;
    }
    if let Some(rest) = lang.strip_prefix("de") {
        return rest.is_empty() || !rest.chars().next().unwrap().is_alphanumeric();
    }
    false
}

fn collapse_js_ws(s: &str, sep: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if is_js_ws(ch) {
            if !in_ws {
                out.push_str(sep);
                in_ws = true;
            }
        } else {
            in_ws = false;
            out.push(ch);
        }
    }
    out
}

// ---------------------------------------------------------------- eval helpers & Skip

enum EvalErr {
    Skip,
    Formula(FormulaError),
}

impl From<FormulaError> for EvalErr {
    fn from(e: FormulaError) -> Self {
        Self::Formula(e)
    }
}

type EvalRes = Result<String, EvalErr>;

fn function_params(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "auth" => Some(&["n", "m", "creator", "initials"]),
        "authorsn" => Some(&["n", "creator", "initials", "sep"]),
        "authforeini" => Some(&["creator"]),
        "authorlastforeini" => Some(&["creator"]),
        "authorlast" => Some(&["creator", "initials"]),
        "authorsalpha" => Some(&["creator", "initials", "sep"]),
        "authini" => Some(&["n", "creator", "initials", "sep"]),
        "authorini" => Some(&["creator", "initials", "sep"]),
        "authauthea" => Some(&["creator", "initials", "sep"]),
        "authetal" => Some(&["creator", "initials", "sep"]),
        "authetal2" => Some(&["creator", "initials", "sep"]),
        "authshort" => Some(&["creator", "initials", "sep"]),
        "creatornames" => Some(&["template", "transliterate", "space"]),
        "creators" => Some(&["n", "type", "name", "etal", "sep", "min", "max"]),
        "authors" => Some(&["n", "name", "etal", "sep"]),
        "editors" => Some(&["n", "name", "etal", "sep"]),
        "journal" => Some(&["abbrev"]),
        "firstpage" | "lastpage" | "title" | "shortyear" | "year" | "origyear" | "origdate" | "month"
        | "library" | "zotero" | "pinned" | "inspirehep" => Some(&[]),
        "keyword" => Some(&["n"]),
        "shorttitle" | "veryshorttitle" => Some(&["n", "m"]),
        "date" => Some(&["format"]),
        "type" => Some(&["allowed"]),
        "language" => Some(&["names"]),
        "group" => Some(&["name"]),
        "item" => Some(&["id"]),
        "field" | "getfield" => Some(&["name"]),
        "extra" => Some(&["variable"]),
        "postfix" | "infix" => Some(&["format", "start"]),
        "transliterate" => Some(&["mode"]),
        "creatortypes" => Some(&["match"]),
        _ => None,
    }
}

fn filter_params(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "lower" | "upper" | "discard" | "ascii" | "alphanum" | "nopunctordash" | "clean" | "numeric"
        | "localtime" | "ideographs" | "splitideographs" | "jieba" | "kuromoji" | "pinyin" => Some(&[]),
        "len" => Some(&["relation", "length"]),
        "default" => Some(&["text"]),
        "capitalize" => Some(&["wordstart"]),
        "condense" => Some(&["sep"]),
        "prefix" => Some(&["prefix"]),
        "postfix" => Some(&["postfix"]),
        "abbr" => Some(&["chars"]),
        "nopunct" => Some(&["dash"]),
        "skipwords" => Some(&["nopunct"]),
        "select" | "substring" => Some(&["start", "n"]),
        "transliterate" | "fold" => Some(&["mode"]),
        "replace" => Some(&["find", "replace"]),
        "match" => Some(&["match", "clean"]),
        "find" => Some(&["match", "passthrough"]),
        "formatdate" => Some(&["format"]),
        "acronym" => Some(&["list", "reload", "passthrough"]),
        _ => None,
    }
}

fn bind_args(params: &[&str], args: &Args, at: isize, what: &str) -> Result<Vec<Option<ArgVal>>, FormulaError> {
    let mut out: Vec<Option<ArgVal>> = args.pos.iter().cloned().map(Some).collect();
    for (k, v) in &args.named {
        let Some(idx) = params.iter().position(|&p| p == k) else {
            return Err(FormulaError::new(format!("{what} has no parameter \"{k}\""), at));
        };
        if out.len() <= idx {
            out.resize(idx + 1, None);
        }
        out[idx] = Some(v.clone());
    }
    Ok(out)
}

fn arg_ref(a: &[Option<ArgVal>], idx: usize) -> Option<&ArgVal> {
    a.get(idx).and_then(|o| o.as_ref())
}

fn char_slice(s: &str, start: f64, len: Option<usize>) -> String {
    let chars: Vec<char> = s.chars().collect();
    let total = chars.len() as isize;
    let st = if start.is_nan() {
        0
    } else if start < 0.0 {
        (total + (start.trunc() as isize)).max(0) as usize
    } else {
        (start.trunc() as usize).min(chars.len())
    };
    let end = match len {
        Some(l) => st.saturating_add(l).min(chars.len()),
        None => chars.len(),
    };
    if st >= end {
        String::new()
    } else {
        chars[st..end].iter().collect()
    }
}

fn char_take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn cap_first(w: &str) -> String {
    let mut chars = w.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(w.len());
    for uc in first.to_uppercase() {
        out.push(uc);
    }
    out.push_str(chars.as_str());
    out
}

fn flatten_strings(a: &[Option<ArgVal>]) -> Vec<String> {
    let mut out = Vec::new();
    fn push_val(v: &ArgVal, out: &mut Vec<String>) {
        match v {
            ArgVal::Array(arr) => {
                for el in arr {
                    out.push(el.as_str());
                }
            }
            other => out.push(other.as_str()),
        }
    }
    for slot in a.iter().flatten() {
        push_val(slot, &mut out);
    }
    out
}

fn tmpl_with_ini(c: &Ctx<'_>, ini: bool) -> String {
    if ini {
        format!("{}%(I)s", c.name_template)
    } else {
        c.name_template.clone()
    }
}

fn eval_call(c: &mut Ctx<'_>, name: &str, args: &Args, at: isize) -> EvalRes {
    let lc = name.to_ascii_lowercase();
    let params = function_params(&lc).ok_or_else(|| FormulaError::new(format!("unknown function \"{name}\""), at))?;
    let a = bind_args(params, args, at, name)?;

    match lc.as_str() {
        "auth" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(0.0);
            let m = arg_ref(&a, 1).map(ArgVal::as_num).unwrap_or(1.0);
            let creator = kind_arg(arg_ref(&a, 2));
            let initials = arg_ref(&a, 3).is_some_and(ArgVal::as_bool);
            let family = if n != 0.0 && !n.is_nan() {
                replace_fg_precision(&c.name_template, n)
            } else {
                c.name_template.clone()
            };
            let t = if initials { format!("{family}%(I)s") } else { family };
            let list = c.by_kind(creator, &t);
            if m.is_finite() && m >= 1.0 && m.fract() == 0.0 {
                let idx = (m as usize).saturating_sub(1);
                Ok(list.get(idx).cloned().unwrap_or_default())
            } else {
                Ok(String::new())
            }
        }
        "authorsn" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(0.0);
            let creator = kind_arg(arg_ref(&a, 1));
            let initials = arg_ref(&a, 2).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 3).map(ArgVal::as_str).unwrap_or_else(|| " ".to_owned());
            let mut list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            if n > 0.0 && !n.is_nan() && (n as usize) < list.len() {
                list.truncate(n as usize);
                list.push("EtAl".to_owned());
            }
            Ok(list.join(&sep))
        }
        "authforeini" => {
            let creator = kind_arg(arg_ref(&a, 0));
            Ok(c.by_kind(creator, "%(I)s").into_iter().next().unwrap_or_default())
        }
        "authorlastforeini" => {
            let creator = kind_arg(arg_ref(&a, 0));
            Ok(c.by_kind(creator, "%(I)s").pop().unwrap_or_default())
        }
        "authorlast" => {
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            Ok(c.by_kind(creator, &tmpl_with_ini(c, initials)).pop().unwrap_or_default())
        }
        "authorsalpha" => {
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 2).map(ArgVal::as_str).unwrap_or_else(|| " ".to_owned());
            let t = if initials { "%(F)s%(I)s" } else { "%(F)s" };
            let list = c.by_kind(creator, t);
            if list.is_empty() {
                Ok(String::new())
            } else if list.len() == 1 {
                Ok(char_take(&list[0], 3))
            } else if list.len() <= 4 {
                Ok(list.iter().map(|x| char_take(x, 1)).collect::<Vec<_>>().join(&sep))
            } else {
                Ok(format!(
                    "{}+",
                    list.iter().take(3).map(|x| char_take(x, 1)).collect::<Vec<_>>().join(&sep)
                ))
            }
        }
        "authini" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(0.0);
            let creator = kind_arg(arg_ref(&a, 1));
            let initials = arg_ref(&a, 2).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 3).map(ArgVal::as_str).unwrap_or_else(|| ".".to_owned());
            let list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            let mapped: Vec<String> = list
                .into_iter()
                .map(|x| if n != 0.0 && !n.is_nan() && n > 0.0 { char_take(&x, n as usize) } else { x })
                .collect();
            Ok(mapped.join(&sep))
        }
        "authorini" => {
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 2).map(ArgVal::as_str).unwrap_or_else(|| ".".to_owned());
            let list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            if list.is_empty() {
                return Ok(String::new());
            }
            let first = char_take(&list[0], 5);
            let rest: String = list[1..].iter().map(|x| char_take(x, 1)).collect::<Vec<_>>().join(&sep);
            Ok(format!("{first}{sep}{rest}"))
        }
        "authauthea" => {
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 2).map(ArgVal::as_str).unwrap_or_else(|| ".".to_owned());
            let list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            let mut parts: Vec<String> = list.iter().take(2).cloned().collect();
            if list.len() > 2 {
                parts.push("ea".to_owned());
            }
            Ok(parts.join(&sep))
        }
        "authetal" | "authetal2" => {
            let default_sep = if lc == "authetal" { " " } else { "." };
            let etal_word = if lc == "authetal" { "EtAl" } else { "etal" };
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 2)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| default_sep.to_owned());
            let list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            if list.is_empty() {
                Ok(String::new())
            } else if list.len() == 2 {
                Ok(list.join(&sep))
            } else {
                let mut parts = vec![list[0].clone()];
                if list.len() > 1 {
                    parts.push(etal_word.to_owned());
                }
                Ok(parts.join(&sep))
            }
        }
        "authshort" => {
            let creator = kind_arg(arg_ref(&a, 0));
            let initials = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            let sep = arg_ref(&a, 2).map(ArgVal::as_str).unwrap_or_else(|| ".".to_owned());
            let list = c.by_kind(creator, &tmpl_with_ini(c, initials));
            if list.is_empty() {
                Ok(String::new())
            } else if list.len() == 1 {
                Ok(list[0].clone())
            } else {
                let head = list.iter().take(3).map(|x| char_take(x, 1)).collect::<Vec<_>>().join(&sep);
                Ok(if list.len() > 3 { format!("{head}+") } else { head })
            }
        }
        "creatornames" => {
            if let Some(t) = arg_ref(&a, 0) {
                c.name_template = t.as_str();
            }
            if let Some(tr) = arg_ref(&a, 1) {
                c.name_transliterate = tr.as_bool();
            }
            if let Some(sp) = arg_ref(&a, 2) {
                c.name_space = sp.as_str();
            }
            Ok(String::new())
        }
        "creators" => eval_creators(
            c,
            arg_ref(&a, 0),
            arg_ref(&a, 1),
            arg_ref(&a, 2),
            arg_ref(&a, 3),
            arg_ref(&a, 4),
            arg_ref(&a, 5),
            arg_ref(&a, 6),
        ),
        "authors" => {
            let primary_spec = ArgVal::Array(vec![ArgVal::Array(vec![ArgVal::Str("primary".to_owned())])]);
            eval_creators(
                c,
                arg_ref(&a, 0),
                Some(&primary_spec),
                arg_ref(&a, 1),
                arg_ref(&a, 2),
                arg_ref(&a, 3),
                None,
                None,
            )
        }
        "editors" => {
            let ed_spec = ArgVal::Str("editor".to_owned());
            eval_creators(
                c,
                arg_ref(&a, 0),
                Some(&ed_spec),
                arg_ref(&a, 1),
                arg_ref(&a, 2),
                arg_ref(&a, 3),
                None,
                None,
            )
        }
        "journal" => {
            let abbrev = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "abbrev+auto".to_owned());
            if abbrev == "off" || abbrev == "full" {
                Ok(c.field("publicationTitle"))
            } else {
                let abbr = c.field("journalAbbreviation");
                if abbr.is_empty() {
                    Ok(c.field("publicationTitle"))
                } else {
                    Ok(abbr)
                }
            }
        }
        "firstpage" => {
            let pages = c.field("pages");
            Ok(pages.split(|ch: char| ch == '-' || ch == ',' || ch == '–' || is_js_ws(ch)).next().unwrap_or("").to_owned())
        }
        "lastpage" => {
            let pages = c.field("pages");
            Ok(pages.split(|ch: char| ch == '-' || ch == ',' || ch == '–' || is_js_ws(ch)).last().unwrap_or("").to_owned())
        }
        "keyword" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(0.0);
            let mut tags: Vec<String> = c
                .data
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.get("tag").and_then(Value::as_str).map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            tags.sort();
            if n.is_finite() && n >= 0.0 && n.fract() == 0.0 {
                Ok(tags.get(n as usize).cloned().unwrap_or_default())
            } else {
                Ok(String::new())
            }
        }
        "shorttitle" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(3.0);
            let m = arg_ref(&a, 1).map(ArgVal::as_num).unwrap_or(0.0);
            let words = c.words(&c.title, true);
            Ok(slice_words_title(&words, n, m))
        }
        "veryshorttitle" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(1.0);
            let m = arg_ref(&a, 1).map(ArgVal::as_num).unwrap_or(0.0);
            let words = c.words(&c.title, true);
            Ok(slice_words_title(&words, n, m))
        }
        "title" => Ok(c.words(&c.title, true).join(" ")),
        "shortyear" => Ok(format_date(&c.date, "%y")?),
        "year" => Ok(pad_year(&format_date(&c.date, "%-Y")?, 2)),
        "date" => {
            let fmt = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "%Y-%m-%d".to_owned());
            Ok(format_date(&c.date, &fmt)?)
        }
        "origyear" => Ok(pad_year(&format_date(&c.date, "%-oY")?, 2)),
        "origdate" => Ok(format_date(&c.date, "%oY-%om-%od")?),
        "month" => {
            let m = c.date.m.parse::<usize>().ok().filter(|&m| (1..=12).contains(&m));
            Ok(m.map(|idx| MONTHS[idx - 1].to_owned()).unwrap_or_default())
        }
        "type" => {
            let allowed: Vec<String> = flatten_strings(&a).into_iter().map(|s| s.to_ascii_lowercase()).collect();
            if allowed.is_empty() {
                return Ok(c.item_type.clone());
            }
            if !allowed.iter().any(|x| x == &c.item_type.to_ascii_lowercase()) {
                return Err(EvalErr::Skip);
            }
            Ok(String::new())
        }
        "language" => {
            let want: Vec<String> = flatten_strings(&a).into_iter().map(|s| s.to_ascii_lowercase()).collect();
            let lang = js_value_to_string(c.data.get("language")).to_ascii_lowercase();
            let ok = want.iter().any(|w| {
                lang == *w
                    || lang
                        .strip_prefix(w.as_str())
                        .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
            });
            if !ok {
                return Err(EvalErr::Skip);
            }
            Ok(String::new())
        }
        "library" | "pinned" => Ok(String::new()),
        "group" | "inspirehep" => Err(EvalErr::Skip),
        "item" => Ok(js_value_to_string(c.data.get("key"))),
        "field" | "getfield" => {
            let fname = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "undefined".to_owned());
            Ok(c.field(&fname))
        }
        "zotero" => {
            c.postfix = PostfixSpec {
                template: "-%(n)s".to_owned(),
                offset: 0,
            };
            let author = c.by_kind(CreatorKind::Any, "%(f)s").into_iter().next().unwrap_or_default();
            let y = &c.date.y_upper;
            let word = first_alnum_word_gt3(&c.title);
            let t = if word.is_empty() {
                String::new()
            } else {
                let mut chars = word.chars();
                let first = chars.next().unwrap();
                let mut s = String::with_capacity(word.len());
                for uc in first.to_uppercase() {
                    s.push(uc);
                }
                for lc in chars.flat_map(char::to_lowercase) {
                    s.push(lc);
                }
                s
            };
            Ok(format!("{author}{t}{y}"))
        }
        "extra" => {
            let var = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "undefined".to_owned())
                .to_ascii_lowercase();
            for n in var
                .trim_matches(is_js_ws)
                .split('/')
                .map(|s| s.trim_matches(is_js_ws))
                .filter(|s| !s.is_empty())
            {
                let tex_name = n.strip_prefix("tex.").unwrap_or(n);
                if let Some(tf) = c.extra.get_tex(tex_name) {
                    return Ok(tf.value.clone());
                }
                if let Some(kv) = c.extra.kv.get(&norm_label(n)) {
                    return Ok(kv.clone());
                }
            }
            Ok(String::new())
        }
        "postfix" | "infix" => {
            let format = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "%(a)s".to_owned());
            let offset = match arg_ref(&a, 1) {
                None => 0,
                Some(ArgVal::Num(n)) => *n as isize,
                Some(other) => postfix_start(&other.as_str()),
            };
            c.postfix = PostfixSpec { template: format, offset };
            Ok(if lc == "infix" {
                MARK.to_string()
            } else {
                String::new()
            })
        }
        "transliterate" => {
            let mode = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default();
            c.translit = if mode == "german" || mode == "de" {
                TranslitMode::German
            } else {
                TranslitMode::Minimal
            };
            Ok(String::new())
        }
        "creatortypes" => {
            let items: Vec<String> = c
                .creators
                .iter()
                .map(|x| format!("{}{}", if !x.name.is_empty() { 1 } else { 2 }, x.creator_type))
                .collect();
            let list = format!("{}:{}", c.item_type, items.join(","));
            if let Some(ArgVal::Re(re)) = arg_ref(&a, 0) {
                if !re.is_match(&list) {
                    return Err(EvalErr::Skip);
                }
                Ok(String::new())
            } else {
                Ok(list)
            }
        }
        _ => Err(EvalErr::Formula(FormulaError::new(
            format!("unknown function \"{name}\""),
            at,
        ))),
    }
}

fn replace_fg_precision(template: &str, n: f64) -> String {
    let n_str = js_num_to_string(n);
    let mut out = String::with_capacity(template.len() + 8);
    let b = template.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() && b[i + 1] == b'(' {
            if let Some(close_rel) = template[i + 2..].find(')') {
                let inner = &template[i + 2..i + 2 + close_rel];
                let after = i + 2 + close_rel + 1;
                if after < b.len()
                    && (b[after] == b's' || b[after] == b'S')
                    && inner.bytes().next().is_some_and(|ch| matches!(ch, b'f' | b'F' | b'g' | b'G'))
                    && inner.bytes().skip(1).all(|ch| ch == b'_' || ch.is_ascii_alphabetic())
                {
                    out.push_str(&format!("%({inner}).{n_str}s"));
                    i = after + 1;
                    continue;
                }
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn slice_words_title(words: &[String], n: f64, m: f64) -> String {
    let end = if n.is_nan() || n <= 0.0 {
        0
    } else {
        (n.trunc() as usize).min(words.len())
    };
    let cap_n = if m.is_nan() || m <= 0.0 { 0 } else { m.trunc() as usize };
    words[..end]
        .iter()
        .enumerate()
        .map(|(i, w)| if i < cap_n { cap_first(w) } else { w.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

fn first_alnum_word_gt3(s: &str) -> String {
    let mut cur = String::new();
    for ch in s.chars() {
        if is_ln(ch) {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.chars().count() > 3 {
                return cur;
            }
            cur.clear();
        }
    }
    if cur.chars().count() > 3 { cur } else { String::new() }
}

fn postfix_start(start: &str) -> isize {
    let mut n = 0isize;
    let a = b'A' as isize + 1;
    for b in start.to_ascii_uppercase().bytes() {
        if b.is_ascii_uppercase() {
            n = n.saturating_mul(26).saturating_add(b as isize - a);
        }
    }
    n
}

#[allow(clippy::too_many_arguments)]
fn eval_creators(
    c: &Ctx<'_>,
    n_in: Option<&ArgVal>,
    type_in: Option<&ArgVal>,
    name_in: Option<&ArgVal>,
    etal_in: Option<&ArgVal>,
    sep_in: Option<&ArgVal>,
    min_in: Option<&ArgVal>,
    max_in: Option<&ArgVal>,
) -> EvalRes {
    let name_s = name_in.map(ArgVal::as_str).unwrap_or_default();
    let template = if name_s.is_empty() {
        c.name_template.as_str()
    } else {
        name_s.as_str()
    };
    let mut etal = etal_in.map(ArgVal::as_str).unwrap_or_default();
    let types: Vec<&str> = c.creators.iter().map(|x| x.creator_type.as_str()).collect();
    let mut include: Vec<String> = Vec::new();
    let mut exclude: Vec<String> = Vec::new();
    let resolve = |t: &str| -> String {
        if t == "*" {
            types.first().copied().unwrap_or("").to_owned()
        } else if t == "primary" {
            c.primary.clone()
        } else {
            t.to_owned()
        }
    };

    let default_spec = ArgVal::Array(vec![ArgVal::Array(vec![
        ArgVal::Str("primary".to_owned()),
        ArgVal::Str("editor".to_owned()),
        ArgVal::Str("translator".to_owned()),
        ArgVal::Str("*".to_owned()),
    ])]);
    let spec = match type_in {
        None => &default_spec,
        Some(ArgVal::Str(s)) if s.is_empty() => &default_spec,
        Some(other) => other,
    };
    match spec {
        ArgVal::Str(s) => include.push(resolve(s)),
        ArgVal::Array(arr) => {
            for t in arr {
                let picked = match t {
                    ArgVal::Array(sub) => sub
                        .iter()
                        .map(|x| resolve(&x.as_str()))
                        .find(|x| types.contains(&x.as_str())),
                    other => Some(other.as_str()),
                };
                let Some(s) = picked else {
                    continue;
                };
                if s.is_empty() {
                    continue;
                }
                if let Some(stripped) = s.strip_prefix('-') {
                    exclude.push(stripped.to_owned());
                } else {
                    include.push(s);
                }
            }
        }
        _ => return Err(EvalErr::Formula(FormulaError::new("the formula could not be evaluated: bad type spec", -1))),
    }

    let mut list: Vec<String> = c
        .creators
        .iter()
        .filter(|x| include.is_empty() || include.iter().any(|inc| inc == &x.creator_type))
        .filter(|x| exclude.is_empty() || !exclude.iter().any(|exc| exc == &x.creator_type))
        .map(|x| c.name_of(x, template))
        .collect();

    let min_v = min_in.map(ArgVal::as_num).unwrap_or(0.0);
    let max_v = max_in.map(ArgVal::as_num).unwrap_or(0.0);
    if (min_v != 0.0 && !min_v.is_nan() && (list.len() as f64) < min_v)
        || (max_v != 0.0 && !max_v.is_nan() && (list.len() as f64) > max_v)
    {
        return Err(EvalErr::Skip);
    }

    let sep = sep_in.map(ArgVal::as_str).unwrap_or_else(|| " ".to_owned());
    let n_is_truthy = match n_in {
        None => false,
        Some(ArgVal::Num(v)) => *v != 0.0 && !v.is_nan(),
        Some(other) => other.as_bool(),
    };
    if !n_is_truthy {
        etal.clear();
    } else {
        let (r_start, r_end) = match n_in {
            Some(ArgVal::Array(arr)) => {
                let a = arr.first().map(ArgVal::as_num).unwrap_or(1.0);
                let b = arr.get(1).map(ArgVal::as_num).unwrap_or(f64::NAN);
                etal.clear();
                (a, b)
            }
            Some(other) => {
                let n = other.as_num();
                if n.is_finite() && (n as usize) >= list.len() {
                    etal.clear();
                }
                (1.0, n)
            }
            None => (1.0, 0.0),
        };
        let s_idx = if r_start.is_nan() || r_start < 1.0 {
            0
        } else {
            (r_start.trunc() as usize).saturating_sub(1).min(list.len())
        };
        let e_idx = if r_end.is_nan() || r_end < 0.0 {
            0
        } else {
            (r_end.trunc() as usize).min(list.len())
        };
        if s_idx >= e_idx {
            list.clear();
        } else {
            list = list[s_idx..e_idx].to_vec();
        }
        if !etal.is_empty() && etal.bytes().all(|b| b.is_ascii_alphabetic()) {
            etal = format!("{sep}{etal}");
        }
    }
    Ok(format!("{}{etal}", list.join(&sep)))
}

fn format_date(date: &ParsedDate, format: &str) -> Result<String, FormulaError> {
    if date.y_upper.is_empty() && date.oy_upper.is_empty() {
        return Ok(String::new());
    }
    // Split on (%-?o?[a-z]|%%) case-insensitive
    let mut parts: Vec<(bool, String)> = Vec::new();
    let mut last = 0;
    let b = format.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() {
            if b[i + 1] == b'%' {
                parts.push((false, format[last..i].to_owned()));
                parts.push((true, "%%".to_owned()));
                i += 2;
                last = i;
                continue;
            }
            let mut p = i + 1;
            if p < b.len() && b[p] == b'-' {
                p += 1;
            }
            if p < b.len() && (b[p] == b'o' || b[p] == b'O') {
                p += 1;
            }
            if p < b.len() && b[p].is_ascii_alphabetic() {
                parts.push((false, format[last..i].to_owned()));
                parts.push((true, format[i..p + 1].to_owned()));
                i = p + 1;
                last = i;
                continue;
            }
        }
        let ch = format[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    parts.push((false, format[last..].to_owned()));

    let mut mapped: Vec<Option<String>> = Vec::with_capacity(parts.len());
    for (is_spec, spec) in parts {
        if !is_spec {
            mapped.push(Some(spec));
            continue;
        }
        if spec == "%%" {
            mapped.push(Some("%".to_owned()));
            continue;
        }
        let pad = !spec.as_bytes().get(1).is_some_and(|&c| c == b'-');
        let field = if pad { &spec[1..] } else { &spec[2..] };
        let Some(val) = date.get(field) else {
            let q = serde_json::to_string(&spec).unwrap_or_else(|_| format!("{spec:?}"));
            return Err(FormulaError::new(format!("date format: unsupported {q}"), -1));
        };
        if val.is_empty() {
            mapped.push(None);
        } else if pad {
            let w = if field == "Y" || field == "oY" { 4 } else { 2 };
            mapped.push(Some(pad_year(val, w)));
        } else {
            mapped.push(Some(val.to_owned()));
        }
    }

    let mut keep = true;
    let mut out = String::new();
    for (idx, item) in mapped.iter().enumerate() {
        if idx % 2 == 0 {
            let next_ok = mapped.get(idx + 1).and_then(|o| o.as_ref()).is_some_and(|s| !s.is_empty());
            keep = keep && next_ok;
        } else {
            keep = keep && item.as_ref().is_some_and(|s| !s.is_empty());
        }
        if keep {
            if let Some(s) = item {
                out.push_str(s);
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- filters

fn len_of(s: &str) -> usize {
    s.chars().filter(|&c| !is_js_ws(c) && c != MARK).count()
}

fn len_test(input: &str, rel: &str, n: f64) -> EvalRes {
    let l = len_of(input) as f64;
    let ok = match rel {
        "<" => l < n,
        "<=" => l <= n,
        "==" => l == n,
        "!=" => l != n,
        ">=" => l >= n,
        ">" => l > n,
        _ => return Err(EvalErr::Formula(FormulaError::new(format!("unexpected length comparison {rel}"), -1))),
    };
    if !ok {
        return Err(EvalErr::Skip);
    }
    Ok(input.to_owned())
}

fn esc_re(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        if "\\.*+?^${}()|[]".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn clean_text(c: &Ctx<'_>, s: &str, spaces: bool) -> String {
    let tr = c.trans(s);
    let mut out = String::with_capacity(tr.len());
    for ch in tr.chars() {
        if matches!(
            ch,
            '\\' | '"' | '#' | '%' | '\'' | '(' | ')' | ',' | '=' | '{' | '}' | '~' | '\u{FFFD}'
        ) || (!spaces && is_js_ws(ch))
        {
            continue;
        }
        out.push(ch);
    }
    out.trim_matches(is_js_ws).to_owned()
}

fn eval_filter(c: &Ctx<'_>, input: &str, name: &str, args: &Args, at: isize) -> EvalRes {
    let lc = name.to_ascii_lowercase();
    let params = filter_params(&lc).ok_or_else(|| FormulaError::new(format!("unknown filter \".{name}\""), at))?;
    let a = bind_args(params, args, at, &format!(".{name}"))?;

    match lc.as_str() {
        "lower" => Ok(input.to_lowercase()),
        "upper" => Ok(input.to_uppercase()),
        "len" => {
            let rel = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_else(|| ">".to_owned());
            let n = arg_ref(&a, 1).map(ArgVal::as_num).unwrap_or(0.0);
            len_test(input, &rel, n)
        }
        "default" => {
            if !input.is_empty() {
                Ok(input.to_owned())
            } else {
                Ok(arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default())
            }
        }
        "discard" => Ok(String::new()),
        "capitalize" => {
            if let Some(ArgVal::Re(re)) = arg_ref(&a, 0) {
                Ok(re.replace_upper(input))
            } else {
                // /((?<=^|\s)[a-z])/g
                let mut out = String::with_capacity(input.len());
                let mut prev_ws = true;
                for ch in input.chars() {
                    if prev_ws && ch.is_ascii_lowercase() {
                        out.push(ch.to_ascii_uppercase());
                    } else {
                        out.push(ch);
                    }
                    prev_ws = is_js_ws(ch);
                }
                Ok(out)
            }
        }
        "condense" => {
            let sep = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default();
            Ok(collapse_js_ws(input, &sep))
        }
        "prefix" => {
            let p = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default();
            if !input.is_empty() && !p.is_empty() {
                Ok(format!("{p}{input}"))
            } else {
                Ok(input.to_owned())
            }
        }
        "postfix" => {
            let p = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default();
            if !input.is_empty() && !p.is_empty() {
                Ok(format!("{input}{p}"))
            } else {
                Ok(input.to_owned())
            }
        }
        "abbr" => {
            let n = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(1.0);
            let take = if n.is_nan() || n <= 0.0 { 0 } else { n.trunc() as usize };
            Ok(input
                .split(is_js_ws)
                .filter(|w| !w.is_empty())
                .map(|w| char_take(w, take))
                .collect::<Vec<_>>()
                .join(""))
        }
        "ascii" => {
            let filtered: String = input
                .chars()
                .filter(|&ch| (' '..='~').contains(&ch))
                .collect();
            Ok(filtered
                .split(is_js_ws)
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .trim_matches(is_js_ws)
                .to_owned())
        }
        "alphanum" => {
            let filtered: String = input.chars().filter(|&ch| is_ln(ch)).collect();
            Ok(filtered
                .split(is_js_ws)
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .trim_matches(is_js_ws)
                .to_owned())
        }
        "nopunct" => {
            let d = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_else(|| "-".to_owned());
            Ok(nopunct(input, &d))
        }
        "nopunctordash" => Ok(nopunct(input, "")),
        "skipwords" => {
            let np = arg_ref(&a, 0).is_some_and(ArgVal::as_bool);
            Ok(title_words(
                input,
                &TitleWordOptions {
                    skip_words: &c.cfg.skip_words,
                    nopunct: np,
                    fold: c.cfg.fold,
                },
            )
            .join(" "))
        }
        "select" => {
            let values: Vec<&str> = input.split(is_js_ws).filter(|w| !w.is_empty()).collect();
            let mut start = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(1.0);
            if start == 0.0 {
                start = 1.0;
            }
            let total = values.len() as isize;
            let s_idx = if start.is_nan() {
                0
            } else if start < 0.0 {
                (total + (start.trunc() as isize)).max(0) as usize
            } else {
                ((start.trunc() as usize).saturating_sub(1)).min(values.len())
            };
            let e_idx = match arg_ref(&a, 1) {
                Some(nv) => {
                    let count = nv.as_num();
                    if count.is_nan() {
                        s_idx
                    } else {
                        let k = count.max(1.0).trunc() as usize;
                        s_idx.saturating_add(k).min(values.len())
                    }
                }
                None => values.len(),
            };
            if s_idx >= e_idx {
                Ok(String::new())
            } else {
                Ok(values[s_idx..e_idx].join(" "))
            }
        }
        "substring" => {
            let start = arg_ref(&a, 0).map(ArgVal::as_num).unwrap_or(1.0);
            let s0 = if start.is_nan() { 0.0 } else { start - 1.0 };
            let len = match arg_ref(&a, 1) {
                Some(nv) => {
                    let l = nv.as_num();
                    if l.is_nan() || l <= 0.0 {
                        Some(0)
                    } else {
                        Some(l.trunc() as usize)
                    }
                }
                None => None,
            };
            Ok(char_slice(input, s0.max(0.0), len))
        }
        "clean" => Ok(clean_text(c, input, true)),
        "transliterate" | "fold" => {
            let mode = arg_ref(&a, 0).map(ArgVal::as_str).unwrap_or_default();
            let m = if mode == "german" || mode == "de" {
                TranslitMode::German
            } else {
                c.translit
            };
            Ok(transliterate(input, m))
        }
        "replace" => {
            let Some(find) = arg_ref(&a, 0) else {
                return Ok(input.to_owned());
            };
            let rep = arg_ref(&a, 1).map(ArgVal::as_str).unwrap_or_default();
            let re_owned;
            let re = match find {
                ArgVal::Re(r) => r,
                other => {
                    let pat = other.as_str();
                    if pat.is_empty() {
                        return Ok(input.to_owned());
                    }
                    re_owned = FormulaRegex::compile(&esc_re(&pat), "ig")
                        .map_err(|e| FormulaError::new(format!("bad regular expression: {e}"), at))?;
                    &re_owned
                }
            };
            Ok(re.replace(input, &rep))
        }
        "match" => {
            let cl = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            eval_filter_match(c, input, arg_ref(&a, 0), cl, at)
        }
        "find" => {
            let pass = arg_ref(&a, 1).is_some_and(ArgVal::as_bool);
            match eval_filter_match(c, input, arg_ref(&a, 0), false, at) {
                Ok(v) => Ok(v),
                Err(EvalErr::Skip) => Ok(if pass { input.to_owned() } else { String::new() }),
                Err(e) => Err(e),
            }
        }
        "numeric" => {
            let t = input.trim_start_matches(is_js_ws);
            let mut chars = t.chars().peekable();
            if matches!(chars.peek(), Some('+' | '-')) {
                chars.next();
            }
            if chars.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                Ok(input.to_owned())
            } else {
                Ok(String::new())
            }
        }
        "formatdate" => {
            let fmt = arg_ref(&a, 0)
                .map(ArgVal::as_str)
                .unwrap_or_else(|| "%Y-%m-%d".to_owned());
            let d = parse_date(input, "");
            Ok(format_date(&d, &fmt)?)
        }
        "localtime" => {
            let b = input.as_bytes();
            let valid = (b.len() == 19 || (b.len() == 20 && b[19] == b'Z'))
                && b[0..4].iter().all(|c| c.is_ascii_digit())
                && b[4] == b'-'
                && b[5..7].iter().all(|c| c.is_ascii_digit())
                && b[7] == b'-'
                && b[8..10].iter().all(|c| c.is_ascii_digit())
                && (b[10] == b' ' || b[10] == b'T')
                && b[11..13].iter().all(|c| c.is_ascii_digit())
                && b[13] == b':'
                && b[14..16].iter().all(|c| c.is_ascii_digit())
                && b[16] == b':'
                && b[17..19].iter().all(|c| c.is_ascii_digit());
            if !valid {
                return Ok(String::new());
            }
            let mo: u32 = input[5..7].parse().unwrap_or(0);
            let dy: u32 = input[8..10].parse().unwrap_or(0);
            let hr: u32 = input[11..13].parse().unwrap_or(99);
            let mn: u32 = input[14..16].parse().unwrap_or(99);
            let sc: u32 = input[17..19].parse().unwrap_or(99);
            if !(1..=12).contains(&mo) || !(1..=31).contains(&dy) || hr > 23 || mn > 59 || sc > 59 {
                return Err(EvalErr::Formula(FormulaError::new(
                    "the formula could not be evaluated: Invalid time value",
                    at,
                )));
            }
            Ok(format!("{} {}", &input[..10], &input[11..19]))
        }
        "acronym" => {
            let pass = arg_ref(&a, 2).is_some_and(ArgVal::as_bool);
            Ok(if pass { input.to_owned() } else { String::new() })
        }
        "ideographs" | "splitideographs" | "jieba" | "kuromoji" | "pinyin" => Ok(input.to_owned()),
        _ => Err(EvalErr::Formula(FormulaError::new(
            format!("unknown filter \".{name}\""),
            at,
        ))),
    }
}

fn eval_filter_match(c: &Ctx<'_>, input: &str, match_arg: Option<&ArgVal>, clean: bool, at: isize) -> EvalRes {
    let Some(ma) = match_arg else {
        return Ok(input.to_owned());
    };
    let cleaned_input;
    let subject = if clean {
        cleaned_input = clean_text(c, input, true);
        cleaned_input.as_str()
    } else {
        input
    };
    let re_owned;
    let re = match ma {
        ArgVal::Re(r) => r,
        other => {
            let pat_raw = other.as_str();
            if pat_raw.is_empty() {
                return Ok(input.to_owned());
            }
            let pat = if clean { clean_text(c, &pat_raw, true) } else { pat_raw };
            re_owned = FormulaRegex::compile(&esc_re(&pat), "i")
                .map_err(|e| FormulaError::new(format!("bad regular expression: {e}"), at))?;
            &re_owned
        }
    };
    let chars: Vec<char> = subject.chars().collect();
    if re.global {
        let matches = re.find_all(&chars);
        if matches.is_empty() {
            return Err(EvalErr::Skip);
        }
        let strs: Vec<String> = matches
            .into_iter()
            .map(|caps| {
                let (s, e) = caps[0].unwrap();
                chars[s..e].iter().collect()
            })
            .collect();
        Ok(strs.join(" "))
    } else {
        let Some(caps) = re.find_first(&chars) else {
            return Err(EvalErr::Skip);
        };
        if caps.len() <= 1 {
            Ok(input.to_owned())
        } else {
            let strs: Vec<String> = caps[1..]
                .iter()
                .map(|g| match g {
                    Some((s, e)) => chars[*s..*e].iter().collect(),
                    None => String::new(),
                })
                .collect();
            Ok(strs.join(" "))
        }
    }
}

// ---------------------------------------------------------------- evaluate

fn eval_node(n: &Node, c: &mut Ctx<'_>) -> EvalRes {
    match n {
        Node::Str(v) => Ok(v.clone()),
        Node::Field { name } => Ok(c.field(name)),
        Node::Call { name, args, at } => eval_call(c, name, args, *at),
        Node::Filter { input, name, args, at } => {
            let val = eval_node(input, c)?;
            eval_filter(c, &val, name, args, *at)
        }
        Node::Cat(parts) => {
            let mut out = String::new();
            for p in parts {
                out.push_str(&eval_node(p, c)?);
            }
            Ok(out)
        }
        Node::Or(parts) => {
            for p in &parts[..parts.len() - 1] {
                match eval_node(p, c) {
                    Ok(r) if !r.is_empty() => return Ok(r),
                    Ok(_) | Err(EvalErr::Skip) => {}
                    Err(e) => return Err(e),
                }
            }
            eval_node(parts.last().unwrap(), c)
        }
        Node::And(parts) => {
            for p in &parts[..parts.len() - 1] {
                match eval_node(p, c) {
                    Ok(r) if !r.is_empty() => {}
                    Ok(_) | Err(EvalErr::Skip) => return Ok(String::new()),
                    Err(e) => return Err(e),
                }
            }
            eval_node(parts.last().unwrap(), c)
        }
        Node::Cond { test, yes, no } => {
            let ok = match eval_node(test, c) {
                Ok(r) => !r.is_empty(),
                Err(EvalErr::Skip) => false,
                Err(e) => return Err(e),
            };
            eval_node(if ok { yes } else { no }, c)
        }
        Node::Cmp { input, op, n } => {
            let val = eval_node(input, c)?;
            len_test(&val, op, *n)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedPostfix {
    pub template: String,
    pub offset: isize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Generated {
    /// Key text; MARK (\x1a) marks where a duplicate postfix goes.
    pub text: String,
    pub postfix: GeneratedPostfix,
}

/// Run a compiled formula for an item: the first alternative that yields text.
pub fn generate(f: &Compiled, data: &Value, cfg: &FormulaConfig) -> Result<Generated, FormulaError> {
    let mut text = String::new();
    let mut final_translit = TranslitMode::Minimal;
    let mut final_postfix = PostfixSpec {
        template: cfg.postfix.clone(),
        offset: 0,
    };

    for alt in &f.alternatives {
        let mut ctx = Ctx::new(data, cfg);
        match eval_node(alt, &mut ctx) {
            Ok(t) => text = t,
            Err(EvalErr::Skip) => text.clear(),
            Err(EvalErr::Formula(e)) => return Err(e),
        }
        let non_empty = text.chars().any(|ch| ch != MARK && !is_js_ws(ch));
        final_translit = ctx.translit;
        final_postfix = ctx.postfix;
        if non_empty {
            break;
        }
        text.clear();
    }

    if !text.is_empty() && cfg.fold {
        text = transliterate(&text, final_translit);
    }
    text = text
        .chars()
        .filter(|&ch| ch != '\u{FFFD}' && !is_js_ws(ch) && !cfg.unsafe_chars.contains(ch))
        .collect();
    if !text.is_empty() && !text.contains(MARK) {
        text.push(MARK);
    }
    Ok(Generated {
        text,
        postfix: GeneratedPostfix {
            template: final_postfix.template,
            offset: final_postfix.offset,
        },
    })
}

/// Format a duplicate postfix: `%(a)s` letters (a, b, ... aa), `%(A)s` capitals, `%(n)s` numbers (1-based).
pub fn format_postfix(template: &str, raw_index: f64) -> String {
    let index: u64 = if raw_index.is_finite() && raw_index > 0.0 {
        raw_index.floor().min(9_007_199_254_740_991.0) as u64
    } else {
        0
    };
    let alpha = |n: u64| -> String {
        let mut s = Vec::new();
        let mut x = n;
        loop {
            s.push((b'a' + (x % 26) as u8) as char);
            if x < 26 {
                break;
            }
            x = x / 26 - 1;
        }
        s.into_iter().rev().collect()
    };
    let lower_a = alpha(index);
    let upper_a = lower_a.to_ascii_uppercase();
    let num_s = (index + 1).to_string();

    // Replace %(a)s, %(A)s, %(n)(?:0?(\d+)d|s)
    let mut out = String::with_capacity(template.len() + 8);
    let b = template.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 4 < b.len() && b[i + 1] == b'(' && b[i + 3] == b')' {
            let kind = b[i + 2];
            if (kind == b'a' || kind == b'A') && b[i + 4] == b's' {
                out.push_str(if kind == b'a' { &lower_a } else { &upper_a });
                i += 5;
                continue;
            }
            if kind == b'n' {
                if b[i + 4] == b's' {
                    out.push_str(&num_s);
                    i += 5;
                    continue;
                }
                let mut p = i + 4;
                if b[p] == b'0' {
                    p += 1;
                }
                let dstart = p;
                while p < b.len() && b[p].is_ascii_digit() {
                    p += 1;
                }
                if p > dstart && p < b.len() && b[p] == b'd' {
                    let width: usize = template[dstart..p].parse().unwrap_or(MAX_POSTFIX_WIDTH);
                    let w = width.min(MAX_POSTFIX_WIDTH);
                    if num_s.len() < w {
                        for _ in 0..(w - num_s.len()) {
                            out.push('0');
                        }
                    }
                    out.push_str(&num_s);
                    i = p + 1;
                    continue;
                }
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Check a postfix template: it needs exactly one of %(a)s, %(A)s, %(n)s.
pub fn valid_postfix(template: &str) -> bool {
    let b = template.as_bytes();
    let mut count = 0usize;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 4 < b.len() && b[i + 1] == b'(' && b[i + 3] == b')' {
            let kind = b[i + 2];
            if matches!(kind, b'a' | b'A' | b'n') {
                if b[i + 4] == b's' {
                    count += 1;
                    i += 5;
                    continue;
                }
                let mut p = i + 4;
                if b[p] == b'0' {
                    p += 1;
                }
                let dstart = p;
                while p < b.len() && b[p].is_ascii_digit() {
                    p += 1;
                }
                // Only `%(n)` takes a width: `format_postfix` never expands `%(a)Wd` / `%(A)Wd`.
                if kind == b'n' && p > dstart && p < b.len() && b[p] == b'd' {
                    count += 1;
                    i = p + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    count == 1
}

/// The pinned key of an item: the citationKey field, else `Citation Key:` in Extra; empty when not pinned.
pub fn pinned_key_of(data: &Value) -> String {
    if let Some(f) = data.get("citationKey").and_then(Value::as_str) {
        let trimmed = f.trim_matches(is_js_ws);
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    parse_extra(data.get("extra").and_then(Value::as_str))
        .citation_key
        .trim_matches(is_js_ws)
        .to_owned()
}

// ---------------------------------------------------------------- coarse JSON entrypoints

pub fn parse_formula_json(source: &str) -> String {
    match compile(source) {
        Ok(c) => serde_json::json!({
            "ok": true,
            "alternatives": c.alternatives_len(),
        })
        .to_string(),
        Err(e) => serde_json::json!({
            "ok": false,
            "error": e.message,
            "position": e.position,
        })
        .to_string(),
    }
}

pub fn evaluate_formula_json(source: &str, item_json: &str, settings_json: &str) -> String {
    let compiled = match compile(source) {
        Ok(c) => c,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": e.message,
                "position": e.position,
            })
            .to_string();
        }
    };
    let item: Value = match serde_json::from_str(item_json) {
        Ok(v) => v,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": format!("invalid item JSON: {e}"),
                "position": -1,
            })
            .to_string();
        }
    };
    let settings: BbtSettings = if settings_json.trim().is_empty() {
        BbtSettings::default()
    } else {
        match serde_json::from_str(settings_json) {
            Ok(s) => s,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "error": format!("invalid settings JSON: {e}"),
                    "position": -1,
                })
                .to_string();
            }
        }
    };
    let cfg = formula_config_from_settings(&settings);
    match generate(&compiled, &item, &cfg) {
        Ok(g) => serde_json::json!({
            "ok": true,
            "text": g.text,
            "postfix": g.postfix,
        })
        .to_string(),
        Err(e) => serde_json::json!({
            "ok": false,
            "error": e.message,
            "position": e.position,
        })
        .to_string(),
    }
}

pub fn generate_citekey_json(item_json: &str, settings_json: &str) -> String {
    let item: Value = match serde_json::from_str(item_json) {
        Ok(v) => v,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": format!("invalid item JSON: {e}"),
                "position": -1,
            })
            .to_string();
        }
    };
    let settings: BbtSettings = if settings_json.trim().is_empty() {
        BbtSettings::default()
    } else {
        match serde_json::from_str(settings_json) {
            Ok(s) => s,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "error": format!("invalid settings JSON: {e}"),
                    "position": -1,
                })
                .to_string();
            }
        }
    };
    let pinned = pinned_key_of(&item);
    if !pinned.is_empty() {
        return serde_json::json!({
            "ok": true,
            "key": pinned,
            "pinned": true,
            "text": pinned,
            "postfix": {
                "template": if valid_postfix(&settings.postfix) { settings.postfix.as_str() } else { "%(a)s" },
                "offset": 0,
            },
        })
        .to_string();
    }
    let compiled = match compile(&settings.citekey_format) {
        Ok(c) => c,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": e.message,
                "position": e.position,
            })
            .to_string();
        }
    };
    let cfg = formula_config_from_settings(&settings);
    match generate(&compiled, &item, &cfg) {
        Ok(g) => {
            let mut key: String = g.text.chars().filter(|&ch| ch != MARK).collect();
            if key.is_empty() {
                key = item
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
            }
            let template = if valid_postfix(&g.postfix.template) {
                g.postfix.template.clone()
            } else {
                "%(a)s".to_owned()
            };
            serde_json::json!({
                "ok": true,
                "key": key,
                "pinned": false,
                "text": g.text,
                "postfix": {
                    "template": template,
                    "offset": g.postfix.offset,
                },
            })
            .to_string()
        }
        Err(e) => serde_json::json!({
            "ok": false,
            "error": e.message,
            "position": e.position,
        })
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DEFAULT_FORMULA;
    use serde_json::json;

    fn cfg_default() -> FormulaConfig {
        formula_config_from_settings(&BbtSettings::default())
    }

    #[test]
    fn postfix_start_saturates_on_long_input_instead_of_overflowing() {
        // 26^14 > isize::MAX: this panicked in debug builds and wrapped in release builds.
        assert_eq!(postfix_start("zzzzzzzzzzzzzz"), isize::MAX);
        // Existing behaviour, unchanged: the offset is `letter - 'a' - 1`, so "a" is -1 and "b" is 0.
        assert_eq!(postfix_start("a"), -1);
        assert_eq!(postfix_start("b"), 0);
        assert_eq!(postfix_start("cb"), 26);
        let c = compile("auth.lower + postfix('%(a)s', 'zzzzzzzzzzzzzz') + year").unwrap();
        let item = json!({
            "key": "X", "itemType": "book", "date": "2000",
            "creators": [{ "creatorType": "author", "lastName": "Li" }]
        });
        assert!(generate(&c, &item, &cfg_default()).is_ok());
    }

    #[test]
    fn valid_postfix_only_accepts_templates_that_format_postfix_expands() {
        for t in ["%(a)3d", "%(A)03d", "x%(a)12d"] {
            assert!(!valid_postfix(t), "{t} must be rejected: format_postfix leaves it literal");
        }
        for t in ["%(a)s", "%(A)s", "%(n)s", "%(n)3d", "%(n)03d", "-%(a)s-"] {
            assert!(valid_postfix(t), "{t}");
            // A valid template must give duplicates different text.
            assert_ne!(format_postfix(t, 1.0), format_postfix(t, 2.0), "{t}");
        }
    }

    fn key_with(cfg: &FormulaConfig, formula: &str, item: Value) -> String {
        let mut obj = item.as_object().cloned().unwrap();
        obj.entry("key").or_insert_with(|| json!("ITEM0001"));
        obj.entry("itemType").or_insert_with(|| json!("journalArticle"));
        let c = compile(formula).unwrap();
        generate(&c, &Value::Object(obj), cfg)
            .unwrap()
            .text
            .replace(MARK, "")
    }

    fn key(formula: &str, item: Value) -> String {
        key_with(&cfg_default(), formula, item)
    }

    fn key_u(formula: &str, item: Value) -> String {
        let mut cfg = cfg_default();
        cfg.fold = false;
        key_with(&cfg, formula, item)
    }

    fn paper() -> Value {
        json!({
            "title": "Deep learning for chest radiology: a systematic review of the field",
            "creators": [
                { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" },
                { "creatorType": "author", "firstName": "Cy", "lastName": "Wu" },
                { "creatorType": "editor", "firstName": "Ed", "lastName": "Itor" }
            ],
            "date": "2020-05-17",
            "publicationTitle": "Journal of Medical Imaging",
            "journalAbbreviation": "J Med Imaging",
            "pages": "123-145"
        })
    }

    #[test]
    fn default_formula_and_empty_item() {
        assert_eq!(DEFAULT_FORMULA, "auth.lower + shorttitle(3,3) + year");
        assert_eq!(key(DEFAULT_FORMULA, paper()), "smithDeepLearningChest2020");
        assert_eq!(
            key(DEFAULT_FORMULA, json!({ "title": "Standalone Title Words Here" })),
            "StandaloneTitleWords"
        );
    }

    #[test]
    fn auth_variants_and_creators() {
        let p = paper();
        assert_eq!(key("auth", p.clone()), "Smith");
        assert_eq!(key("auth(3)", p.clone()), "Smi");
        assert_eq!(key("auth(0,2)", p.clone()), "Jones");
        assert_eq!(key("authors", p.clone()), "SmithJonesWu");
        assert_eq!(key("authorsAlpha", p.clone()), "SJW");
        assert_eq!(key("authEtAl", p.clone()), "SmithEtAl");
        assert_eq!(key("authEtal2", p.clone()), "Smith.etal");
        assert_eq!(key("authAuthEa", p.clone()), "Smith.Jones.ea");
        assert_eq!(key("authshort", p.clone()), "S.J.W");
        assert_eq!(key("authorLast", p.clone()), "Wu");
        assert_eq!(key("authForeIni", p.clone()), "A");
        assert_eq!(key("authorIni", p.clone()), "Smith.J.W");
        assert_eq!(key("authIni", p.clone()), "Smith.Jones.Wu");
        assert_eq!(key("authorsn(2)", p.clone()), "SmithJonesEtAl");

        assert_eq!(
            key("auth", json!({ "creators": [{ "creatorType": "editor", "firstName": "E", "lastName": "Edwards" }] })),
            "Edwards"
        );
        assert_eq!(key("editors", p.clone()), "Itor");
        assert_eq!(
            key("auth.lower", json!({ "creators": [{ "creatorType": "author", "name": "World Health Organization" }] })),
            "worldhealthorganization"
        );

        let particles = json!({ "creators": [{ "creatorType": "author", "firstName": "Jan", "lastName": "van der Berg" }] });
        assert_eq!(key("auth.lower", particles.clone()), "vanderberg");
        assert_eq!(key("creators(0,'*','%(F)s')", particles), "Berg");
    }

    #[test]
    fn dates_titles_journal_extra_and_errors() {
        let p = paper();
        assert_eq!(key("year", p.clone()), "2020");
        assert_eq!(key("shortyear", p.clone()), "20");
        assert_eq!(key("date", p.clone()), "2020-05-17");
        assert_eq!(key("date('%Y%m')", p.clone()), "202005");
        assert_eq!(key("month", p.clone()), "may");
        assert_eq!(
            key("origyear", json!({ "date": "2020-05-17", "extra": "Original Date: 1856" })),
            "1856"
        );
        assert_eq!(key("year", json!({ "date": "" })), "");

        assert_eq!(key("title", p.clone()), "Deeplearningchestradiologysystematicreviewfield");
        assert_eq!(key("shorttitle", p.clone()), "Deeplearningchest");
        assert_eq!(key("shorttitle(2,1)", p.clone()), "Deeplearning");
        assert_eq!(key("shorttitle(3,3)", p.clone()), "DeepLearningChest");
        assert_eq!(key("veryshorttitle", p.clone()), "Deep");
        assert_eq!(key("veryshorttitle(2,2)", p.clone()), "DeepLearning");
        assert_eq!(
            key("shorttitle(3,3)", json!({ "title": "State-of-the-art: a (very) good X method" })),
            "StateoftheartVeryGood"
        );

        assert_eq!(key("journal", p.clone()), "JMedImaging");
        assert_eq!(key("journal('full')", p.clone()), "JournalofMedicalImaging");
        assert_eq!(key("firstpage", p.clone()), "123");
        assert_eq!(key("lastpage", p.clone()), "145");

        let mut d = p.as_object().cloned().unwrap();
        d.insert("extra".to_owned(), json!("tex.shortauthor: WHO\nOriginal Date: 1856"));
        d.insert("tags".to_owned(), json!([{ "tag": "zeta" }, { "tag": "alpha" }]));
        d.insert("DOI".to_owned(), json!("10.1/x"));
        let dv = Value::Object(d);
        assert_eq!(key("extra('tex.shortauthor')", dv.clone()), "WHO");
        assert_eq!(key("Title", json!({ "title": "A Plain Title" })), "APlainTitle");
        assert_eq!(key("DOI", dv.clone()), "10.1/x");
        assert_eq!(key("keyword(0)", dv.clone()), "alpha");
        assert_eq!(key("type", dv), "journalArticle");
        assert_eq!(key("'pre' + year + \"post\"", p), "pre2020post");

        assert!(compile("nosuchfunction + year").is_err());
        assert!(compile("auth.nosuchfilter").unwrap_err().message.contains("unknown filter"));
        assert!(compile("auth +").is_err());
        assert!(compile("auth + (year").is_err());
        assert!(compile("").unwrap_err().message.contains("empty"));
        assert!(compile("auth + $$").unwrap_err().position > 5);
    }

    #[test]
    fn filters_and_alternatives() {
        let p = paper();
        assert_eq!(key("auth.upper", p.clone()), "SMITH");
        assert_eq!(key("title.select(1,2).capitalize", p.clone()), "DeepLearning");
        assert_eq!(key("title.select(1,2).condense('_')", p.clone()), "Deep_learning");
        assert_eq!(
            key("title.lower.condense('-')", p.clone()),
            "deep-learning-chest-radiology-systematic-review-field"
        );
        assert_eq!(key("title.select(2,2)", p.clone()), "learningchest");
        assert_eq!(key("title.select(n=1)", p.clone()), "Deep");
        assert_eq!(key("title.select(-1)", p.clone()), "field");
        assert_eq!(key("title.substring(1,4)", p.clone()), "Deep");
        assert_eq!(key("auth.substring(2)", p.clone()), "mith");

        let d = json!({
            "title": "Über-café: naïve (ideas)",
            "creators": [{ "creatorType": "author", "lastName": "O'Brien-Nuñez", "firstName": "A" }]
        });
        assert_eq!(key_u("Title.nopunct", d.clone()), "Über-cafénaïveideas");
        assert_eq!(key_u("Title.nopunctordash", d.clone()), "Übercafénaïveideas");
        assert_eq!(key_u("Title.ascii", d.clone()), "ber-caf:naveideas");
        assert_eq!(key_u("Title.alphanum", d.clone()), "Übercafénaïveideas");
        assert_eq!(key_u("Title.abbr", d.clone()), "Ün");
        assert_eq!(key("Title.nopunct", d.clone()), "Uber-cafenaiveideas");
        assert_eq!(key("auth.clean", d.clone()), "OBrien-Nunez");
        assert_eq!(key("auth.fold.lower", d), "obrien-nunez");

        assert_eq!(key("Title.skipwords", json!({ "title": "On the origin of species" })), "originspecies");
        assert_eq!(key("auth.prefix('_')", p.clone()), "_Smith");
        assert_eq!(key("auth.postfix('_')", p.clone()), "Smith_");
        assert_eq!(key("Pages.replace('-','_')", p.clone()), "123_145");
        assert_eq!(key("Pages.replace(/\\d+/, 'N')", p.clone()), "N-145");
        assert_eq!(key("title.discard + year", p.clone()), "2020");
        assert_eq!(key("Extra.default('none')", json!({ "title": "x" })), "none");
        assert_eq!(key("Date.formatDate('%Y')", p.clone()), "2020");
        assert_eq!(key("Date.formatDate('%y/%m/%d')", p.clone()), "20/05/17");

        assert_eq!(key("auth.len + year", p.clone()), "Smith2020");
        assert_eq!(key("title.match(/(deep)/i)", p.clone()), "Deep");
        assert_eq!(key("Date.numeric", p.clone()), "2020-05-17");
        assert_eq!(key("Title.find(/(learning)/i)", p.clone()), "learning");
        assert_eq!(key("Title.find(/(zebra)/i)", p.clone()), "");
        assert_eq!(key("Title.find(/(zebra)/i, true)", json!({ "title": "Abc" })), "Abc");

        assert_eq!(
            key("auth.lower + year; title.lower.select(1,1)", json!({ "title": "Only A Title" })),
            "only"
        );
        assert_eq!(
            key("auth.lower + year | title.lower.select(1,1)", json!({ "title": "Only A Title" })),
            "only"
        );
        assert_eq!(key("auth.lower + year; 'fallback'", json!({})), "fallback");
        assert_eq!(
            key("(auth || title).lower + year", json!({ "title": "Fine Title", "date": "2001" })),
            "finetitle2001"
        );
        assert_eq!(key("(auth && year)", p.clone()), "2020");
        assert_eq!(key("(auth && year)", json!({ "title": "x" })), "");
        assert_eq!(key("(auth ? year : title)", p.clone()), "2020");
        assert_eq!(
            key("(auth ? year : title)", json!({ "title": "Alone Title", "date": "1999" })),
            "AloneTitle"
        );
        assert_eq!(
            key(
                "(title > 1) + year; auth + year",
                json!({ "title": "x", "date": "2000", "creators": [{ "creatorType": "author", "lastName": "Ng" }] })
            ),
            "Ng2000"
        );
        assert_eq!(
            key(
                "(auth > 3) + year; 'short' + year",
                json!({ "creators": [{ "creatorType": "author", "lastName": "Ng" }], "date": "2000" })
            ),
            "short2000"
        );
        assert_eq!(key("title.len('>',1) + year", json!({ "title": "Hello", "date": "2001" })), "Hello2001");
        assert_eq!(key("type(book) + 'B'; type(journalArticle) + 'J'", p.clone()), "J");
        assert_eq!(
            key("language(en) + 'E'; 'other'", json!({ "language": "en-GB" })),
            "E"
        );
        assert_eq!(key("language(de) + 'E'; 'other'", p.clone()), "other");
        assert_eq!(
            key("creators(2, 'author', '%(f)s', 'et al.', '-')", p.clone()),
            "Smith-Jonesetal."
        );
        assert_eq!(key("creators(0,'editor','%(g)s %(f)s')", p), "EdItor");
    }

    #[test]
    fn postfix_and_regressions() {
        assert_eq!(format_postfix("%(a)s", 0.0), "a");
        assert_eq!(format_postfix("%(a)s", 25.0), "z");
        assert_eq!(format_postfix("%(a)s", 26.0), "aa");
        assert_eq!(format_postfix("%(A)s", 1.0), "B");
        assert_eq!(format_postfix("-%(n)s", 0.0), "-1");
        assert!(valid_postfix("%(a)s"));
        assert!(!valid_postfix("%(a)s%(n)s"));
        assert!(!valid_postfix("x"));

        for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -1.0, -1e9] {
            assert_eq!(format_postfix("%(a)s", bad), "a");
            assert_eq!(format_postfix("%(n)s", bad), "1");
        }
        assert_eq!(format_postfix("%(a)s", 1.9), "b");
        assert_eq!(format_postfix("%(n)s", f64::MAX), "9007199254740992");
        assert_eq!(format_postfix("%(n)999999999d", 0.0), "0000000000000001");
        assert_eq!(format_postfix("%(n)03d", 4.0), "005");

        let cfg = cfg_default();
        let item = json!({
            "key": "X",
            "itemType": "book",
            "creators": [{ "creatorType": "author", "lastName": "Li" }],
            "date": "2000"
        });
        let g = generate(&compile("auth.lower + postfix('-%(n)s') + year").unwrap(), &item, &cfg).unwrap();
        assert_eq!(g.postfix.template, "-%(n)s");
        assert_eq!(g.text, format!("li2000{MARK}"));
        let h = generate(&compile("auth.lower + infix('%(A)s') + year").unwrap(), &item, &cfg).unwrap();
        assert_eq!(h.text, format!("li{MARK}2000"));

        // Deep nesting & empty regressions from bbt.fuzz.test.ts
        for f in ["", "   ", ";", ";;", "|"] {
            let err = compile(f).unwrap_err();
            assert!(err.position >= 0);
        }
        let deep_parens = format!("{}year{}", "(".repeat(2000), ")".repeat(2000));
        assert!(compile(&deep_parens).is_err());
        let deep_filters = format!("year{}", ".lower".repeat(1000));
        assert!(compile(&deep_filters).is_err());

        // Coarse JSON entrypoints
        let p_ok: Value = serde_json::from_str(&parse_formula_json("auth.lower + year")).unwrap();
        assert_eq!(p_ok["ok"], json!(true));
        let p_err: Value = serde_json::from_str(&parse_formula_json("auth.bogus")).unwrap();
        assert_eq!(p_err["ok"], json!(false));

        let gen_res: Value = serde_json::from_str(&generate_citekey_json(
            &paper().to_string(),
            "",
        ))
        .unwrap();
        assert_eq!(gen_res["ok"], json!(true));
        assert_eq!(gen_res["key"], json!("smithDeepLearningChest2020"));
        assert_eq!(gen_res["pinned"], json!(false));

        let eval_res: Value = serde_json::from_str(&evaluate_formula_json(
            "auth.upper + year",
            &paper().to_string(),
            "{}",
        ))
        .unwrap();
        assert_eq!(eval_res["ok"], json!(true));
        assert_eq!(eval_res["text"], json!(format!("SMITH2020{MARK}")));
    }

    #[test]
    fn fuzz_safety_utf8_malformed_json_and_regex_edges() {
        let cfg = cfg_default();
        // Pathological / arbitrary UTF-8 formulas must either compile or return positioned FormulaError
        let bad_formulas = [
            "\0",
            "auth + \0",
            "\"unterminated",
            "'unterminated\\'",
            "/unterminated",
            "/[z-a]/",
            "/a{5,2}/",
            "/(((/",
            "/**/",
            "/(?:){1000000}/",
            "auth(badparam=1)",
            "Date.formatDate('%q')",
            "auth.len('??', 1)",
            &"(".repeat(3000),
            &"a.".repeat(1500),
        ];
        for f in bad_formulas {
            match compile(f) {
                Ok(c) => {
                    let _ = generate(&c, &paper(), &cfg);
                }
                Err(e) => {
                    assert!(e.position >= 0 && (e.position as usize) <= f.len(), "bad pos for {f}: {}", e.position);
                    assert!(!e.message.is_empty());
                }
            }
        }

        // Wrong-typed JSON fields & multi-byte UTF-8 + NUL in item data must never panic
        let hostile_item = json!({
            "key": "HOSTILE1",
            "itemType": 123,
            "title": "日本語のタイトル\0 ÅÄÖ ßß ñ <i>Deep</i> &amp; learning",
            "date": ["not", "a", "date"],
            "extra": null,
            "DOI": { "bad": true },
            "pages": 42,
            "language": false,
            "creators": [
                null,
                "not-an-object",
                { "creatorType": "author", "firstName": 99, "lastName": "Üß\0ñ" },
                { "creatorType": "editor", "name": "🏢Org" }
            ],
            "tags": [{ "tag": "b" }, { "tag": "a" }]
        });
        let good_formulas = [
            "auth.lower + shorttitle(3,3) + year",
            "authorsAlpha + year",
            "auth(0,2) + '_' + title.lower.skipwords",
            "Title.len(>, 3) ? shorttitle : veryshorttitle",
            "creators(0,'*','%(F)s') + year; DOI.default('none')",
            "extra('Citation Key') || auth",
            "creatortypes(/author/) + auth; 'fallback'",
            "zotero + infix('%(A)s') + keyword(0)",
            "Title.abbr(1) + Title.substring(1, 3) + Title.select(-1)",
        ];
        for f in good_formulas {
            let c = compile(f).unwrap();
            let g = generate(&c, &hostile_item, &cfg).unwrap();
            let k = g.text.replace(MARK, "");
            assert!(!k.chars().any(is_js_ws));
            assert!(!k.contains('\u{FFFD}'));
            for ch in cfg.unsafe_chars.chars() {
                assert!(!k.contains(ch));
            }
            assert!(g.text.is_empty() || g.text.contains(MARK));
        }

        // Regex $& and capture groups in replace/match
        assert_eq!(key("Pages.replace(/(\\d+)/, '[$1]')", paper()), "[123]-145");
        assert_eq!(key("Pages.replace(/(\\d+)/g, '[$1]')", paper()), "[123]-[145]");
        assert_eq!(key("Title.match(/deep/ig)", paper()), "Deep");
    }
}

#[cfg(test)]
mod tokenize_utf8_tests {
    use super::*;

    #[test]
    fn non_ascii_does_not_panic() {
        // Err (unexpected character) is fine; a panic is not.
        let _ = tokenize("auth€");
        let _ = tokenize("auth + 日本");
        let _ = tokenize("é");
    }
}
