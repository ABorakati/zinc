//! How text is written into the `search` FTS5 table, and how queries for it are written.
//!
//! The `unicode61` tokenizer reads a run of Chinese or Japanese text as one word, so a word in
//! the middle of a sentence could not be found. Every such character therefore becomes a word of
//! its own: a phrase query then finds any run of them, including one- and two-character words.

use std::borrow::Cow;

/// Invisible word break around CJK characters. The tokenizer treats it as a separator, and it is
/// removed again from snippets, so the text reads as it was written.
pub const CJK_BREAK: char = '\u{200B}';

/// Returns `true` for CJK ideographs, Japanese kana, Korean Hangul, and Bopomofo.
#[inline]
pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{11FF}' // Hangul Jamo
            | '\u{3040}'..='\u{309F}' // Hiragana
            | '\u{30A0}'..='\u{30FF}' // Katakana
            | '\u{3100}'..='\u{312F}' // Bopomofo
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
            | '\u{20000}'..='\u{2CEAF}' // CJK Unified Ideographs Extensions B-F
            | '\u{30000}'..='\u{323AF}' // CJK Unified Ideographs Extensions G-I
    )
}

/// Puts [`CJK_BREAK`] around every CJK character. Text without any is returned as it is.
/// Indexed text and query terms must both go through this.
pub fn segment_cjk(text: &str) -> Cow<'_, str> {
    // Every character `is_cjk_char` accepts starts with a UTF-8 byte of 0xE1 or more.
    if text.bytes().all(|b| b < 0xE1) || !text.chars().any(is_cjk_char) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() * 2);
    let mut after_cjk = false;
    for ch in text.chars() {
        let cjk = is_cjk_char(ch);
        if (cjk || after_cjk) && !out.is_empty() {
            out.push(CJK_BREAK);
        }
        out.push(ch);
        after_cjk = cjk;
    }
    Cow::Owned(out)
}
