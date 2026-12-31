//! Right-to-left text (Arabic, Persian, Hebrew, ...) in PDF pages.
//!
//! A PDF paints letters at places, in any order. Word paints these scripts from the left edge, so
//! that every word comes out backwards; others paint them in reading order, going left. Here the
//! letters of a line are first put in order across the page, and then in reading order, with the
//! Latin words and numbers inside it kept from left to right.

use std::ops::Range;

use unicode_normalization::UnicodeNormalization as _;
use zn_ui_theme::bidi::is_rtl_char;

use crate::pdf_engine::TextWord;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Rtl,
    Ltr,
    Digit,
    /// Punctuation and symbols, which run with the text around them.
    Neutral,
}

fn is_digit(c: char) -> bool {
    matches!(c, '0'..='9' | '\u{0660}'..='\u{0669}' | '\u{06F0}'..='\u{06F9}')
}

/// Vowel signs and points, which stand on the letter before them.
pub(crate) fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{0591}'..='\u{05BD}' | '\u{05BF}' | '\u{05C1}' | '\u{05C2}' | '\u{05C4}' | '\u{05C5}'
        | '\u{05C7}' | '\u{0610}'..='\u{061A}' | '\u{064B}'..='\u{065F}' | '\u{0670}'
        | '\u{06D6}'..='\u{06DC}' | '\u{06DF}'..='\u{06E4}' | '\u{06E7}' | '\u{06E8}'
        | '\u{06EA}'..='\u{06ED}')
}

pub(crate) fn has_rtl(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(|c| is_rtl_char(c) && c.is_alphabetic() && !is_mark(c))
}

/// What a word counts as: one letter from right to left decides, then a Latin one, then a digit.
fn class(text: &str) -> Class {
    if has_rtl(text) {
        return Class::Rtl;
    }
    let mut class = Class::Neutral;
    for c in text.chars() {
        if is_digit(c) {
            class = Class::Digit;
        } else if c.is_alphabetic() && !is_mark(c) {
            return Class::Ltr;
        }
    }
    class
}

/// Whether text of these words runs from right to left, by the number of words.
pub(crate) fn mostly_rtl<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut rtl, mut ltr) = (0usize, 0usize);
    for text in texts {
        match class(text) {
            Class::Rtl => rtl += 1,
            Class::Ltr => ltr += 1,
            Class::Digit | Class::Neutral => {}
        }
    }
    rtl > ltr
}

/// A word (or a letter) and the space it takes across the line.
#[derive(Clone, Copy)]
pub(crate) struct Piece<'a> {
    pub text: &'a str,
    pub x0: f32,
    pub x1: f32,
    /// Line height in the same units.
    pub h: f32,
}

/// The stretches of a line, given from left to right, that run against its direction.
fn opposite_runs(pieces: &[Piece<'_>], rtl: bool) -> Vec<Range<usize>> {
    let (own, other) = if rtl {
        (Class::Rtl, Class::Ltr)
    } else {
        (Class::Ltr, Class::Rtl)
    };
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut run: Option<Range<usize>> = None;
    let mut last_x1 = f32::NEG_INFINITY;
    for (i, piece) in pieces.iter().enumerate() {
        if piece.x0 - last_x1 > piece.h * 2.0 {
            // Across a gap as wide as this stands another column or cell.
            runs.extend(run.take());
        }
        last_x1 = piece.x1;
        match class(piece.text) {
            c if c == own => runs.extend(run.take()),
            c if c == other => {
                run = Some(run.map_or(i, |r| r.start)..i + 1);
            }
            // Numbers belong to the Latin words beside them ("Table 1", "3 mg").
            Class::Digit if rtl => match run.as_mut() {
                Some(r) if r.end == i => r.end = i + 1,
                _ => {}
            },
            _ => {}
        }
    }
    runs.extend(run);
    if rtl {
        for run in &mut runs {
            while run.start > 0
                && class(pieces[run.start - 1].text) == Class::Digit
                && pieces[run.start].x0 - pieces[run.start - 1].x1 <= pieces[run.start].h * 2.0
            {
                run.start -= 1;
            }
        }
    }
    runs
}

/// Put the words of one line, given from left to right, in the order they are read. Lines
/// without right-to-left words stay as they are. `rtl` says whether the text around the line runs
/// from right to left; a line that mostly does is taken to do so in any case.
pub(crate) fn logical_order<T>(line: &mut [T], rtl: bool, piece: impl Fn(&T) -> Piece<'_>) {
    if line.iter().any(|w| has_rtl(piece(w).text)) {
        let (runs, all) = turns(&line.iter().map(piece).collect::<Vec<_>>(), rtl);
        turn(line, &runs, all);
    }
}

/// [`logical_order`] for the words of a page, given from left to right.
pub(crate) fn words_in_logical_order<'a, T>(
    line: &mut [T],
    rtl: bool,
    word: impl Fn(&T) -> &'a TextWord,
) {
    if !line.iter().any(|w| has_rtl(&word(w).text)) {
        return;
    }
    let pieces = line.iter().map(|w| {
        let w = word(w);
        Piece {
            text: &w.text,
            x0: w.x,
            x1: w.x + w.w,
            // Page heights are longer than page widths.
            h: w.h * 1.35,
        }
    });
    let (runs, all) = turns(&pieces.collect::<Vec<_>>(), rtl);
    turn(line, &runs, all);
}

/// The stretches of a line to turn round, and whether to turn the whole line round after that.
fn turns(pieces: &[Piece<'_>], rtl: bool) -> (Vec<Range<usize>>, bool) {
    let rtl = rtl || mostly_rtl(pieces.iter().map(|p| p.text));
    (opposite_runs(pieces, rtl), rtl)
}

fn turn<T>(line: &mut [T], runs: &[Range<usize>], all: bool) {
    for run in runs {
        line[run.clone()].reverse();
    }
    if all {
        line.reverse();
    }
}

/// Letters that PDFs hold in the shape they have beside others (`ﺑ`, `ﻼ`), as plain letters.
pub(crate) fn plain_letters(text: &mut String) {
    let shaped = |c| matches!(c, '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}');
    if !text.is_ascii() && text.chars().any(shaped) {
        *text = text.nfkc().filter(|c| *c != ' ').collect();
    }
}

/// A letter as painted.
pub(crate) trait Letter {
    fn text(&self) -> &str;
    fn x(&self) -> (f32, f32);
}

/// Put the letters of one line from left to right, with every vowel sign after its letter.
pub(crate) fn letters_from_left<T: Letter>(line: &mut Vec<T>) {
    let marks = |g: &T| !g.text().is_empty() && g.text().chars().all(is_mark);
    let (signs, mut letters): (Vec<T>, Vec<T>) = line.drain(..).partition(marks);
    letters.sort_by(|a, b| a.x().0.total_cmp(&b.x().0));
    // A space without a width of its own starts where the letter to its right does.
    for i in 1..letters.len() {
        let ((a0, a1), (b0, _)) = (letters[i - 1].x(), letters[i].x());
        let is_space = |g: &T| g.text().trim().is_empty();
        if is_space(&letters[i]) && !is_space(&letters[i - 1]) && b0 - a0 < (a1 - a0) * 0.25 {
            letters.swap(i - 1, i);
        }
    }
    // Bold text is often the same letter painted twice, a little apart.
    letters.dedup_by(|b, a| {
        let ((a0, a1), (b0, _)) = (a.x(), b.x());
        a.text() == b.text() && !a.text().trim().is_empty() && b0 - a0 < (a1 - a0) * 0.2
    });
    let mut on: Vec<Vec<T>> = Vec::new();
    on.resize_with(letters.len(), Vec::new);
    let mut free = Vec::new();
    for sign in signs {
        let (x0, x1) = sign.x();
        let middle = (x0 + x1) / 2.0;
        let distance = |g: &T| {
            let (g0, g1) = g.x();
            (g0 - middle).max(middle - g1).max(0.0)
        };
        let nearest = (0..letters.len())
            .filter(|&i| !letters[i].text().trim().is_empty())
            .min_by(|&a, &b| distance(&letters[a]).total_cmp(&distance(&letters[b])));
        match nearest {
            Some(i) => on[i].push(sign),
            None => free.push(sign),
        }
    }
    for (letter, signs) in letters.into_iter().zip(on) {
        line.push(letter);
        line.extend(signs);
    }
    line.append(&mut free);
}

fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        other => other,
    }
}

fn is_opening(c: char) -> Option<bool> {
    match c {
        '(' | '[' | '{' | '«' | '‹' => Some(true),
        ')' | ']' | '}' | '»' | '›' => Some(false),
        _ => None,
    }
}

/// Some PDFs name a bracket by how it looks, others by what it means: in text from right to left
/// the bracket that opens looks like `)`. At the left edge of a word stands one that looks like
/// `(`. Positive for names by the look.
pub(crate) fn bracket_vote(from_left: &[&str]) -> i32 {
    let edge = |text: Option<&&str>, left: bool| {
        text.and_then(|t| t.chars().next())
            .and_then(is_opening)
            .map_or(0, |opening| if opening == left { 1 } else { -1 })
    };
    if from_left.len() < 2 {
        return 0;
    }
    edge(from_left.first(), true) + edge(from_left.last(), false)
}

/// Punctuation that stands to the left of the Latin word or number it follows, in text from
/// right to left ("1- Introduction").
fn is_trailing_punctuation(text: &str) -> bool {
    matches!(
        text,
        "." | "," | ";" | ":" | "!" | "?" | "%" | "…" | "-" | "–" | "،" | "؛" | "؟" | "٪" | "۔"
    )
}

/// A word inside a line from right to left, from its letters from left to right.
pub(crate) fn word_in_rtl_line(from_left: &[&str], brackets_by_look: bool) -> String {
    let len = from_left.iter().map(|t| t.len()).sum();
    let mut out = String::with_capacity(len);
    let push = |out: &mut String, text: &str, mirror: bool| match text.chars().next() {
        Some(c) if mirror && is_opening(c).is_some() => out.push(mirrored(c)),
        _ => out.push_str(text),
    };
    let has_letters = |t: &&str| class(t) != Class::Neutral;
    if from_left.iter().any(has_letters) && !from_left.iter().any(|t| has_rtl(t)) {
        // A Latin word or a number is read as it looks, but for the punctuation on its left.
        let moved = from_left
            .iter()
            .take_while(|t| is_trailing_punctuation(t))
            .count();
        let moved = if moved == from_left.len() { 0 } else { moved };
        for text in &from_left[moved..] {
            push(&mut out, text, !brackets_by_look);
        }
        for text in from_left[..moved].iter().rev() {
            out.push_str(text);
        }
        return out;
    }
    // Vowel signs follow their letter; `i` runs over letters with their signs, from the right.
    let is_sign = |t: &str| !t.is_empty() && t.chars().all(is_mark);
    let mut end = from_left.len();
    while end > 0 {
        let mut start = end - 1;
        while start > 0 && is_sign(from_left[start]) {
            start -= 1;
        }
        if matches!(class(from_left[start]), Class::Ltr | Class::Digit) {
            // A Latin part or a number: back to its left end, over what joins it ("12.5").
            let mut first = start;
            while first > 0 {
                let joined = match class(from_left[first - 1]) {
                    Class::Ltr | Class::Digit => 1,
                    Class::Neutral
                        if first > 1
                            && is_opening(from_left[first - 1].chars().next().unwrap_or(' '))
                                .is_none()
                            && matches!(class(from_left[first - 2]), Class::Ltr | Class::Digit) =>
                    {
                        2
                    }
                    _ => break,
                };
                first -= joined;
            }
            for text in &from_left[first..end] {
                out.push_str(text);
            }
            end = first;
            continue;
        }
        push(&mut out, from_left[start], brackets_by_look);
        for text in &from_left[start + 1..end] {
            out.push_str(text);
        }
        end = start;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &[&str], rtl: bool) -> String {
        let mut items: Vec<(usize, &str)> = words.iter().copied().enumerate().collect();
        logical_order(&mut items, rtl, |(i, text)| Piece {
            text,
            x0: *i as f32,
            x1: *i as f32 + 0.8,
            h: 0.5,
        });
        items.iter().map(|w| w.1).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn words_are_read_from_the_right_and_latin_ones_from_the_left() {
        // As on the page, from the left.
        assert_eq!(line(&["است", "Support", "Vector", "Machine", "مدل"], true), "مدل Support Vector Machine است");
        assert_eq!(line(&["دارد", "Table", "1", "در"], true), "در Table 1 دارد");
        assert_eq!(line(&["است", "1403", "سال"], true), "سال 1403 است");
        assert_eq!(line(&["the", "word", "עולם", "שלום", "means"], false), "the word שלום עולם means");
        assert_eq!(line(&["plain", "words", "stay"], true), "plain words stay");
    }

    #[test]
    fn letters_of_a_word_are_put_in_reading_order() {
        let word = |letters: &[&str], look| word_in_rtl_line(letters, look);
        assert_eq!(word(&["ت", "س", "ا"], true), "است");
        // A joined pair is one letter on the page.
        assert_eq!(word(&["م", "لا", "س"], true), "سلام");
        assert_eq!(word(&[".", "ת", "י", "ב"], true), "בית.");
        assert_eq!(word(&["(", "ن", "ا", "ر", "ی", "ا", ")"], true), "(ایران)");
        assert_eq!(word(&[")", "ن", "ا", "ر", "ی", "ا", "("], false), "(ایران)");
        assert_eq!(word(&["ا", "1", "9", "-", "د"], true), "د-19ا");
        assert_eq!(word(&[".", "E", "H", "R"], true), "EHR.");
        assert_eq!(word(&["٪", "۲", "۰"], true), "۲۰٪");
        assert_eq!(word(&["-", "1"], true), "1-");
        assert_eq!(word(&["»"], true), "«");
        assert_eq!(word(&["ب", "\u{064E}", "ك"], true), "كب\u{064E}");
    }

    #[test]
    fn shaped_letters_become_plain_ones() {
        let mut text = "ﺳﻼم".to_owned();
        plain_letters(&mut text);
        assert_eq!(text, "سلام");
        let mut latin = "ﬁne".to_owned();
        plain_letters(&mut latin);
        assert_eq!(latin, "ﬁne", "Latin joined letters are not touched");
    }

    /// A page with these lines, painted as they look, from the left (as Word does), or letter by
    /// letter in reading order, going left (as other programs do). `F2` has the letters.
    fn page(lines: &[&str], from_left: bool) -> Vec<TextWord> {
        // Width of the Helvetica letter that stands for every one of ours, and of a space.
        const WIDTH: f32 = 0.556 * 12.0;
        const SPACE: f32 = 0.278 * 12.0;
        const CODES: &[u8] = b"abdeghnopqu0123456789LABCDEFGHIJKMNOPQRSTUVWXYZ";
        let mut letters: Vec<char> = Vec::new();
        let mut content = String::from("BT /F2 12 Tf ");
        let mut y = 700.0;
        for line in lines {
            // The painted order from the right: numbers and Latin words turned round.
            let mut from_right: Vec<char> = Vec::new();
            for (i, word) in line.split(' ').enumerate() {
                if i > 0 {
                    from_right.push(' ');
                }
                let ltr = |c: char| c.is_ascii_alphanumeric();
                let mut parts = word.chars().collect::<Vec<_>>();
                for part in parts.chunk_by_mut(|a, b| ltr(*a) && ltr(*b)) {
                    part.reverse();
                }
                from_right.extend(parts);
            }
            let mut x = 500.0;
            let mut painted: Vec<(f32, u8)> = Vec::new();
            for c in from_right {
                let (code, width) = if c == ' ' {
                    (b' ', SPACE)
                } else {
                    let at = letters.iter().position(|l| *l == c).unwrap_or_else(|| {
                        letters.push(c);
                        letters.len() - 1
                    });
                    (CODES[at], WIDTH)
                };
                x -= width;
                painted.push((x, code));
            }
            if from_left {
                painted.reverse();
            }
            for (x, code) in painted {
                content.push_str(&format!("1 0 0 1 {x} {y} Tm <{code:02X}> Tj "));
            }
            y -= 16.0;
        }
        content.push_str("ET");
        let texts: Vec<String> = letters.iter().map(char::to_string).collect();
        let map: Vec<(u8, &str)> = (texts.iter().enumerate())
            .map(|(i, text)| (CODES[i], text.as_str()))
            .collect();
        let bytes = crate::test_pdf::pdf_with_pages(&[content], &map);
        let doc = crate::PdfDocumentData::from_bytes(bytes).expect("open");
        doc.words_of_pages(&[0]).remove(0).1
    }

    const ARABIC: [&str; 2] = ["هذا نص عربي يقول إن سنة 2024", "كانت جيدة. وهو نص قصير."];
    const HEBREW: [&str; 2] = ["זה משפט 12 אחד בעברית עם Zinc", "ועוד שורה. סוף הטקסט."];

    #[test]
    fn arabic_and_hebrew_pages_read_the_same_however_they_are_painted() {
        for lines in [ARABIC, HEBREW] {
            for from_left in [true, false] {
                let words = page(&lines, from_left);
                let text = |line: u32| {
                    let own = words.iter().filter(|w| w.line == line);
                    own.map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
                };
                assert_eq!([text(0), text(1)], lines, "from left: {from_left}");
            }
        }
    }

    #[test]
    fn arabic_text_can_be_found_selected_and_read() {
        let words = page(&ARABIC, true);

        let find = |query: &str| {
            let text = crate::find_text::PageFindText::from_words(&words).expect("text");
            let mut hits = Vec::new();
            text.search(0, &crate::find_text::normalize_query(query), &mut hits, 9);
            hits
        };
        assert_eq!(find("نص عربي").len(), 1);
        // The first two letters of a word are marked at its right end.
        let word = words.iter().find(|w| w.text == "قصير.").expect("word");
        let hit = &find("قص")[0].rects[0];
        assert!((hit.x + hit.w - (word.x + word.w)).abs() < 0.001 && hit.w < word.w * 0.5);

        let center = |text: &str| {
            let w = words.iter().find(|w| w.text == text).expect("word");
            (w.x + w.w / 2.0, w.y + w.h / 2.0)
        };
        let (_, selected) =
            crate::word_selection::compute_word_selection(&words, center("سنة"), center("جيدة."));
        assert_eq!(selected, "سنة 2024 كانت جيدة.");

        let layout = crate::reading_view::speech_lines_for_test(&words);
        assert_eq!(layout, ARABIC);
    }
}
