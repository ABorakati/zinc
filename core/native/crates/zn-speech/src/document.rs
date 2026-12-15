//! Build the list of sentences a voice reads, each tied to the PDF words it came from.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::layout::{
    analyse_analyzed_page, analyse_page, join_layout_line_text, layout_line_in_margin_zone,
    mark_page_turn, LayoutLine, Line, LineKind, PlacedWord,
};
use crate::replace::{compile_all, CompiledReplacement, Replacement};
use crate::verbalize::{is_formula, speak_word, WordContext};

/// A word on a page: the page index and the word's index in that page's word list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WordRef {
    pub page: usize,
    pub word: usize,
}

/// How displayed equations are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MathReading {
    /// Read the equation symbol by symbol ("E equals m c squared").
    #[default]
    Read,
    /// Say only "Equation 3.2" and move on.
    Announce,
    /// Leave displayed equations out.
    Skip,
}

impl MathReading {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Announce => "announce",
            Self::Skip => "skip",
        }
    }

    pub fn from_pref(value: &str) -> Self {
        match value {
            "announce" => Self::Announce,
            "skip" => Self::Skip,
            _ => Self::Read,
        }
    }
}

/// Choices that change what is said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechOptions {
    pub math: MathReading,
    /// Spell chemical formulas element by element.
    pub chemistry: bool,
    /// Leave out citation markers: `[12]`, `[3–5]`, `(Smith et al., 2020)`, superscript `¹²`.
    pub skip_citations: bool,
    /// Leave out the reference list.
    pub skip_references: bool,
    /// Say web and DOI links as "link".
    pub shorten_links: bool,
    pub replacements: Vec<Replacement>,
}

impl Default for SpeechOptions {
    fn default() -> Self {
        Self {
            math: MathReading::Read,
            chemistry: true,
            skip_citations: true,
            skip_references: true,
            shorten_links: true,
            replacements: Vec::new(),
        }
    }
}

/// What a sentence is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentenceKind {
    Text,
    Heading,
    Equation,
}

/// Part of the spoken text and the written words it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpokenSpan {
    /// Byte range in [`Sentence::spoken`].
    pub spoken: Range<usize>,
    /// Range in [`Sentence::words`].
    pub words: Range<usize>,
}

/// One sentence (or heading, or displayed equation) to speak.
#[derive(Debug, Clone)]
pub struct Sentence {
    /// The PDF words, in reading order (they may run across a column or a page).
    pub words: Vec<WordRef>,
    /// The text as written.
    pub text: String,
    /// The text to give the voice.
    pub spoken: String,
    pub spans: Vec<SpokenSpan>,
    /// Paragraph number, counted from the start of the document.
    pub paragraph: usize,
    pub kind: SentenceKind,
}

impl Sentence {
    /// Where to start when reading begins at word `w` partway through this sentence: the byte
    /// offset in [`Self::spoken`] and the index in [`Self::words`]. `None` when `w` is not in
    /// the sentence or is (or comes before) its first spoken word.
    pub fn cut_at(&self, w: WordRef) -> Option<(usize, usize)> {
        let k = self.words.iter().position(|x| *x == w)?;
        let span = self.spans.iter().find(|s| s.words.end > k)?;
        (span.spoken.start > 0).then_some((span.spoken.start, span.words.start))
    }

    /// The written words behind the spoken text at byte `offset`, for word highlighting.
    pub fn words_at(&self, offset: usize) -> &[WordRef] {
        let span = self
            .spans
            .iter()
            .find(|s| s.spoken.contains(&offset))
            .or_else(|| self.spans.iter().rev().find(|s| s.spoken.start <= offset));
        match span {
            Some(s) => self.words.get(s.words.clone()).unwrap_or(&[]),
            None => &[],
        }
    }
}

/// Everything a voice reads in a document, in order.
#[derive(Debug, Clone, Default)]
pub struct SpeechDocument {
    pub sentences: Vec<Sentence>,
    /// Position of each page in reading order.
    page_rank: HashMap<usize, usize>,
    /// Per-page dense reading-order index (`0, 1, 2, ...`) for words on pages reordered by
    /// layout analysis (e.g. XY-Cut++ multi-column PDFs).
    word_order: HashMap<WordRef, usize>,
}

impl SpeechDocument {
    /// Build the sentences from each page's words, pages in reading order.
    pub fn build<'a, W: PlacedWord + 'a>(
        pages: impl IntoIterator<Item = (usize, &'a [W])>,
        options: &SpeechOptions,
    ) -> Self {
        let pages: Vec<(usize, &'a [W])> = pages.into_iter().collect();
        let mut stream = SpeechStream::new(options);
        let mut nearby: Vec<&[W]> = Vec::with_capacity(NEARBY * 2);
        for (k, (page, words)) in pages.iter().enumerate() {
            nearby.clear();
            let lo = k.saturating_sub(NEARBY);
            let hi = (k + NEARBY + 1).min(pages.len());
            for (j, (_, other_words)) in pages.iter().enumerate().take(hi).skip(lo) {
                if j != k {
                    nearby.push(*other_words);
                }
            }
            stream.push_page(*page, words, &nearby);
        }
        stream.finish();
        stream.take()
    }

    /// Build the sentences from each page's words and pre-computed layout lines (e.g. from
    /// XY-Cut++), pages in reading order.
    pub fn build_analyzed<'a, W: PlacedWord + 'a>(
        pages: impl IntoIterator<Item = (usize, &'a [W], &'a [LayoutLine])>,
        options: &SpeechOptions,
    ) -> Self {
        let pages: Vec<(usize, &'a [W], &'a [LayoutLine])> = pages.into_iter().collect();
        // If any page has margin-zone LayoutLines with empty pre-assembled text, materialize
        // their text once so nearby-page furniture detection can match repeated headers/footers.
        let nearby_overrides: Vec<Option<Vec<LayoutLine>>> = pages
            .iter()
            .map(|(_, words, lines)| {
                let needs_text = lines
                    .iter()
                    .any(|l| l.text.is_empty() && layout_line_in_margin_zone(l));
                if !needs_text {
                    return None;
                }
                let margin_lines = lines
                    .iter()
                    .filter(|l| layout_line_in_margin_zone(l))
                    .map(|l| {
                        let mut c = l.clone();
                        if c.text.is_empty() {
                            c.text = join_layout_line_text(words, &l.word_indices);
                        }
                        c
                    })
                    .collect();
                Some(margin_lines)
            })
            .collect();

        let mut stream = SpeechStream::new(options);
        let mut nearby: Vec<&[LayoutLine]> = Vec::with_capacity(NEARBY * 2);
        for (k, (page, words, lines)) in pages.iter().enumerate() {
            nearby.clear();
            let lo = k.saturating_sub(NEARBY);
            let hi = (k + NEARBY + 1).min(pages.len());
            for j in lo..hi {
                if j == k {
                    continue;
                }
                let slice = nearby_overrides[j].as_deref().unwrap_or(pages[j].2);
                nearby.push(slice);
            }
            stream.push_analyzed_page(*page, words, lines, &nearby);
        }
        stream.finish();
        stream.take()
    }

    /// Add sentences made later by the same [`SpeechStream`].
    pub fn append(&mut self, more: SpeechDocument) {
        self.sentences.extend(more.sentences);
        self.page_rank.extend(more.page_rank);
        self.word_order.extend(more.word_order);
    }

    /// The page has been turned into sentences.
    pub fn has_page(&self, page: usize) -> bool {
        self.page_rank.contains_key(&page)
    }

    fn rank(&self, w: WordRef) -> (usize, usize) {
        (
            self.page_rank.get(&w.page).copied().unwrap_or(usize::MAX),
            self.word_order.get(&w).copied().unwrap_or(w.word),
        )
    }

    /// The sentence holding this word, if it is read at all.
    pub fn sentence_containing(&self, w: WordRef) -> Option<usize> {
        self.sentences.iter().position(|s| s.words.contains(&w))
    }

    /// The first sentence at or after this word in reading order.
    pub fn sentence_from(&self, w: WordRef) -> Option<usize> {
        if let Some(i) = self.sentence_containing(w) {
            return Some(i);
        }
        let target = self.rank(w);
        self.sentences
            .iter()
            .position(|s| s.words.iter().any(|x| self.rank(*x) >= target))
    }

    /// The first sentence of the next paragraph.
    pub fn next_paragraph(&self, from: usize) -> Option<usize> {
        let p = self.sentences.get(from)?.paragraph;
        self.sentences.iter().position(|s| s.paragraph > p)
    }

    /// The first sentence of this paragraph, or of the previous one when `from` is already
    /// its first sentence.
    pub fn previous_paragraph(&self, from: usize) -> Option<usize> {
        let p = self.sentences.get(from)?.paragraph;
        let start = self.sentences.iter().position(|s| s.paragraph == p)?;
        if start < from {
            return Some(start);
        }
        let prev_p = self.sentences[..start].last()?.paragraph;
        self.sentences.iter().position(|s| s.paragraph == prev_p)
    }
}

#[derive(Clone)]
struct Token {
    text: String,
    words: Vec<WordRef>,
}

/// How many pages on each side of a page are looked at to find running headers and footers.
pub const NEARBY: usize = 2;

/// Turns pages into sentences one page at a time, in reading order, so reading can start
/// before the rest of the document is ready.
///
/// Give it pages with [`Self::push_page`] and collect what it made with [`Self::take`]. The
/// last sentence of a page is held back until the next page shows whether it carries on, so
/// sentences already taken never change. Call [`Self::finish`] after the last page.
pub struct SpeechStream {
    options: SpeechOptions,
    rules: Vec<CompiledReplacement>,
    /// Sentences made since the last [`Self::take`].
    sentences: Vec<Sentence>,
    /// Pages pushed since the last [`Self::take`], with their place in reading order.
    page_rank: HashMap<usize, usize>,
    /// Per-page reading-order index for words pushed since the last [`Self::take`] on reordered pages.
    word_order: HashMap<WordRef, usize>,
    pages_pushed: usize,
    paragraph: usize,
    /// Something has been read in paragraph number `paragraph`.
    para_has_content: bool,
    in_references: bool,
    /// The paragraph being read, which may run on to the next page.
    para: Vec<Token>,
    /// Tokens at the start of `para` already made into sentences.
    para_done: usize,
    /// The last line read, to tell whether the next page starts a new paragraph.
    last_line: Option<Line>,
}

impl SpeechStream {
    pub fn new(options: &SpeechOptions) -> Self {
        Self {
            options: options.clone(),
            rules: compile_all(&options.replacements),
            sentences: Vec::new(),
            page_rank: HashMap::new(),
            word_order: HashMap::new(),
            pages_pushed: 0,
            paragraph: 0,
            para_has_content: false,
            in_references: false,
            para: Vec::new(),
            para_done: 0,
            last_line: None,
        }
    }

    /// Add the next page in reading order. `nearby` are the words of up to [`NEARBY`] pages on
    /// each side, used only to recognise running headers and footers.
    pub fn push_page<W: PlacedWord>(&mut self, page: usize, words: &[W], nearby: &[&[W]]) {
        let lines = analyse_page(page, words, nearby);
        self.push_lines(page, words, lines);
    }

    /// Add the next page in reading order using pre-computed layout lines (e.g. from XY-Cut++).
    /// `nearby_lines` are the layout lines of up to [`NEARBY`] pages on each side, used only to
    /// recognise running headers and footers.
    pub fn push_analyzed_page<W: PlacedWord>(
        &mut self,
        page: usize,
        words: &[W],
        lines: &[LayoutLine],
        nearby_lines: &[&[LayoutLine]],
    ) {
        let lines = analyse_analyzed_page(page, words, lines, nearby_lines);
        self.push_lines(page, words, lines);
    }

    fn push_lines<W: PlacedWord>(&mut self, page: usize, words: &[W], mut lines: Vec<Line>) {
        self.page_rank.insert(page, self.pages_pushed);
        self.pages_pushed += 1;
        self.record_word_order(&lines);
        mark_page_turn(self.last_line.as_ref(), &mut lines);
        if let Some(last) = lines.iter().rev().find(|l| l.kind != LineKind::Furniture) {
            self.last_line = Some(last.clone());
        }
        self.run(&lines, words);
        self.make_finished_sentences();
    }

    fn record_word_order(&mut self, lines: &[Line]) {
        let mut prev: Option<usize> = None;
        let mut total = 0usize;
        let mut monotonic = true;
        for line in lines {
            total += line.words.len();
            if monotonic {
                for &w in &line.words {
                    if prev.is_some_and(|p| w <= p) {
                        monotonic = false;
                        break;
                    }
                    prev = Some(w);
                }
            }
        }
        if monotonic {
            return;
        }
        self.word_order.reserve(total);
        let mut ord = 0usize;
        for line in lines {
            for &word in &line.words {
                self.word_order
                    .entry(WordRef {
                        page: line.page,
                        word,
                    })
                    .or_insert_with(|| {
                        let idx = ord;
                        ord += 1;
                        idx
                    });
            }
        }
    }

    /// No more pages: the last paragraph is complete.
    pub fn finish(&mut self) {
        self.flush_tokens();
    }

    /// The sentences (and pages) made since the last call.
    pub fn take(&mut self) -> SpeechDocument {
        SpeechDocument {
            sentences: std::mem::take(&mut self.sentences),
            page_rank: std::mem::take(&mut self.page_rank),
            word_order: std::mem::take(&mut self.word_order),
        }
    }
}

fn is_references_heading(text: &str) -> bool {
    let t = text
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c.is_whitespace())
        .trim_end_matches(['.', ':'])
        .to_lowercase();
    matches!(
        t.as_str(),
        "references" | "bibliography" | "literature cited" | "works cited" | "references and notes"
    )
}

fn ends_with_hyphen(text: &str) -> bool {
    text.chars().count() > 1 && text.ends_with(['-', '‐', '\u{00AD}'])
}

impl SpeechStream {
    fn run<W: PlacedWord>(&mut self, lines: &[Line], words: &[W]) {
        let mut i = 0usize;
        while i < lines.len() {
            let line = &lines[i];
            match line.kind {
                LineKind::Furniture => {
                    i += 1;
                    continue;
                }
                LineKind::Heading => {
                    self.new_paragraph();
                    self.in_references = is_references_heading(&line.text);
                    if !(self.in_references && self.options.skip_references) {
                        let tokens = tokens_of(&[line], words);
                        self.push_sentence(tokens, SentenceKind::Heading, None);
                        self.new_paragraph();
                    }
                    i += 1;
                    continue;
                }
                LineKind::Equation => {
                    // Inside a sentence ("we have"), the equation stays in its paragraph.
                    if line.para_before {
                        self.new_paragraph();
                    } else {
                        self.flush_tokens();
                    }
                    // A displayed equation may run over several lines; its number ends it.
                    let mut block = vec![line];
                    let mut label = line.label.clone();
                    let mut j = i + 1;
                    while label.is_none() && j < lines.len() {
                        match lines[j].kind {
                            LineKind::Furniture => j += 1,
                            LineKind::Equation => {
                                block.push(&lines[j]);
                                label = lines[j].label.clone();
                                j += 1;
                            }
                            _ => break,
                        }
                    }
                    i = j;
                    if self.in_references && self.options.skip_references {
                        continue;
                    }
                    let tokens = tokens_of(&block, words);
                    match self.options.math {
                        MathReading::Skip => {}
                        MathReading::Announce | MathReading::Read => {
                            self.push_sentence(tokens, SentenceKind::Equation, Some(label));
                        }
                    }
                    continue;
                }
                LineKind::Body => {
                    if line.para_before {
                        self.new_paragraph();
                    }
                    if !(self.in_references && self.options.skip_references) {
                        append_line(&mut self.para, line, words);
                    }
                    i += 1;
                }
            }
        }
    }

    /// Make sentences of the paragraph's finished sentences, keeping the last one back in
    /// case it runs on to the next page.
    fn make_finished_sentences(&mut self) {
        let ranges = split_sentences(&self.para);
        let Some((_, finished)) = ranges.split_last() else {
            return;
        };
        for range in finished {
            if range.start >= self.para_done {
                let tokens = self.para[range.clone()].to_vec();
                self.push_sentence(tokens, SentenceKind::Text, None);
                self.para_done = range.end;
            }
        }
    }

    /// Make sentences of the words read so far, staying in the same paragraph.
    fn flush_tokens(&mut self) {
        let tokens = std::mem::take(&mut self.para);
        let done = std::mem::take(&mut self.para_done);
        for range in split_sentences(&tokens) {
            if range.start >= done {
                self.push_sentence(tokens[range].to_vec(), SentenceKind::Text, None);
            }
        }
    }

    /// Finish the paragraph; what comes next is a new one.
    fn new_paragraph(&mut self) {
        self.flush_tokens();
        if self.para_has_content {
            self.paragraph += 1;
            self.para_has_content = false;
        }
    }

    fn push_sentence(&mut self, mut tokens: Vec<Token>, kind: SentenceKind, label: Option<Option<String>>) {
        // The equation number is shown, not read: "(3.1)" at the end of the line.
        if let Some(Some(l)) = label.as_ref()
            && self.options.math == MathReading::Read
                && tokens.last().is_some_and(|t| t.text == format!("({l})"))
            {
                let last = tokens.pop();
                if let (Some(last), Some(prev)) = (last, tokens.last_mut()) {
                    prev.words.extend(last.words);
                }
            }
        if tokens.is_empty() {
            return;
        }
        let mut words = Vec::new();
        let mut word_ranges = Vec::with_capacity(tokens.len());
        for t in &tokens {
            let start = words.len();
            words.extend_from_slice(&t.words);
            word_ranges.push(start..words.len());
        }
        let text = tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");

        let (spoken, spans) = if kind == SentenceKind::Equation
            && self.options.math == MathReading::Announce
        {
            let spoken = match label.flatten() {
                Some(l) => format!("Equation {l}."),
                None => "Equation.".to_owned(),
            };
            let spans = vec![SpokenSpan {
                spoken: 0..spoken.len(),
                words: 0..words.len(),
            }];
            (spoken, spans)
        } else {
            self.speak_tokens(&tokens, &word_ranges, kind == SentenceKind::Equation)
        };
        if !spoken.chars().any(char::is_alphanumeric) {
            return;
        }
        self.para_has_content = true;
        self.sentences.push(Sentence {
            words,
            text,
            spoken,
            spans,
            paragraph: self.paragraph,
            kind,
        });
    }

    fn speak_tokens(
        &self,
        tokens: &[Token],
        word_ranges: &[Range<usize>],
        equation: bool,
    ) -> (String, Vec<SpokenSpan>) {
        let mut atoms: Vec<Atom> = Vec::new();
        for (k, t) in tokens.iter().enumerate() {
            if k > 0 {
                atoms.push(Atom::plain(' ', k - 1));
            }
            atoms.extend(t.text.chars().map(|c| Atom::plain(c, k)));
        }

        if self.options.skip_citations {
            remove_matches(&mut atoms, citation_patterns());
            remove_narrative_years(&mut atoms);
        }
        if let Some(dots) = dots_pattern() {
            // "x₁ · · · xₙ": one "dot dot dot", not "times times times".
            replace_matches(&mut atoms, dots, |_| "dot dot dot".to_owned());
        }
        if let Some(links) = link_pattern().filter(|_| self.options.shorten_links) {
            replace_matches(&mut atoms, links, |_| "link".to_owned());
        }
        for rule in &self.rules {
            let text: String = atoms.iter().map(|a| a.c).collect();
            let hits = rule.hits(&text);
            if hits.is_empty() {
                continue;
            }
            let map = byte_to_atom(&atoms);
            for hit in hits.iter().rev() {
                let (a0, a1) = (map[hit.start], map[hit.end]);
                splice_verbatim(&mut atoms, a0, a1, &hit.say);
            }
        }

        let ctx = WordContext {
            chemistry: self.options.chemistry,
            reaction: self.options.chemistry && tokens.iter().any(|t| is_formula(&t.text)),
            skip_citations: self.options.skip_citations,
            equation,
        };

        let mut spoken = String::new();
        let mut spans = Vec::new();
        let mut before = String::new();
        for piece in atoms.split(|a| a.c.is_whitespace()).filter(|p| !p.is_empty()) {
            let written: String = piece.iter().map(|a| a.c).collect();
            let verbatim = piece.iter().any(|a| a.verbatim);
            // A small white circle after "f" or "δ(y)" is composition; elsewhere a bullet.
            let composes = written == "\u{25E6}"
                && (before.ends_with(')') || before.chars().count() == 1 && before.chars().all(char::is_alphabetic));
            let said = if composes {
                "composed with".to_owned()
            } else if matches!(written.as_str(), "\u{25E6}" | "\u{2022}") {
                // A list bullet is not read.
                String::new()
            } else if verbatim {
                written.clone()
            } else {
                speak_word(&written, ctx)
            };
            before = written;
            let said = said.trim();
            if said.is_empty() {
                continue;
            }
            let attaches = !said.chars().any(char::is_alphanumeric);
            if !spoken.is_empty() && !attaches {
                spoken.push(' ');
            }
            let start = spoken.len();
            spoken.push_str(said);
            if attaches {
                continue;
            }
            let lo = piece.iter().map(|a| a.lo).min().unwrap_or(0);
            let hi = piece.iter().map(|a| a.hi).max().unwrap_or(0);
            let words = match (word_ranges.get(lo), word_ranges.get(hi)) {
                (Some(a), Some(b)) => a.start..b.end,
                _ => 0..0,
            };
            spans.push(SpokenSpan {
                spoken: start..spoken.len(),
                words,
            });
        }
        (spoken, spans)
    }
}

fn tokens_of<W: PlacedWord>(lines: &[&Line], words: &[W]) -> Vec<Token> {
    let mut tokens = Vec::new();
    for line in lines {
        append_line(&mut tokens, line, words);
    }
    tokens
}

/// Add a line's words, joining a word hyphenated across the line break.
fn append_line<W: PlacedWord>(tokens: &mut Vec<Token>, line: &Line, words: &[W]) {
    let mut first = true;
    for &i in &line.words {
        let Some(text) = words.get(i).map(PlacedWord::text).filter(|t| !t.is_empty()) else {
            continue;
        };
        let w = WordRef {
            page: line.page,
            word: i,
        };
        if first {
            first = false;
            if let Some(prev) = tokens.last_mut().filter(|t| ends_with_hyphen(&t.text)) {
                let next_lower = text.chars().next().is_some_and(char::is_lowercase);
                if next_lower || prev.text.ends_with('\u{00AD}') {
                    prev.text.pop();
                }
                prev.text.push_str(text);
                prev.words.push(w);
                continue;
            }
        }
        tokens.push(Token {
            text: text.to_owned(),
            words: vec![w],
        });
    }
}

/// One character of a sentence on its way to the voice, with the tokens it came from.
#[derive(Debug, Clone, Copy)]
struct Atom {
    c: char,
    lo: usize,
    hi: usize,
    /// Typed by the person in a replacement: spoken as written.
    verbatim: bool,
}

impl Atom {
    fn plain(c: char, token: usize) -> Self {
        Self {
            c,
            lo: token,
            hi: token,
            verbatim: false,
        }
    }
}

/// For each byte offset of the atoms' text (and one past the end), the atom index.
fn byte_to_atom(atoms: &[Atom]) -> Vec<usize> {
    let mut map = Vec::new();
    for (i, a) in atoms.iter().enumerate() {
        for _ in 0..a.c.len_utf8() {
            map.push(i);
        }
    }
    map.push(atoms.len());
    map
}

fn splice_verbatim(atoms: &mut Vec<Atom>, a0: usize, a1: usize, say: &str) {
    if a0 >= a1 || a1 > atoms.len() {
        return;
    }
    let lo = atoms[a0..a1].iter().map(|a| a.lo).min().unwrap_or(0);
    let hi = atoms[a0..a1].iter().map(|a| a.hi).max().unwrap_or(lo);
    let new: Vec<Atom> = say
        .chars()
        .map(|c| Atom {
            c,
            lo,
            hi,
            verbatim: true,
        })
        .collect();
    atoms.splice(a0..a1, new);
}

fn remove_matches(atoms: &mut Vec<Atom>, patterns: &[Regex]) {
    for re in patterns {
        let text: String = atoms.iter().map(|a| a.c).collect();
        let ranges: Vec<(usize, usize)> = re.find_iter(&text).map(|m| (m.start(), m.end())).collect();
        if ranges.is_empty() {
            continue;
        }
        let map = byte_to_atom(atoms);
        for (b0, b1) in ranges.into_iter().rev() {
            let (mut a0, a1) = (map[b0], map[b1]);
            // Drop the space before "word [12]." so no gap is left before the full stop.
            if a0 > 0 && atoms[a0 - 1].c == ' ' {
                a0 -= 1;
            }
            atoms.drain(a0..a1);
        }
    }
}

fn replace_matches(atoms: &mut Vec<Atom>, re: &Regex, say: impl Fn(&str) -> String) {
    let text: String = atoms.iter().map(|a| a.c).collect();
    let hits: Vec<(usize, usize, String)> = re
        .find_iter(&text)
        .map(|m| (m.start(), m.end(), say(m.as_str())))
        .collect();
    if hits.is_empty() {
        return;
    }
    let map = byte_to_atom(atoms);
    for (b0, b1, s) in hits.into_iter().rev() {
        splice_verbatim(atoms, map[b0], map[b1], &s);
    }
}

/// "Smith et al. (2020) showed" → "Smith et al. showed".
fn remove_narrative_years(atoms: &mut Vec<Atom>) {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| {
            Regex::new(
                r"(?:et al\.|\p{Lu}[\p{L}'’-]+)(\s*\(\s*(?:19|20)\d{2}[a-z]?(?:\s*[,;]\s*(?:19|20)\d{2}[a-z]?)*\s*\))",
            )
            .ok()
        })
        .as_ref()
    else {
        return;
    };
    let text: String = atoms.iter().map(|a| a.c).collect();
    let ranges: Vec<(usize, usize)> = re
        .captures_iter(&text)
        .filter_map(|c| c.get(1).map(|m| (m.start(), m.end())))
        .collect();
    let map = byte_to_atom(atoms);
    for (b0, b1) in ranges.into_iter().rev() {
        atoms.drain(map[b0]..map[b1]);
    }
}

fn citation_patterns() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        let seg = r"(?:(?:see|e\.g\.|cf\.|i\.e\.),?\s+)?\p{Lu}[\p{L}'’-]+(?:\s+(?:et\s+al\.?|and|&|\p{Lu}[\p{L}'’-]+))*,?\s+(?:19|20)\d{2}[a-z]?(?:,\s*(?:pp?\.\s*)?\d+(?:[–-]\d+)?)?";
        [
            r"\[\s*\d+[a-z]?(?:\s*[,;–—-]\s*\d+[a-z]?)*\s*\]".to_owned(),
            format!(r"\(\s*{seg}(?:\s*;\s*{seg})*\s*\)"),
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// Three or more centred dots, as a typeset `⋯` comes out of a PDF (`· · ·`).
fn dots_pattern() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[·⋅∙](?:\s*[·⋅∙]){2,}").ok())
        .as_ref()
}

fn link_pattern() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:https?://|www\.|doi:\s*)\S+|\b10\.\d{4,9}/\S+").ok())
        .as_ref()
}

const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "cf", "vs", "viz", "al", "fig", "figs", "eq", "eqs", "eqn", "eqns", "ref", "refs",
    "sec", "secs", "sect", "thm", "thms", "prop", "lem", "cor", "def", "defn", "rem", "ch", "chap",
    "tab", "app", "appx", "suppl", "dr", "mr", "mrs", "ms", "prof", "st", "jr", "sr", "approx",
    "resp", "vol", "vols", "pp", "p", "ed", "eds", "inc", "ltd", "corp", "dept", "univ", "incl",
    "esp", "ca", "u.s", "u.k", "e.u", "a.k.a", "ph.d", "m.sc", "b.sc", "assoc", "proc", "conf",
    "cit", "ibid", "l.c", "w.r.t", "s.t", "a.e", "i.i.d", "r.h.s", "l.h.s",
];

/// Does the token at `i` end a sentence?
fn ends_sentence(tokens: &[Token], i: usize) -> bool {
    let Some(next) = tokens.get(i + 1) else {
        return true;
    };
    let t = tokens[i]
        .text
        .trim_end_matches(['"', '”', '’', '\'', ')', ']', '»']);
    if !t.ends_with(['.', '?', '!', '…']) {
        return false;
    }
    let next_first = next
        .text
        .chars()
        .find(|c| !matches!(c, '"' | '“' | '‘' | '\'' | '(' | '['));
    let next_starts = match next_first {
        Some(c) => !c.is_lowercase(),
        None => true,
    };
    if !next_starts {
        return false;
    }
    if !t.ends_with('.') || t.ends_with("..") {
        return true;
    }
    let core = t.trim_end_matches('.');
    let lower = core.to_lowercase();
    if ABBREVIATIONS.contains(&lower.as_str()) {
        return false;
    }
    // "No. 5", "Nos. 3–4".
    if matches!(core, "No" | "Nos" | "no") && next.text.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    // "1." starting a numbered list or heading.
    if i == 0 && !core.is_empty() && core.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    // A name initial: "J. Smith", "A. B. Jones".
    let one_letter = core.chars().count() == 1 && core.chars().all(char::is_uppercase);
    if one_letter {
        let prev_is_name = i > 0
            && tokens[i - 1]
                .text
                .chars()
                .next()
                .is_some_and(char::is_uppercase);
        let next_is_name = next.text.chars().next().is_some_and(char::is_uppercase);
        let at_start = i == 0 || tokens[i - 1].text.ends_with(['.', '?', '!']);
        if (prev_is_name || at_start) && next_is_name {
            return false;
        }
    }
    true
}

/// Most a sentence may hold before it is split at a semicolon or comma; voices and
/// online services handle long input badly.
const LONG_SENTENCE: usize = 320;

fn split_sentences(tokens: &[Token]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for i in 0..tokens.len() {
        if ends_sentence(tokens, i) {
            out.extend(split_long(tokens, start..i + 1));
            start = i + 1;
        }
    }
    if start < tokens.len() {
        out.extend(split_long(tokens, start..tokens.len()));
    }
    out
}

fn split_long(tokens: &[Token], range: Range<usize>) -> Vec<Range<usize>> {
    let total: usize = tokens[range.clone()].iter().map(|t| t.text.len() + 1).sum();
    if total <= LONG_SENTENCE {
        return vec![range];
    }
    let mut out = Vec::new();
    let mut start = range.start;
    let mut len = 0usize;
    for i in range.clone() {
        len += tokens[i].text.len() + 1;
        let t = &tokens[i].text;
        let soft = t.ends_with([';', ':']) && len > LONG_SENTENCE / 3;
        let comma = t.ends_with(',') && len > LONG_SENTENCE * 2 / 3;
        let hard = len > LONG_SENTENCE * 2;
        if (soft || comma || hard) && i + 1 < range.end {
            out.push(start..i + 1);
            start = i + 1;
            len = 0;
        }
    }
    if start < range.end {
        out.push(start..range.end);
    }
    out
}
