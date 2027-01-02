//! Capitals at the start of subtitles, which Zotero adds for APA and a few styles like it.
//!
//! No CSL file can ask for this. Zotero decides by the name of the style, and then changes `title` and
//! `container-title` wherever the style prints them as they are. Zinc changes the same two fields of the copy of an item
//! that the formatter gets, so all formatters give the same text and the library stays as it is.

use std::borrow::Cow;
use std::ops::Range;

use serde_json::{Map, Value};

use crate::csl_convert::{is_line_break, is_unicode_ws, trim_unicode_ws};
use crate::styles::extract_attr;

/// Whether the style with this id (an address or a plain name) is one of those styles.
pub(crate) fn applies_to(style_id: &str) -> bool {
    let name = style_id.rsplit('/').next().unwrap_or_default();
    let is_or_extends = |base: &str| {
        name.strip_prefix(base)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    };
    is_or_extends("apa")
        || is_or_extends("academy-of-management")
        || name.starts_with("freshwater-science")
}

/// How to change the titles of the items for one style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Subtitles {
    casing: Casing,
    /// French puts a narrow space before `:`, `?` and `!`.
    french: bool,
    /// The style prints short titles with a case of its own.
    cased_short_title: bool,
    /// [`Subtitles::for_style`] made the style print `container-title-short` where it changes the case of
    /// `container-title`.
    plain_container: bool,
}

impl Subtitles {
    /// The changes for a style in the language `locale`, and the style to format with when it has to differ.
    ///
    /// Where a style sets a case of its own ("title" for the journals of APA), Zotero leaves the title as it was. An item
    /// has only one `container-title`, so those places print the short form, which then holds the unchanged title.
    pub(crate) fn for_style(style_xml: &str, locale: &str) -> (Self, Option<String>) {
        let mut cased_short_title = false;
        let mut short_container = false;
        let mut cased_containers = Vec::new();
        let mut at = 0;
        while let Some(found) = style_xml[at..].find("<text ") {
            let start = at + found;
            let Some(len) = style_xml[start..].find('>') else {
                break;
            };
            let tag = &style_xml[start..start + len];
            at = start + len;
            let short = extract_attr(tag, "form") == Some("short");
            let cased = extract_attr(tag, "text-case")
                .is_some_and(|case| !matches!(case, "" | "normal" | "sentence"));
            match extract_attr(tag, "variable") {
                Some("title") => cased_short_title |= short && cased,
                Some("container-title-short") => short_container = true,
                Some("container-title") if short => short_container = true,
                Some("container-title") if cased => cased_containers.push(start + "<text".len()),
                _ => {}
            }
        }
        let plain_container = !short_container && !cased_containers.is_empty();
        let changed = plain_container.then(|| {
            const SHORT: &str = " form=\"short\"";
            let mut out = String::with_capacity(style_xml.len() + cased_containers.len() * SHORT.len());
            let mut done = 0;
            for at in cased_containers {
                out.push_str(&style_xml[done..at]);
                out.push_str(SHORT);
                done = at;
            }
            out.push_str(&style_xml[done..]);
            out
        });
        let rule = Self {
            casing: Casing::of(locale),
            french: locale.get(..2).is_some_and(|l| l.eq_ignore_ascii_case("fr")),
            cased_short_title,
            plain_container,
        };
        (rule, changed)
    }

    /// Changes the titles of one CSL-JSON item.
    pub(crate) fn apply(self, item: &mut Map<String, Value>) {
        let text = |name: &str| item.get(name).and_then(Value::as_str).filter(|s| !s.is_empty());
        let rule = Self {
            casing: text("language").map_or(self.casing, |language| Casing::of_item(language, self.casing)),
            ..self
        };

        if let Some(title) = text("title") {
            let short = text("title-short").or_else(|| text("shortTitle"));
            let changed = rule.title(title, short);
            if changed != title {
                // Without a short title, the style prints the title in its own case, from the unchanged title. This only
                // shows when more than capitals changed.
                let keep = self.cased_short_title
                    && short.is_none()
                    && (self.french || !only_plain_separators(title));
                let changed = Value::String(changed.into_owned());
                let old = item.insert("title".to_owned(), changed);
                if keep && let Some(old) = old {
                    item.insert("title-short".to_owned(), old);
                }
            }
        }

        let container = item
            .get("container-title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(container) = container else {
            if self.plain_container {
                item.remove("container-title-short");
            }
            return;
        };
        let changed = Value::String(rule.every_part(container).into_owned());
        let old = item.insert("container-title".to_owned(), changed);
        if self.plain_container && let Some(old) = old {
            item.insert("container-title-short".to_owned(), old);
        }
    }

    /// A title with one subtitle keeps its first word. All other titles get a capital in each part.
    fn title<'a>(self, title: &'a str, short: Option<&str>) -> Cow<'a, str> {
        let Some((main, separator, subtitle)) = main_and_subtitle(title, short) else {
            return self.every_part(title);
        };
        let narrow = self.narrow_space();
        let mut out = String::with_capacity(title.len() + 8);
        out.push_str(&main);
        if separator.contains(['?', '!']) {
            let mark = trim_unicode_ws(separator);
            out.push_str(narrow);
            out.push_str(mark);
            out.push_str(&separator[separator.find(mark).unwrap_or(0) + mark.len()..]);
        } else if separator.contains(['-', '—']) {
            out.push('—');
        } else if separator.contains(':') {
            out.push_str(narrow);
            out.push_str(": ");
        } else {
            out.push_str(separator);
        }
        out.push_str(&capitalize_first(&subtitle, self.casing));
        Cow::Owned(out)
    }

    fn every_part(self, title: &str) -> Cow<'_, str> {
        if next_separator(title, 0).is_none() {
            return capitalize_first(title, self.casing);
        }
        let mut out = String::with_capacity(title.len() + 8);
        for (i, part) in split(title).iter().enumerate() {
            if i % 2 == 0 {
                out.push_str(&capitalize_first(part, self.casing));
            } else if part.contains(['-', '—']) {
                out.push('—');
            } else if let Some(at) = [": ", "? ", "! "].iter().find_map(|mark| part.find(mark)) {
                out.push_str(self.narrow_space());
                out.push_str(&part[at..at + 2]);
            } else {
                out.push_str(part);
            }
        }
        Cow::Owned(out)
    }

    fn narrow_space(self) -> &'static str {
        if self.french { "\u{202f}" } else { "" }
    }
}

// ---- Where a title is split ---------------------------------------------------------------------

/// The next separator of a title and a subtitle at or after `from`: `.`, `!`, `?` or colons before a space, a long dash,
/// two or more hyphens, or one hyphen between spaces.
fn next_separator(title: &str, from: usize) -> Option<Range<usize>> {
    let spaces = |at: usize| {
        let rest = &title[at..];
        at + rest.find(|c| !is_unicode_ws(c)).unwrap_or(rest.len())
    };
    let run = |at: usize, of: char| {
        let rest = &title[at..];
        at + rest.find(|c| c != of).unwrap_or(rest.len())
    };
    let mut at = from;
    while let Some(c) = title[at..].chars().next() {
        let next = at + c.len_utf8();
        if matches!(c, '.' | '!' | '?') {
            let end = spaces(next);
            if end > next {
                return Some(at..end);
            }
            at = next;
            continue;
        }
        // Spaces before the sign belong to the separator.
        let sign = spaces(at);
        match title[sign..].chars().next() {
            Some(':') => {
                let after = run(sign, ':');
                let end = spaces(after);
                if end > after {
                    return Some(at..end);
                }
                at = after;
            }
            Some('—') => return Some(at..spaces(sign + '—'.len_utf8())),
            Some('-') => {
                let after = run(sign, '-');
                let end = spaces(after);
                if after - sign > 1 || (sign > at && end > after) {
                    return Some(at..end);
                }
                at = after;
            }
            _ if sign > at => at = sign,
            _ => at = next,
        }
    }
    None
}

/// Title parts at even places, the separators between them at odd places. There is no split after a capital letter
/// ("Vitamin C: a review").
fn split(title: &str) -> Vec<Cow<'_, str>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(separator) = next_separator(title, at) {
        found.push((&title[at..separator.start], &title[separator.clone()]));
        at = separator.end;
    }
    // From the last part to the first.
    let mut parts = vec![Cow::Borrowed(&title[at..])];
    for (part, separator) in found.into_iter().rev() {
        let part = trim_unicode_ws(part);
        if part.chars().next_back().is_some_and(is_capital) {
            if let Some(next) = parts.last_mut() {
                *next = Cow::Owned([part, separator, next].concat());
            }
        } else {
            parts.push(Cow::Borrowed(separator));
            parts.push(Cow::Borrowed(part));
        }
    }
    parts.reverse();
    parts
}

fn is_capital(c: char) -> bool {
    u32::from(c) <= 0xffff && !c.to_lowercase().eq([c])
}

/// Whether a style that sets the case of titles itself prints the changed title like the unchanged one.
fn only_plain_separators(title: &str) -> bool {
    let mut at = 0;
    while let Some(separator) = next_separator(title, at) {
        if !matches!(&title[separator.clone()], ": " | "? " | "! ") {
            return false;
        }
        at = separator.end;
    }
    true
}

/// The title, the separator and the subtitle of a title with one subtitle. The short title says where the subtitle
/// begins when there is more than one separator.
fn main_and_subtitle<'a>(
    title: &'a str,
    short: Option<&str>,
) -> Option<(Cow<'a, str>, &'a str, Cow<'a, str>)> {
    if let Some(short) = short {
        let short_lower = short.to_lowercase();
        if short_lower == title.to_lowercase() {
            return None;
        }
        let marks = ['?', '!'];
        if let Some(tail) = after_utf16(title, short.trim_end_matches(marks))
            && let Some(separator) = next_separator(tail, 0).filter(|s| s.start == 0)
        {
            // The marks at the end of the main title are a part of it.
            let after_main = tail.trim_start_matches(marks);
            let main = trim_unicode_ws(&title[..title.len() - after_main.len()]);
            if main.to_lowercase() == short_lower {
                let space = tail[separator.clone()].trim_start_matches(marks);
                let subtitle = &tail[separator.end..];
                return (!main.is_empty() && !subtitle.is_empty())
                    .then_some((Cow::Borrowed(main), space, Cow::Borrowed(subtitle)));
            }
        }
    }
    let [main, Cow::Borrowed(separator), subtitle] = <[_; 3]>::try_from(split(title)).ok()? else {
        return None;
    };
    // The marks of a question or a call belong to the main title.
    let has_main = !main.is_empty() || separator.contains(['?', '!']);
    (has_main && !subtitle.is_empty()).then_some((main, separator, subtitle))
}

/// What follows in `text` after as many UTF-16 units as `head` has.
fn after_utf16<'a>(text: &'a str, head: &str) -> Option<&'a str> {
    let mut units = head.encode_utf16().count();
    for (at, c) in text.char_indices() {
        if units == 0 {
            return Some(&text[at..]);
        }
        units = units.checked_sub(c.len_utf16())?;
    }
    None
}

// ---- The capital --------------------------------------------------------------------------------

/// Languages with capitals of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Casing {
    Plain,
    Turkic,
    Greek,
}

impl Casing {
    fn of(locale: &str) -> Self {
        let language = locale.split(['-', '_']).next().unwrap_or_default();
        if language.eq_ignore_ascii_case("tr") || language.eq_ignore_ascii_case("az") {
            Self::Turkic
        } else if language.eq_ignore_ascii_case("el") {
            Self::Greek
        } else {
            Self::Plain
        }
    }

    /// For the `language` field of an item, in which people write anything.
    fn of_item(language: &str, style: Self) -> Self {
        let letters = language
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(language.len());
        if letters == 0 { style } else { Self::of(&language[..letters]) }
    }

    fn push_capital(self, c: char, out: &mut String) {
        let c = match (self, c) {
            (Self::Turkic, 'i') => 'İ',
            (Self::Greek, 'ά') => 'Α',
            (Self::Greek, 'έ') => 'Ε',
            (Self::Greek, 'ή') => 'Η',
            (Self::Greek, 'ί') => 'Ι',
            (Self::Greek, 'ό') => 'Ο',
            (Self::Greek, 'ύ') => 'Υ',
            (Self::Greek, 'ώ') => 'Ω',
            (Self::Greek, 'ΐ') => 'Ϊ',
            (Self::Greek, 'ΰ') => 'Ϋ',
            _ => c,
        };
        out.extend(c.to_uppercase());
    }
}

/// `text` with a capital at its first word. A word that has a capital ("eLife"), a word in a tag that protects its case,
/// and a word after a quotation mark without a partner stay as they are.
fn capitalize_first(text: &str, casing: Casing) -> Cow<'_, str> {
    let Some(at) = first_letter(text) else {
        return Cow::Borrowed(text);
    };
    let Some(c) = text[at..].chars().next() else {
        return Cow::Borrowed(text);
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push_str(&text[..at]);
    casing.push_capital(c, &mut out);
    out.push_str(&text[at + c.len_utf8()..]);
    Cow::Owned(out)
}

/// Where the letter for the capital is.
fn first_letter(text: &str) -> Option<usize> {
    let mut mark = next_mark(text, 0);
    let end = mark.as_ref().map_or(text.len(), |m| m.range.start);
    match first_word(&text[..end]) {
        Word::None => {}
        Word::Keep => return None,
        Word::Capital(at) => return Some(at),
    }

    let mut protected: Vec<Mark> = Vec::new();
    let mut quotes: Vec<Quote> = Vec::new();
    // The letter directly after the quotation mark with this number.
    let mut letter: Option<(usize, usize)> = None;
    let mut number = 0;
    while let Some(current) = mark {
        mark = next_mark(text, current.range.end);
        let next_start = mark.as_ref().map_or(text.len(), |m| m.range.start);
        let mut part = current.range.end..next_start;
        let mut kind = current.kind;
        // An apostrophe directly before a word is a part of the word.
        if kind == Mark::Quote("'") && !part.is_empty() && !text[part.clone()].starts_with(' ') {
            part.start -= 1;
            kind = Mark::Sign;
        }

        match kind {
            Mark::Span | Mark::Case(_) => protected.push(kind),
            Mark::EndSpan if protected.last() == Some(&Mark::Span) => {
                protected.pop();
            }
            Mark::EndCase(tag) if protected.last() == Some(&Mark::Case(tag)) => {
                protected.pop();
            }
            _ => {}
        }
        if letter.is_none() {
            let words = &text[part.clone()];
            let word = if protected.is_empty() { first_word(words) } else { Word::None };
            match word {
                Word::Keep => return None,
                Word::Capital(at) if at > 0 || !matches!(kind, Mark::Quote(_)) => {
                    return Some(part.start + at);
                }
                Word::Capital(_) => letter = Some((number, part.start)),
                Word::None if !trim_unicode_ws(words).is_empty() => return None,
                Word::None => {}
            }
        }
        if let Mark::Quote(sign) = kind {
            let unpaired = quote_without_partner(&mut quotes, sign, number);
            if letter.is_some_and(|(quote, _)| unpaired == Some(quote)) {
                return None;
            }
        }
        number += 1;
    }
    letter
        .filter(|(quote, _)| !quotes.iter().any(|q| q.number == Some(*quote)))
        .map(|(_, at)| at)
}

enum Word {
    /// There is no word.
    None,
    /// The first word stays as it is.
    Keep,
    Capital(usize),
}

fn first_word(text: &str) -> Word {
    let between = |c: char| {
        matches!(c, ' ' | '\u{a0}' | '\u{2000}'..='\u{200b}' | '\u{205f}' | '\u{3000}')
    };
    let Some(start) = text.find(|c| !between(c)) else {
        return Word::None;
    };
    let word = &text[start..];
    let word = &word[..word.find(between).unwrap_or(word.len())];
    if word.chars().any(|c| !c.to_lowercase().eq([c])) {
        return Word::Keep;
    }
    let Some(at) = word.find(|c| !is_unicode_ws(c)) else {
        return Word::Keep;
    };
    let mut rest = word[at..].chars();
    // A Greek letter on its own is a sign of science.
    let greek_sign = rest.next().is_some_and(|c| ('\u{370}'..='\u{3ff}').contains(&c))
        && rest.next().is_none_or(is_line_break);
    if greek_sign { Word::Keep } else { Word::Capital(start + at) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Punctuation, or a tag that lets the case change (`<i>`).
    Sign,
    Quote(&'static str),
    /// A tag that protects the case, by its name.
    Case(&'static str),
    EndCase(&'static str),
    Span,
    EndSpan,
}

struct FoundMark {
    range: Range<usize>,
    kind: Mark,
}

/// The next mark between words at or after `from`.
fn next_mark(text: &str, from: usize) -> Option<FoundMark> {
    const TAGS: [(&str, Mark); 13] = [
        ("<i>", Mark::Sign),
        ("</i>", Mark::Sign),
        ("<b>", Mark::Sign),
        ("</b>", Mark::Sign),
        ("<sc>", Mark::Case("sc")),
        ("</sc>", Mark::EndCase("sc")),
        ("<sub>", Mark::Case("sub")),
        ("</sub>", Mark::EndCase("sub")),
        ("<sup>", Mark::Case("sup")),
        ("</sup>", Mark::EndCase("sup")),
        ("</span>", Mark::EndSpan),
        (" \"", Mark::Quote(" \"")),
        (" '", Mark::Quote(" '")),
    ];
    for (at, c) in text[from..].char_indices() {
        let start = from + at;
        let rest = &text[start..];
        let kind = match c {
            '‘' => Mark::Quote("‘"),
            '’' => Mark::Quote("’"),
            '“' => Mark::Quote("“"),
            '”' => Mark::Quote("”"),
            '"' => Mark::Quote("\""),
            '\'' => Mark::Quote("'"),
            '-' | '–' | '—' | '/' | '.' | ',' | ';' | '?' | '!' | ':' | '[' | ']' | '(' | ')' => Mark::Sign,
            ' ' | '<' => {
                if let Some((tag, kind)) = TAGS.iter().find(|(tag, _)| rest.starts_with(tag)) {
                    return Some(FoundMark { range: start..start + tag.len(), kind: *kind });
                }
                match case_span(rest) {
                    Some(len) => return Some(FoundMark { range: start..start + len, kind: Mark::Span }),
                    None => continue,
                }
            }
            _ => continue,
        };
        return Some(FoundMark { range: start..start + c.len_utf8(), kind });
    }
    None
}

/// The length of a `<span>` tag for small capitals, for words without changes of case, or without decoration.
fn case_span(text: &str) -> Option<usize> {
    let inside = text.strip_prefix("<span")?;
    let attribute = inside.trim_start_matches(is_unicode_ws);
    if attribute.len() == inside.len() {
        return None;
    }
    let known = attribute.starts_with("class=\"nocase\"")
        || attribute.starts_with("class=\"nodecor\"")
        || attribute.strip_prefix("style=\"font-variant:").is_some_and(|value| {
            value
                .trim_start_matches(is_unicode_ws)
                .strip_prefix("small-caps")
                .is_some_and(|end| end.starts_with('"') || end.starts_with(";\""))
        });
    if known { Some(text.find('>')? + 1) } else { None }
}

struct Quote {
    /// The mark that opens a quotation inside this one.
    inner: &'static str,
    close: &'static str,
    number: Option<usize>,
}

/// Follows the pairs of quotation marks. Returns the number of a mark that turns out to have no partner.
fn quote_without_partner(
    quotes: &mut Vec<Quote>,
    sign: &'static str,
    number: usize,
) -> Option<usize> {
    let (inner, close) = match sign {
        " \"" => (" '", "\""),
        " '" => (" \"", "'"),
        "‘" => ("‘", "’"),
        "“" => ("“", "”"),
        _ => {
            if quotes.last().is_some_and(|open| open.close == sign) {
                quotes.pop();
                return None;
            }
            return Some(number);
        }
    };
    let fits = quotes.last().is_none_or(|open| open.inner == sign);
    let without_partner = if fits { None } else { quotes.pop().and_then(|open| open.number) };
    quotes.push(Quote { inner, close, number: fits.then_some(number) });
    without_partner
}

#[cfg(test)]
#[path = "subtitles_tests.rs"]
mod tests;
