//! Speech text for Zinc's Read Aloud.
//!
//! [`SpeechDocument::build`] takes the words the PDF reader extracted from each page and
//! returns the sentences a voice should read, in order:
//!
//! - **Reading order.** Running headers and footers, page numbers, margin line numbers and
//!   arXiv stamps are left out. A sentence that runs into the next column or onto the next
//!   page stays one sentence, and a word hyphenated across a line break is joined.
//! - **Sentences.** Split at full stops, but not after "e.g.", "Fig.", "et al." or a name
//!   initial. Headings and displayed equations are read on their own.
//! - **Mathematics and chemistry.** Symbols become words ("x squared", "is less than or
//!   equal to", "alpha"), displayed equations are read, announced by number or skipped,
//!   and chemical formulas are spelled ("H 2 O", "C A 2 plus").
//! - **Citations and links.** Citation markers (`[12]`, `(Smith et al., 2020)`, `¹²`) are left
//!   out and web links are said as "link", each behind a switch.
//! - **Replacements.** The person's own rules run on the written text, in order.
//!
//! Every spoken word keeps a link to the PDF words it came from ([`Sentence::words_at`]), so
//! the reader can highlight the sentence and the word being read.

mod chem;
mod document;
mod layout;
mod replace;
pub mod symbols;
mod verbalize;

pub use chem::speak_formula;
pub use document::{
    MathReading, Sentence, SentenceKind, SpeechDocument, SpeechOptions, SpeechStream, SpokenSpan,
    WordRef, NEARBY,
};
pub use layout::{LayoutLine, PlacedWord};
pub use replace::{compile_all, CompiledReplacement, Replacement};
pub use verbalize::{speak_word, WordContext};

/// Spoken form of a line of text, for previews and voice samples: every word is passed
/// through the same rules as a document, without layout.
pub fn speak_text(text: &str, options: &SpeechOptions) -> String {
    struct Plain<'a>(&'a str, usize);
    impl PlacedWord for Plain<'_> {
        fn text(&self) -> &str {
            self.0
        }
        fn rect(&self) -> (f32, f32, f32, f32) {
            (0.1 + self.1 as f32 * 0.001, 0.5, 0.001, 0.01)
        }
        fn line(&self) -> u32 {
            0
        }
    }
    let words: Vec<Plain<'_>> = text
        .split_whitespace()
        .enumerate()
        .map(|(i, w)| Plain(w, i))
        .collect();
    let doc = SpeechDocument::build([(0usize, words.as_slice())], options);
    doc.sentences
        .iter()
        .map(|s| s.spoken.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests;
