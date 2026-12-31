//! Where words stand apart. Chinese and Japanese are written without spaces, but lines stretched
//! to the width of the column leave gaps between their characters, which look like spaces.

/// A character of Chinese or Japanese writing.
pub(crate) fn is_ideograph(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}')
}

/// The words of a line; for scripts without spaces, about what they would be.
pub(crate) fn word_count(text: &str) -> usize {
    let ideographs = text.chars().filter(|c| is_ideograph(*c)).count();
    text.split_whitespace().count() + ideographs / 2
}

/// Punctuation as wide as an ideograph, with its own room around it.
fn is_wide_punctuation(c: char) -> bool {
    matches!(c, '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301F}'
        | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}'..='\u{FF20}' | '\u{FF3B}'..='\u{FF40}'
        | '\u{FF5B}'..='\u{FF65}')
}

/// Whether a space belongs between `before` and `after`, two words that follow each other.
pub(crate) fn has_space_between(before: &str, after: &str) -> bool {
    let (Some(a), Some(b)) = (before.chars().next_back(), after.chars().next()) else {
        return true;
    };
    if a.is_ascii() && b.is_ascii() {
        return true;
    }
    let punctuation = is_wide_punctuation(a) || is_wide_punctuation(b);
    !(punctuation || is_ideograph(a) && is_ideograph(b))
}

/// Add a word to a text, with the space that belongs between them.
pub(crate) fn push_word(text: &mut String, word: &str) {
    if !text.is_empty() && has_space_between(text, word) {
        text.push(' ');
    }
    text.push_str(word);
}

pub(crate) fn join_words<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut text = String::new();
    for word in words {
        push_word(&mut text, word);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretched_chinese_text_has_no_spaces_and_latin_words_keep_theirs() {
        let words = ["17α", "-", "乙", "炔", "雌", "醇", "（17α-ethinylestradiol", "，", "EE2）", "和", "HPLC", "分析。", "结", "果"];
        assert_eq!(join_words(words), "17α - 乙炔雌醇（17α-ethinylestradiol，EE2）和 HPLC 分析。结果");
        assert_eq!(join_words(["한국어", "문장"]), "한국어 문장");
    }

    #[test]
    fn stretched_chinese_text_is_found_and_copied_without_spaces() {
        let words: Vec<crate::TextWord> = ["己", "二", "烯", "雌", "酚", "含量", "HPLC"]
            .into_iter()
            .enumerate()
            .map(|(i, text)| crate::TextWord {
                text: text.to_owned(),
                x: 0.1 + 0.05 * i as f32,
                y: 0.2,
                w: 0.03,
                h: 0.015,
                line: 0,
                vertical: false,
                style: Default::default(),
            })
            .collect();
        let text = crate::find_text::PageFindText::from_words(&words).expect("text");
        for query in ["二烯雌", "二 烯雌", "含量 hplc"] {
            let mut hits = Vec::new();
            text.search(0, &crate::find_text::normalize_query(query), &mut hits, 9);
            assert_eq!(hits.len(), 1, "{query}");
        }
        let (_, copied) =
            crate::word_selection::compute_word_selection(&words, (0.11, 0.207), (0.42, 0.207));
        assert_eq!(copied, "己二烯雌酚含量 HPLC");
    }
}
