//! Read Aloud for [`ReaderView`]: the bar under the toolbar (play, pause, previous and next
//! sentence, speed, voice), the shading of the sentence and word being read, keeping them in view,
//! and coming back to the same place next time.
//!
//! The text comes from the PDF's words, turned into sentences by `zn_speech` (which spells out
//! mathematics and chemistry, skips running headers, citation markers and the reference list).
//! Voices come from `zn_tts` through the app's one shared speaker.
//!
//! This is a child module of `reader_view` so it can use the reader's private state.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{Anchor, Task, anchored, deferred};
use zn_speech::{
    NEARBY, PlacedWord, SentenceKind, SpeechDocument, SpeechOptions, SpeechStream, WordRef,
};
use zn_ui_state::read_aloud::{self as ra, SpeechEvent};
use zn_ui_theme::spinner;

use super::*;
use crate::pdf_engine::OPEN_WORD_PAGES;

/// How often the reader asks the speaker what happened.
const POLL_EVERY: Duration = Duration::from_millis(30);
/// How often to look while paused or stopped with the bar open: enough to notice changed
/// settings, without waking the computer for nothing.
const IDLE_POLL_EVERY: Duration = Duration::from_millis(250);
/// Speed steps of the bar's − and + buttons.
const SPEED_STEP: f32 = 0.25;

impl PlacedWord for TextWord {
    fn text(&self) -> &str {
        &self.text
    }

    fn rect(&self) -> (f32, f32, f32, f32) {
        (self.x, self.y, self.w, self.h)
    }

    fn line(&self) -> u32 {
        self.line
    }

    fn is_vertical(&self) -> bool {
        self.vertical
    }
}

/// Where reading goes once the pages it needs have been made into sentences.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    /// This word: from the start of its sentence, or from the word itself when `cut`.
    Word { word: WordRef, cut: bool },
    /// The line at this point, on a page whose words have not been pulled out yet.
    Point { page: usize, x: f32, y: f32 },
    /// A phrase selected in Reading View on `page`, matched once `page` is built into sentences.
    Phrase { page: usize, text: String },
    /// The sentence before the one holding this word.
    Before(WordRef),
    /// The paragraph before the one holding this word (or the start of its own paragraph).
    ParagraphBefore(WordRef),
    /// The paragraph after the one holding this word.
    ParagraphAfter(WordRef),
}

type ReadingWordMatchKey = (u64, u64, usize, Option<Range<usize>>);
type ReadingWordMatchCache = RefCell<Option<(ReadingWordMatchKey, Option<(usize, Range<usize>)>)>>;

/// The Read Aloud state of one reader tab, while its bar is open.
///
/// Sentences are made a couple of pages at a time, from the page reading starts on, a little
/// ahead of the voice; pages before it are made only when reading goes back to them.
pub(super) struct ReadAloud {
    /// Sentences made so far (`None` until the first pages are ready).
    doc: Option<Arc<SpeechDocument>>,
    /// Makes sentences of the next pages (`None` while it is working in the background).
    stream: Option<SpeechStream>,
    /// The page (display order) the sentences start on, and the next page to make.
    first_page: usize,
    next_page: usize,
    /// Every page to the end has been made into sentences.
    all_ready: bool,
    /// Some page made so far has text (if none has, the PDF may be scanned).
    saw_words: bool,
    /// Bumped when the sentences are started again, so late background work is dropped.
    generation: u64,
    /// Words of pages the PDF was opened without (past the first ones), pulled out for reading.
    more_words: HashMap<usize, Arc<Vec<TextWord>>>,
    /// Where to go once its pages are ready.
    target: Option<Target>,
    /// The speech options the sentences were made with.
    options: SpeechOptions,
    /// `AppState::read_aloud_seq` last seen, to notice changed settings.
    seen_seq: u64,
    /// Voice and speed of the sentence being read, to restart it when either changes.
    voice: Option<String>,
    speed: f32,
    /// The sentence being read (or the next one to read when paused).
    sentence: usize,
    /// Reading of this sentence starts partway (from a clicked line or selected word): byte
    /// offset in its spoken text and index in its words.
    cut: Option<(usize, usize)>,
    /// The sentences the voice has now, read as one piece so they flow into each other.
    chunk: Option<Chunk>,
    /// The voice gives word times of its own; else they are estimated, and the line being read
    /// is marked rather than the word.
    exact_words: bool,
    /// Start the next piece at this time: a short pause between paragraphs.
    next_at: Option<Instant>,
    /// The next piece is the first after starting or moving, so it is kept short for online
    /// voices, which fetch it before it plays.
    fresh: bool,
    /// Reading (rather than paused or stopped).
    playing: bool,
    /// The speaker has this sentence and has not finished it.
    utterance: Option<u64>,
    /// The voice has started the current sentence (online voices take a moment to fetch it).
    started: bool,
    /// Byte range of the word being spoken, in the sentence's spoken text.
    word: Option<Range<usize>>,
    /// Paused partway through a sentence, so Play resumes rather than restarts it.
    paused_mid_sentence: bool,
    /// Stop after the sentence with this word: the end of the passage an assistant was asked to
    /// read.
    stop_after: Option<WordRef>,
    /// An assistant started this reading, and the user has not moved it since.
    by_assistant: bool,
    reached_end: bool,
    error: Option<String>,
    voice_menu: Option<VoiceMenu>,
    /// Cached Reading View highlight match for the active sentence:
    /// `((ra_generation, reading_tier_a_gen, sentence_index), Option<(child_index, span_slot, byte_range)>)`.
    reading_match_cache: RefCell<Option<((u64, u64, usize), Option<(usize, usize, Range<usize>)>)>>,
    /// Cached Reading View active word/line highlight match:
    /// `((ra_generation, reading_tier_a_gen, sentence_index, word_range), Option<(span_slot, byte_range)>)`.
    reading_word_match_cache: ReadingWordMatchCache,
    /// Last Reading View `child_index` autoscrolled to, avoiding redundant jumps within one block.
    last_followed_reading_child: Option<usize>,
    _poll: Task<()>,
}

impl ReadAloud {
    fn document(&self) -> Option<&Arc<SpeechDocument>> {
        self.doc.as_ref().filter(|_| self.target.is_none())
    }

    /// The user moved the reading: it is theirs now, and no longer ends with the passage.
    fn taken_over(&mut self) {
        self.stop_after = None;
        self.by_assistant = false;
    }

    /// The word reading of the current sentence starts from.
    fn start_word(&self) -> Option<WordRef> {
        let s = self.doc.as_ref()?.sentences.get(self.sentence)?;
        s.words.get(self.cut.map_or(0, |c| c.1)).copied()
    }

    /// Waiting for the voice or for pages to be made, while playing.
    fn busy(&self) -> bool {
        let waiting_for_text = self.document().is_none_or(|d| self.sentence >= d.sentences.len());
        self.playing
            && !self.reached_end
            && (waiting_for_text || (self.utterance.is_some() && !self.started))
    }
}

/// Sentences kept ready ahead of the one being read; fewer and the next pages are made.
const SENTENCES_AHEAD: usize = 12;
/// Pages made into sentences at a time.
const PAGES_AT_ONCE: usize = 2;

/// The longest piece given to the computer's own voice, and to online voices; the first piece
/// after starting is shorter for online voices, so it starts sooner.
const SYSTEM_PIECE: usize = 1500;
const ONLINE_PIECE: usize = 650;
const ONLINE_FIRST_PIECE: usize = 220;
/// Pauses before the next piece: after a paragraph, and between pieces of one paragraph.
const PARAGRAPH_PAUSE: Duration = Duration::from_millis(450);
const PIECE_PAUSE: Duration = Duration::from_millis(150);

/// Sentences given to the voice as one piece so that they flow, with the voice's own pauses
/// and intonation between them: the rest of a paragraph, or as much of it as fits. Headings go
/// alone. The voice's word events are found in it again with [`Chunk::locate`].
#[derive(Debug, Clone, PartialEq)]
struct Chunk {
    first: usize,
    /// One past the last sentence.
    end: usize,
    /// Where reading starts in the first sentence's spoken text.
    cut: usize,
    /// Where each sentence starts in `text`.
    starts: Vec<usize>,
    text: String,
}

impl Chunk {
    fn make(doc: &SpeechDocument, first: usize, cut: usize, limit: usize) -> Option<Self> {
        let s0 = doc.sentences.get(first)?;
        let cut = if s0.spoken.is_char_boundary(cut) { cut } else { 0 };
        let mut text = s0.spoken[cut..].to_owned();
        let mut starts = vec![0];
        let mut end = first + 1;
        if s0.kind != SentenceKind::Heading {
            while let Some(s) = doc.sentences.get(end) {
                let fits = text.len() + 1 + s.spoken.len() <= limit;
                if s.paragraph != s0.paragraph
                    || s.kind == SentenceKind::Heading
                    || s.spoken.trim().is_empty()
                    || !fits
                {
                    break;
                }
                text.push(' ');
                starts.push(text.len());
                text.push_str(&s.spoken);
                end += 1;
            }
        }
        Some(Self {
            first,
            end,
            cut,
            starts,
            text,
        })
    }

    /// Leaves out the sentences from `sentence` on, keeping at least the first one.
    fn end_before(&mut self, sentence: usize) {
        let kept = sentence.saturating_sub(self.first).max(1);
        if kept < self.starts.len() {
            self.text.truncate(self.starts[kept] - 1);
            self.starts.truncate(kept);
            self.end = self.first + kept;
        }
    }

    /// The sentence a byte of `text` belongs to, and the same place in that sentence's spoken
    /// text.
    fn locate(&self, at: usize) -> (usize, usize) {
        let k = self.starts.iter().rposition(|&s| s <= at).unwrap_or(0);
        let offset = at - self.starts[k] + if k == 0 { self.cut } else { 0 };
        (self.first + k, offset)
    }
}

/// The bar's three voice menus: who provides the voice, its language, and the voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoiceMenu {
    Provider,
    Language,
    Voice,
}

/// What an entry of a voice menu picks.
#[derive(Debug, Clone)]
enum VoicePick {
    Provider(ra::ProviderKind),
    Language(String),
    Voice(String),
}

/// The entries of one of the bar's voice menus: the providers, the languages of the provider
/// in use, or its voices in the language in use. Each is (name, hint, current, what it picks).
fn voice_menu_entries(
    menu: VoiceMenu,
    place: Option<&(ra::ProviderKind, String)>,
    chosen: Option<&str>,
    catalogue: &ra::VoiceCatalogue,
) -> Vec<(String, String, bool, VoicePick)> {
    let provider = place.map(|(kind, _)| *kind);
    let language = place.map_or("", |(_, l)| l.as_str());
    match menu {
        VoiceMenu::Provider => catalogue
            .providers()
            .into_iter()
            .map(|kind| {
                let count = catalogue.voices.iter().filter(|v| v.provider == kind).count();
                (
                    ra::provider_label(kind).to_string(),
                    voices_count(count),
                    provider == Some(kind),
                    VoicePick::Provider(kind),
                )
            })
            .collect(),
        VoiceMenu::Language => provider
            .map(|kind| {
                catalogue
                    .languages(kind)
                    .into_iter()
                    .map(|tag| {
                        let count = catalogue.voices_in(kind, &tag).len();
                        (
                            ra::language_label(&tag),
                            voices_count(count),
                            tag == language,
                            VoicePick::Language(tag),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        VoiceMenu::Voice => provider
            .map(|kind| {
                catalogue
                    .voices_in(kind, language)
                    .into_iter()
                    .map(|v| {
                        (
                            v.name.clone(),
                            v.detail.clone(),
                            chosen == Some(v.id.as_str()),
                            VoicePick::Voice(v.id.clone()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// An open voice menu, ready to draw.
struct VoiceMenuData {
    entries: Vec<(String, String, bool, VoicePick)>,
    loading: bool,
    /// Providers that could not list their voices, and why.
    problems: Vec<String>,
}

/// "12 voices", for the voice menus.
fn voices_count(n: usize) -> String {
    let n_s = n.to_string();
    zn_ui_theme::tr_plural(
        zn_i18n::MsgId::ReaderReadAloudVoicesCount,
        n as u64,
        &[("count", n_s.as_str())],
    )
    .to_string()
}

/// What one round of making pages into sentences produced, off the UI thread.
struct Made {
    generation: u64,
    stream: SpeechStream,
    part: SpeechDocument,
    words: Vec<(usize, Arc<Vec<TextWord>>)>,
    saw_words: bool,
    next_page: usize,
}

fn normalize_speech_alnum(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn speech_prefix_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Find the sentence in `doc` on `page` (or `page ± 1` for cross-page paragraphs) matching a
/// Reading View selection `phrase`. Returns `None` if `page` is not built yet (or `page + 1` is
/// still pending and no match was found on `page`).
fn resolve_phrase_in_doc(
    doc: &SpeechDocument,
    page: usize,
    phrase: &str,
    all_ready: bool,
) -> Option<usize> {
    if !doc.has_page(page) {
        return None;
    }
    let phrase_norm = normalize_speech_alnum(phrase);
    if !phrase_norm.is_empty() {
        let phrase_chars = phrase_norm.chars().count();
        let prefix_anchor = (phrase_chars >= 12).then(|| speech_prefix_chars(&phrase_norm, 24));
        let phrase_tokens: Vec<String> = phrase
            .split(|c: char| !c.is_alphanumeric())
            .map(normalize_speech_alnum)
            .filter(|t| t.len() >= 3)
            .collect();

        // Key: (tier, page_dist, reverse_overlap, sentence_idx)
        let mut best: Option<((u8, usize, usize, usize), usize)> = None;
        for (idx, s) in doc.sentences.iter().enumerate() {
            let page_dist = s
                .words
                .iter()
                .map(|w| w.page.abs_diff(page))
                .min()
                .unwrap_or(usize::MAX);
            if page_dist > 1 {
                continue;
            }
            let s_text = normalize_speech_alnum(&s.text);
            let s_spoken = normalize_speech_alnum(&s.spoken);

            let candidate = if !s_text.is_empty()
                && (s_text.contains(&phrase_norm)
                    || (s_text.len() >= 6 && phrase_norm.starts_with(&s_text)))
            {
                Some((0u8, 0usize))
            } else if (!s_text.is_empty() && s_text.len() >= 6 && phrase_norm.contains(&s_text))
                || (!s_spoken.is_empty() && s_spoken.contains(&phrase_norm))
                || prefix_anchor.is_some_and(|anc| s_text.contains(anc))
            {
                Some((1u8, 0usize))
            } else if !phrase_tokens.is_empty() && !s_text.is_empty() {
                let overlap = phrase_tokens
                    .iter()
                    .filter(|tok| s_text.contains(tok.as_str()))
                    .count();
                let needed = if phrase_tokens.len() == 1 { 1 } else { 2 };
                (overlap >= needed).then_some((2u8, usize::MAX - overlap))
            } else {
                None
            };

            if let Some((tier, rev_overlap)) = candidate {
                let key = (tier, page_dist, rev_overlap, idx);
                if best.is_none_or(|(b_key, _)| key < b_key) {
                    best = Some((key, idx));
                }
            }
        }
        if let Some((_, idx)) = best {
            return Some(idx);
        }
    }
    if !all_ready && !doc.has_page(page + 1) {
        return None;
    }
    doc.sentence_from(WordRef { page, word: 0 })
}

/// The sentence (and where in it) a target lands on, if its pages are ready.
fn resolve(
    doc: &SpeechDocument,
    target: &Target,
    all_ready: bool,
) -> Option<(usize, Option<(usize, usize)>)> {
    match target {
        Target::Word { word, cut } => doc.sentence_from(*word).map(|i| {
            let at = if *cut {
                doc.sentences.get(i).and_then(|s| s.cut_at(*word))
            } else {
                None
            };
            (i, at)
        }),
        Target::Phrase { page, text } => {
            resolve_phrase_in_doc(doc, *page, text, all_ready).map(|i| (i, None))
        }
        // From partway through a sentence (the top of a page), back to its start; else the
        // sentence before.
        Target::Before(w) => doc.sentence_from(*w).map(|i| {
            let at_start = doc.sentences.get(i).and_then(|s| s.words.first()) == Some(w);
            (if at_start { i.saturating_sub(1) } else { i }, None)
        }),
        Target::ParagraphBefore(w) => doc
            .sentence_from(*w)
            .map(|i| (doc.previous_paragraph(i).unwrap_or(i), None)),
        Target::ParagraphAfter(w) => doc
            .sentence_from(*w)
            .and_then(|i| doc.next_paragraph(i))
            .map(|i| (i, None)),
        Target::Point { .. } => None,
    }
}

/// The first word of the line at `(x, y)` on a page, if a line of text passes there.
fn line_start_at(words: &[TextWord], x: f32, y: f32) -> Option<usize> {
    let gap = |w: &TextWord| {
        if x < w.x {
            w.x - x
        } else {
            (x - (w.x + w.w)).max(0.0)
        }
    };
    let (hit, word) = words
        .iter()
        .enumerate()
        .filter(|(_, w)| y >= w.y - 0.003 && y <= w.y + w.h + 0.003)
        .min_by(|(_, a), (_, b)| gap(a).total_cmp(&gap(b)))
        .filter(|(_, w)| gap(w) < 0.08)?;
    let mut i = hit;
    while i > 0 && words[i - 1].line == word.line {
        i -= 1;
    }
    Some(i)
}

/// What Read Aloud is doing, for the UI tests.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadAloudProbe {
    /// The sentences around the reading point have been made.
    pub ready: bool,
    pub playing: bool,
    pub sentence: usize,
    /// Sentences made so far.
    pub sentences: usize,
    /// What the voice is given for the current sentence (from where reading starts in it).
    pub spoken: Option<String>,
    pub error: Option<String>,
    /// What the voice was last given: the current sentence and those after it in the same
    /// paragraph, as one piece.
    pub piece: Option<String>,
    /// The bar's status line.
    pub status: String,
    /// The page (display order) the sentences start on, and the next page to make.
    pub pages: (usize, usize),
    /// The word reading of the current sentence starts from, as `(page, word)`.
    pub start: Option<(usize, usize)>,
}

/// The words of the current sentence and the current word, by page, ready to draw.
#[derive(Default)]
pub(super) struct ReadAloudMarks {
    pub sentence: Vec<(usize, NormalizedRect)>,
    pub word: Vec<(usize, NormalizedRect)>,
}

impl ReaderView {
    pub(super) fn read_aloud_open(&self) -> bool {
        self.read_aloud.is_some()
    }

    /// Open the bar and start reading, or close it and stop.
    pub(super) fn toggle_read_aloud(&mut self, cx: &mut Context<Self>) {
        if self.read_aloud.is_some() {
            self.close_read_aloud(cx);
        } else {
            self.open_read_aloud(None, cx);
        }
    }

    /// Play, or pause what is playing. Opens the bar when it is closed.
    pub(super) fn read_aloud_play_pause(&mut self, cx: &mut Context<Self>) {
        match self.read_aloud.as_ref().map(|r| r.playing) {
            None => self.open_read_aloud(None, cx),
            Some(true) => self.pause_read_aloud(cx),
            Some(false) => self.resume_read_aloud(cx),
        }
    }

    /// Read from the first selected word.
    pub(super) fn read_aloud_from_selection(&mut self, cx: &mut Context<Self>) {
        let Some(word) = self.selection_start_word() else {
            return;
        };
        self.clear_selection(cx);
        let target = Target::Word { word, cut: true };
        if self.read_aloud.is_some() {
            self.jump_read_aloud_to(target, cx);
        } else {
            self.open_read_aloud(Some(target), cx);
        }
    }

    /// Read from the current Reading View text selection: prefer exact PDF word provenance so
    /// playback starts at the selected word, falling back to phrase matching against `zn_speech`.
    pub(super) fn read_aloud_from_reading_selection(&mut self, cx: &mut Context<Self>) {
        let exact_word = self.reading_selection.as_ref().and_then(|sel| {
            let blocks = self.reading_text_blocks.borrow();
            let cache = self.reading_cache.borrow();
            cache
                .pdf_provenance_for_selection(sel, &blocks, |p| self.read_aloud_words(p))
                .and_then(|(_, _, matched_words)| {
                    matched_words
                        .first()
                        .copied()
                        .map(|(page, word)| WordRef { page, word })
                })
        });
        let target = if let Some(word) = exact_word {
            Target::Word { word, cut: true }
        } else {
            let picked = self
                .selection
                .as_ref()
                .filter(|s| !s.is_note_pin && !s.text.trim().is_empty())
                .map(|s| (s.page_index, s.text.clone()))
                .or_else(|| {
                    self.reading_selection
                        .as_ref()
                        .and_then(|sel| sel.extract_text(&self.reading_text_blocks.borrow()))
                        .filter(|(_, text)| !text.trim().is_empty())
                });
            let Some((page, text)) = picked else {
                return;
            };
            Target::Phrase { page, text }
        };
        self.clear_selection(cx);
        if self.read_aloud.is_some() {
            self.jump_read_aloud_to(target, cx);
        } else {
            self.open_read_aloud(Some(target), cx);
        }
    }

    /// Re-sync Read Aloud autoscroll after toggling between PDF View and Reading View while the
    /// Read Aloud bar is open (keeping playback and exact sentence/word position intact).
    pub(super) fn sync_read_aloud_on_view_switch(&mut self, cx: &mut Context<Self>) {
        if let Some(ra) = self.read_aloud.as_mut() {
            ra.last_followed_reading_child = None;
        }
        if self.read_aloud.is_some() {
            self.follow_read_aloud(cx);
        }
    }

    /// A plain click on a page while the bar is open: read from the start of the line clicked.
    /// Returns `false` when the click was not on a line of text (or the bar is closed).
    pub(super) fn read_aloud_from_click(
        &mut self,
        page: usize,
        (x, y): (f32, f32),
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_aloud.is_none() {
            return false;
        }
        let target = match self.read_aloud_words(page) {
            Some(words) if !words.is_empty() => match line_start_at(words, x, y) {
                Some(word) => Target::Word {
                    word: WordRef { page, word },
                    cut: true,
                },
                None => return false,
            },
            // Words not pulled out yet: find the line once they are.
            _ if page >= OPEN_WORD_PAGES => Target::Point { page, x, y },
            _ => return false,
        };
        self.jump_read_aloud_to(target, cx);
        true
    }

    /// The first word of the selection, if any.
    fn selection_start_word(&self) -> Option<WordRef> {
        let sel = self.selection.as_ref()?;
        let words = self.read_aloud_words(sel.page_index)?;
        let first = sel.rects.iter().copied().min_by(|a, b| {
            a.y.partial_cmp(&b.y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
        })?;
        let inside = |w: &TextWord| {
            let (cx_, cy_) = (w.x + w.w / 2.0, w.y + w.h / 2.0);
            cx_ >= first.x - 0.002
                && cx_ <= first.x + first.w + 0.002
                && cy_ >= first.y - 0.002
                && cy_ <= first.y + first.h + 0.002
        };
        let word = words.iter().position(inside)?;
        Some(WordRef {
            page: sel.page_index,
            word,
        })
    }

    /// A page's words: from the PDF as opened, or pulled out later for reading.
    pub(super) fn read_aloud_words(&self, page: usize) -> Option<&[TextWord]> {
        let pdf = self.doc.as_ref()?;
        let words = pdf.words(page);
        if !words.is_empty() {
            return Some(words);
        }
        self.read_aloud
            .as_ref()?
            .more_words
            .get(&page)
            .map(|w| w.as_slice())
    }

    fn open_read_aloud(&mut self, target: Option<Target>, cx: &mut Context<Self>) {
        if self.doc.is_none() {
            return;
        }
        let (options, seq) = {
            let st = self.state.read(cx);
            (st.read_aloud.speech_options(), st.read_aloud_seq)
        };
        self.state
            .update(cx, |s, cx| s.refresh_read_aloud_voices(false, cx));
        let poll = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                let wait = this
                    .read_with(cx, |view, _| view.read_aloud_poll_wait())
                    .unwrap_or(IDLE_POLL_EVERY);
                cx.background_executor().timer(wait).await;
                let alive = this
                    .update(cx, |view, cx| view.poll_read_aloud(cx))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        });
        self.read_aloud = Some(ReadAloud {
            doc: None,
            stream: None,
            first_page: 0,
            next_page: 0,
            all_ready: false,
            saw_words: false,
            generation: 0,
            more_words: HashMap::new(),
            target: None,
            options,
            seen_seq: seq,
            voice: None,
            speed: 1.0,
            sentence: 0,
            cut: None,
            chunk: None,
            exact_words: true,
            next_at: None,
            fresh: true,
            playing: true,
            utterance: None,
            started: false,
            word: None,
            paused_mid_sentence: false,
            stop_after: None,
            by_assistant: false,
            reached_end: false,
            error: None,
            voice_menu: None,
            reading_match_cache: RefCell::new(None),
            reading_word_match_cache: RefCell::new(None),
            last_followed_reading_child: None,
            _poll: poll,
        });
        let target = target.or_else(|| self.default_read_aloud_start());
        self.restart_read_aloud_at(target, cx);
    }

    /// Reads the passage an assistant was asked to read: from `start` to the sentence with
    /// `end`, or on. Words are `(page, word)`. It waits for the PDF to load.
    pub fn read_passage(
        &mut self,
        start: (u32, u32),
        end: Option<(u32, u32)>,
        cx: &mut Context<Self>,
    ) {
        let word = |(page, word): (u32, u32)| WordRef {
            page: page as usize,
            word: word as usize,
        };
        self.pending_passage = Some((word(start), end.map(word)));
        self.read_pending_passage(cx);
    }

    pub(super) fn read_pending_passage(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        // The words of a PDF just opened are still being pulled out.
        if !self.analysis_ready && doc.page_words.iter().all(Vec::is_empty) {
            return;
        }
        let Some((start, end)) = self.pending_passage.take() else {
            return;
        };
        let target = Target::Word {
            word: start,
            cut: false,
        };
        if self.read_aloud.is_some() {
            self.jump_read_aloud_to(target, cx);
        } else {
            self.open_read_aloud(Some(target), cx);
        }
        if let Some(ra) = self.read_aloud.as_mut() {
            ra.stop_after = end;
            ra.by_assistant = true;
        }
        cx.notify();
    }

    /// Ends a reading an assistant started, unless the user has since taken it over.
    pub fn stop_assistant_reading(&mut self, cx: &mut Context<Self>) {
        self.pending_passage = None;
        if self.read_aloud.as_ref().is_some_and(|ra| ra.by_assistant) {
            self.close_read_aloud(cx);
        }
    }

    /// How long the poll waits: briefly while reading, longer while paused.
    fn read_aloud_poll_wait(&self) -> Duration {
        match &self.read_aloud {
            Some(ra) if ra.playing || ra.utterance.is_some() => POLL_EVERY,
            _ => IDLE_POLL_EVERY,
        }
    }

    /// Start making sentences again from the page of `target` (the page before, for a target
    /// before a word), and go to `target` once they are ready.
    fn restart_read_aloud_at(&mut self, target: Option<Target>, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let raw = match target.as_ref() {
            Some(Target::Word { word, .. }) => Some(word.page),
            Some(Target::Point { page, .. } | Target::Phrase { page, .. }) => Some(*page),
            Some(Target::Before(w) | Target::ParagraphBefore(w) | Target::ParagraphAfter(w)) => {
                Some(w.page)
            }
            None => None,
        };
        let mut first = raw
            .and_then(|p| self.display_page_for_raw(p))
            .unwrap_or(self.current_page);
        if matches!(target, Some(Target::Before(_) | Target::ParagraphBefore(_))) {
            first = first.saturating_sub(1);
        }
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.generation += 1;
        ra.doc = None;
        ra.stream = Some(SpeechStream::new(&ra.options));
        ra.first_page = first;
        ra.next_page = first;
        ra.all_ready = false;
        ra.saw_words = false;
        ra.target = target;
        ra.sentence = 0;
        ra.cut = None;
        ra.chunk = None;
        ra.next_at = None;
        ra.fresh = true;
        ra.utterance = None;
        ra.word = None;
        ra.started = false;
        ra.paused_mid_sentence = false;
        ra.reached_end = false;
        ra.error = None;
        ra.reading_match_cache.borrow_mut().take();
        ra.reading_word_match_cache.borrow_mut().take();
        ra.last_followed_reading_child = None;
        ra::player(cx).release(me);
        self.prepare_read_aloud_pages(cx);
        cx.notify();
    }

    /// Make the next pages into sentences in the background, unless that is already happening
    /// or every page is done.
    fn prepare_read_aloud_pages(&mut self, cx: &mut Context<Self>) {
        let count = self.page_count();
        let Some(pdf) = self.doc.clone() else {
            return;
        };
        let Some((from, generation)) = self
            .read_aloud
            .as_ref()
            .filter(|r| !r.all_ready && r.stream.is_some())
            .map(|r| (r.next_page, r.generation))
        else {
            return;
        };
        let to = (from + PAGES_AT_ONCE).min(count);
        // The pages to make, and those around them (to recognise running headers).
        let lo = from.saturating_sub(NEARBY);
        let hi = (to + NEARBY).min(count);
        let raw: Vec<usize> = (lo..hi).map(|d| self.raw_page_index(d)).collect();
        let layout_cache = self.reading_cache.borrow().layout_cache();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        let Some(mut stream) = ra.stream.take() else {
            return;
        };
        let mut known: HashMap<usize, Arc<Vec<TextWord>>> = HashMap::new();
        let mut missing = Vec::new();
        for &p in raw.iter().filter(|&&p| p >= OPEN_WORD_PAGES) {
            match ra.more_words.get(&p) {
                Some(w) => {
                    known.insert(p, w.clone());
                }
                None => missing.push(p),
            }
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let made = cx
                .background_executor()
                .spawn(async move {
                    let fetched: Vec<(usize, Arc<Vec<TextWord>>)> = pdf
                        .words_of_pages(&missing)
                        .into_iter()
                        .map(|(p, w)| (p, Arc::new(w)))
                        .collect();
                    known.extend(fetched.iter().cloned());
                    let words_of = |p: usize| -> &[TextWord] {
                        if p < OPEN_WORD_PAGES {
                            pdf.page_words.get(p).map(Vec::as_slice).unwrap_or(&[])
                        } else {
                            known.get(&p).map(|w| w.as_slice()).unwrap_or(&[])
                        }
                    };
                    let analyzed: Vec<Arc<crate::reading_view::AnalyzedPageLayout>> = raw
                        .iter()
                        .map(|&page| {
                            crate::reading_view::analyze_page_layout_cached(
                                &layout_cache,
                                page,
                                words_of(page),
                            )
                        })
                        .collect();
                    let mut saw_words = false;
                    for d in from..to {
                        let page = raw[d - lo];
                        let words = words_of(page);
                        saw_words |= !words.is_empty();
                        let nearby_line_slices: Vec<&[zn_speech::LayoutLine]> = (lo..hi)
                            .filter(|&e| e != d && e.abs_diff(d) <= NEARBY)
                            .map(|e| analyzed[e - lo].speech_lines())
                            .collect();
                        stream.push_analyzed_page(
                            page,
                            words,
                            analyzed[d - lo].speech_lines(),
                            &nearby_line_slices,
                        );
                    }
                    if to >= count {
                        stream.finish();
                    }
                    let part = stream.take();
                    Made {
                        generation,
                        stream,
                        part,
                        words: fetched,
                        saw_words,
                        next_page: to,
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| view.read_aloud_pages_made(made, cx));
        })
        .detach();
    }

    fn read_aloud_pages_made(&mut self, made: Made, cx: &mut Context<Self>) {
        let count = self.page_count();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        if ra.generation != made.generation {
            return;
        }
        ra.more_words.extend(made.words);
        ra.stream = Some(made.stream);
        ra.next_page = made.next_page;
        ra.all_ready = made.next_page >= count;
        ra.saw_words |= made.saw_words;
        match ra.doc.as_mut() {
            Some(doc) => Arc::make_mut(doc).append(made.part),
            None => ra.doc = Some(Arc::new(made.part)),
        }
        self.settle_read_aloud(cx);
    }

    /// New sentences are ready: go to the target if they reach it, or carry on reading if it
    /// was waiting for them; make more pages if that is still not enough.
    fn settle_read_aloud(&mut self, cx: &mut Context<Self>) {
        // A clicked point becomes a word once its page's words are known.
        if let Some(Target::Point { page, x, y }) = self
            .read_aloud
            .as_ref()
            .and_then(|r| r.target.as_ref())
            .cloned()
            && let Some(words) = self.read_aloud_words(page)
        {
            let word = WordRef {
                page,
                word: line_start_at(words, x, y).unwrap_or(0),
            };
            if let Some(ra) = self.read_aloud.as_mut() {
                ra.target = Some(Target::Word { word, cut: true });
            }
        }
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        let Some(doc) = ra.doc.clone() else {
            return;
        };
        if let Some(target) = ra.target.clone() {
            match resolve(&doc, &target, ra.all_ready) {
                None if !ra.all_ready => {
                    self.prepare_read_aloud_pages(cx);
                    cx.notify();
                    return;
                }
                None => {
                    ra.sentence = match target {
                        Target::Before(_) | Target::ParagraphBefore(_) => 0,
                        _ => doc.sentences.len(),
                    };
                    ra.cut = None;
                }
                Some((i, cut)) => {
                    ra.sentence = i;
                    ra.cut = cut;
                }
            }
            ra.target = None;
            if ra.playing {
                self.speak_read_aloud_sentence(cx);
            } else {
                self.follow_read_aloud(cx);
            }
            cx.notify();
            return;
        }
        // Reading was waiting for the next page.
        if ra.playing && ra.utterance.is_none() && ra.error.is_none() && !ra.reached_end {
            self.speak_read_aloud_sentence(cx);
        }
        cx.notify();
    }

    /// Where reading starts when nothing is selected: where it stopped last time if that is on
    /// a page in view, else the top of the current page.
    fn default_read_aloud_start(&self) -> Option<Target> {
        let (lo, hi) = self.visible_raw_page_window();
        if let Some(saved) = self.read_aloud_resume.filter(|w| w.page >= lo && w.page <= hi) {
            return Some(Target::Word {
                word: saved,
                cut: true,
            });
        }
        let page = self.raw_page_index(self.current_page);
        Some(Target::Word {
            word: WordRef { page, word: 0 },
            cut: false,
        })
    }

    pub(super) fn close_read_aloud(&mut self, cx: &mut Context<Self>) {
        if let Some(ra) = self.read_aloud.take()
            && let Some(first) = ra.start_word()
        {
            self.read_aloud_resume = Some(first);
        }
        let me = cx.entity_id();
        ra::player(cx).release(me);
        self.persist_session();
        cx.notify();
    }

    fn pause_read_aloud(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.playing = false;
        let player = ra::player(cx);
        if player.owner == Some(me) && ra.utterance.is_some() {
            player.speaker.pause();
            ra.paused_mid_sentence = true;
        }
        cx.notify();
    }

    fn resume_read_aloud(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.error = None;
        ra.playing = true;
        if ra.reached_end {
            // Start again from the beginning of the document.
            let page = self.raw_page_index(0);
            self.restart_read_aloud_at(
                Some(Target::Word {
                    word: WordRef { page, word: 0 },
                    cut: false,
                }),
                cx,
            );
            return;
        }
        let player = ra::player(cx);
        if ra.paused_mid_sentence && ra.utterance.is_some() && player.owner == Some(me) {
            ra.paused_mid_sentence = false;
            player.speaker.resume();
            cx.notify();
            return;
        }
        ra.paused_mid_sentence = false;
        ra.fresh = true;
        if ra.document().is_some() {
            self.speak_read_aloud_sentence(cx);
        }
        cx.notify();
    }

    /// Move by whole sentences (and keep playing if it was).
    pub(super) fn step_read_aloud(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.taken_over();
        let Some(doc) = ra.document().cloned() else {
            return;
        };
        // Back from partway through a sentence goes to its start first.
        let delta = if delta < 0 && ra.cut.is_some() { delta + 1 } else { delta };
        let to = ra.sentence as isize + delta;
        if to < 0 {
            // Before the first page made: make the page before it.
            if ra.first_page > 0
                && let Some(w) = doc.sentences.first().and_then(|s| s.words.first().copied())
            {
                self.restart_read_aloud_at(Some(Target::Before(w)), cx);
                return;
            }
            ra.sentence = 0;
        } else if to as usize >= doc.sentences.len() && ra.all_ready {
            ra.sentence = doc.sentences.len().saturating_sub(1);
        } else {
            // Past the sentences made so far, reading waits for the next page.
            ra.sentence = (to as usize).min(doc.sentences.len());
        }
        ra.cut = None;
        let wait = ra.sentence >= doc.sentences.len();
        self.restart_read_aloud_sentence(cx);
        if wait {
            self.prepare_read_aloud_pages(cx);
        }
    }

    /// The next paragraph, or the start of this one (the previous one when already there).
    pub(super) fn step_read_aloud_paragraph(&mut self, forward: bool, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.taken_over();
        let Some(doc) = ra.document().cloned() else {
            return;
        };
        let here = doc
            .sentences
            .get(ra.sentence)
            .or(doc.sentences.last())
            .and_then(|s| s.words.first().copied());
        let target = if forward {
            doc.next_paragraph(ra.sentence)
        } else if ra.cut.is_some() {
            // From partway through: the start of this paragraph.
            let p = doc.sentences.get(ra.sentence).map(|s| s.paragraph);
            doc.sentences.iter().position(|s| Some(s.paragraph) == p)
        } else {
            doc.previous_paragraph(ra.sentence)
        };
        if let Some(t) = target {
            ra.sentence = t;
            ra.cut = None;
            self.restart_read_aloud_sentence(cx);
            return;
        }
        let Some(here) = here else {
            return;
        };
        if forward && !ra.all_ready {
            // The next paragraph is on a page not made yet.
            ra.target = Some(Target::ParagraphAfter(here));
            ra.utterance = None;
            ra.word = None;
            ra::player(cx).release(me);
            self.prepare_read_aloud_pages(cx);
            cx.notify();
        } else if !forward && ra.first_page > 0 {
            self.restart_read_aloud_at(Some(Target::ParagraphBefore(here)), cx);
        }
    }

    /// Go to a word (from a selection or a click) and read from there.
    fn jump_read_aloud_to(&mut self, target: Target, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let page = match &target {
            Target::Word { word, .. } => word.page,
            Target::Point { page, .. } | Target::Phrase { page, .. } => *page,
            Target::Before(w) | Target::ParagraphBefore(w) | Target::ParagraphAfter(w) => w.page,
        };
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.playing = true;
        ra.last_followed_reading_child = None;
        ra.taken_over();
        // On a page already made (or about to be): no need to start again.
        let made = ra.doc.as_ref().is_some_and(|d| d.has_page(page));
        if made && !matches!(target, Target::Point { .. }) {
            ra.target = Some(target);
            ra.chunk = None;
            ra.next_at = None;
            ra.fresh = true;
            ra.utterance = None;
            ra.word = None;
            ra.started = false;
            ra.reached_end = false;
            ra.paused_mid_sentence = false;
            ra.error = None;
            ra::player(cx).release(me);
            self.settle_read_aloud(cx);
        } else {
            self.restart_read_aloud_at(Some(target), cx);
        }
        cx.notify();
    }

    /// Read the current sentence from its start: speak it now when playing, else just show it.
    fn restart_read_aloud_sentence(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.word = None;
        ra.started = false;
        ra.reached_end = false;
        ra.paused_mid_sentence = false;
        ra.error = None;
        ra.chunk = None;
        ra.next_at = None;
        ra.fresh = true;
        if ra.playing {
            self.speak_read_aloud_sentence(cx);
        } else {
            ra.utterance = None;
            ra::player(cx).release(me);
            self.follow_read_aloud(cx);
        }
        cx.notify();
    }

    /// Give the voice the next piece, from the current sentence: the rest of its paragraph, or
    /// as much as fits (see [`Chunk`]), skipping sentences with nothing to say. Fetches the
    /// piece after it ahead of time, and makes the next pages when few sentences are left.
    fn speak_read_aloud_sentence(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let (voice, prefs) = {
            let st = self.state.read(cx);
            (st.read_aloud_voice(), st.read_aloud.clone())
        };
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        let Some(doc) = ra.document().cloned() else {
            return;
        };
        ra.next_at = None;
        while doc
            .sentences
            .get(ra.sentence)
            .is_some_and(|s| s.spoken.trim().is_empty())
        {
            ra.sentence += 1;
            ra.cut = None;
        }
        let low = !ra.all_ready && doc.sentences.len().saturating_sub(ra.sentence) < SENTENCES_AHEAD;
        if doc.sentences.get(ra.sentence).is_none() {
            ra.utterance = None;
            ra.chunk = None;
            ra.word = None;
            ra.cut = None;
            if !ra.all_ready {
                // Wait for the next page.
                self.prepare_read_aloud_pages(cx);
                cx.notify();
                return;
            }
            ra.playing = false;
            if doc.sentences.is_empty() && !ra.saw_words {
                ra.error = Some(
                    zn_ui_theme::tr(if ra.first_page == 0 {
                        zn_i18n::MsgId::ReaderReadAloudNoText
                    } else {
                        zn_i18n::MsgId::ReaderReadAloudNoTextFromPage
                    })
                    .to_string(),
                );
            } else {
                ra.reached_end = true;
            }
            ra::player(cx).release(me);
            cx.notify();
            return;
        }
        let Some(voice) = voice else {
            ra.playing = false;
            ra.error = Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadAloudNoVoiceSetup).to_string());
            cx.notify();
            return;
        };
        let system = voice
            .split_once(':')
            .is_some_and(|(kind, _)| kind == ra::ProviderKind::System.id());
        let limit = match (system, ra.fresh) {
            (true, _) => SYSTEM_PIECE,
            (false, true) => ONLINE_FIRST_PIECE,
            (false, false) => ONLINE_PIECE,
        };
        // The passage's last sentence, once its page is made.
        let last = ra.stop_after.and_then(|end| {
            doc.sentence_containing(end)
                .or_else(|| doc.sentence_from(end).map(|i| i.saturating_sub(1)))
        });
        if last.is_some_and(|last| ra.sentence > last) {
            // Play goes on from here.
            ra.playing = false;
            ra.stop_after = None;
            ra.utterance = None;
            ra.chunk = None;
            ra.word = None;
            ra::player(cx).release(me);
            cx.notify();
            return;
        }
        let Some(mut chunk) = Chunk::make(&doc, ra.sentence, ra.cut.map_or(0, |c| c.0), limit)
        else {
            return;
        };
        if let Some(last) = last {
            chunk.end_before(last + 1);
        }
        ra.voice = Some(voice.clone());
        ra.speed = prefs.speed;
        ra.word = None;
        ra.started = false;
        ra.error = None;
        ra.fresh = false;
        // Until the voice says otherwise when it starts.
        ra.exact_words = system;
        let player = ra::player(cx);
        player.claim(me);
        player.speaker.set_volume(prefs.volume);
        let utterance = player.next_utterance();
        match player
            .speaker
            .speak(utterance, &chunk.text, &voice, prefs.speed, &prefs.providers)
        {
            Ok(()) => {
                ra.utterance = Some(utterance);
                // Fetch the next piece ahead (system voices ignore this), once the sentences
                // it is made of are all known.
                if last.is_none_or(|last| chunk.end <= last)
                    && let Some(next) = Chunk::make(&doc, chunk.end, 0, ONLINE_PIECE)
                    && (next.end < doc.sentences.len() || ra.all_ready)
                {
                    player
                        .speaker
                        .prepare(&next.text, &voice, prefs.speed, &prefs.providers);
                }
                ra.chunk = Some(chunk);
            }
            Err(e) => {
                ra.utterance = None;
                ra.chunk = None;
                ra.playing = false;
                ra.error = Some(e.to_string());
            }
        }
        if let Some(first) = ra.start_word() {
            self.read_aloud_resume = Some(first);
        }
        self.follow_read_aloud(cx);
        if low {
            self.prepare_read_aloud_pages(cx);
        }
        cx.notify();
    }

    /// Ask the speaker what happened. Returns `false` once the bar is closed, to end polling.
    fn poll_read_aloud(&mut self, cx: &mut Context<Self>) -> bool {
        let me = cx.entity_id();
        if self.read_aloud.is_none() {
            return false;
        }
        self.notice_read_aloud_settings(cx);
        let player = ra::player(cx);
        let owner = player.owner;
        let events = if owner == Some(me) {
            player.speaker.poll()
        } else {
            Vec::new()
        };
        let Some(ra) = self.read_aloud.as_mut() else {
            return false;
        };
        // Another tab (or Settings' sample) took the speaker: stop showing this one as playing.
        if owner != Some(me) && ra.utterance.is_some() {
            ra.utterance = None;
            ra.playing = false;
            ra.word = None;
            ra.paused_mid_sentence = false;
            cx.notify();
            return true;
        }
        let mut finished = false;
        let mut changed = false;
        let mut moved = false;
        for event in events {
            match event {
                SpeechEvent::Started {
                    utterance,
                    exact_words,
                } if Some(utterance) == ra.utterance => {
                    ra.started = true;
                    ra.exact_words = exact_words;
                    changed = true;
                }
                SpeechEvent::Word { utterance, range } if Some(utterance) == ra.utterance => {
                    ra.started = true;
                    let (sentence, offset) = match &ra.chunk {
                        Some(chunk) => chunk.locate(range.start),
                        None => (ra.sentence, range.start),
                    };
                    let range = offset..offset + range.len();
                    if sentence != ra.sentence {
                        // The voice moved on to the next sentence of the piece.
                        ra.sentence = sentence;
                        ra.cut = None;
                        moved = true;
                    }
                    if ra.word.as_ref() != Some(&range) {
                        ra.word = Some(range);
                        changed = true;
                    }
                }
                SpeechEvent::Finished { utterance } if Some(utterance) == ra.utterance => {
                    finished = true;
                }
                SpeechEvent::Failed { utterance, message } if Some(utterance) == ra.utterance => {
                    ra.utterance = None;
                    ra.playing = false;
                    ra.word = None;
                    ra.error = Some(message);
                    changed = true;
                }
                _ => {}
            }
        }
        if finished {
            ra.utterance = None;
            ra.word = None;
            let done = ra.chunk.take();
            let next = done.as_ref().map_or(ra.sentence + 1, |c| c.end);
            // A breath between paragraphs, a shorter one inside a paragraph.
            let doc = ra.doc.clone();
            let paragraph_of = |i: usize| doc.as_ref().and_then(|d| d.sentences.get(i)).map(|s| s.paragraph);
            let pause = match (next.checked_sub(1).and_then(paragraph_of), paragraph_of(next)) {
                (Some(a), Some(b)) if a == b => PIECE_PAUSE,
                (_, None) => PIECE_PAUSE,
                _ => PARAGRAPH_PAUSE,
            };
            ra.sentence = next;
            ra.cut = None;
            if ra.playing {
                ra.next_at = Some(Instant::now() + pause);
            }
            changed = true;
        }
        let speak_next = ra.playing
            && ra.utterance.is_none()
            && ra.next_at.is_some_and(|t| Instant::now() >= t);
        if moved && let Some(first) = ra.start_word() {
            self.read_aloud_resume = Some(first);
        }
        if speak_next {
            self.speak_read_aloud_sentence(cx);
            changed = true;
        } else if changed {
            self.follow_read_aloud(cx);
        }
        if changed {
            cx.notify();
        }
        true
    }

    /// Settings changed: make the sentences again if what is said changed, and restart the
    /// sentence if the voice or speed did.
    fn notice_read_aloud_settings(&mut self, cx: &mut Context<Self>) {
        // This runs with every poll: look at the settings only when they changed.
        let seq = self.state.read(cx).read_aloud_seq;
        if self.read_aloud.as_ref().is_none_or(|ra| ra.seen_seq == seq) {
            return;
        }
        let (options, voice, prefs) = {
            let st = self.state.read(cx);
            (
                st.read_aloud.speech_options(),
                st.read_aloud_voice(),
                st.read_aloud.clone(),
            )
        };
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        ra.seen_seq = seq;
        let me = cx.entity_id();
        let player = ra::player(cx);
        if player.owner == Some(me) {
            player.speaker.set_volume(prefs.volume);
        }
        if ra.options != options {
            ra.options = options;
            let keep = ra.target.clone().or_else(|| {
                ra.start_word().map(|word| Target::Word {
                    word,
                    cut: ra.cut.is_some(),
                })
            });
            self.restart_read_aloud_at(keep, cx);
            return;
        }
        let voice_or_speed_changed = ra.voice != voice || (ra.speed - prefs.speed).abs() > 1e-3;
        if voice_or_speed_changed && ra.playing && ra.document().is_some() {
            self.restart_read_aloud_sentence(cx);
        }
    }

    fn reading_view_tier_a_gen(&self) -> u64 {
        let current_gen = self.reading_cache.borrow().tier_a_gen();
        if current_gen > 0 {
            current_gen
        } else {
            self.reading_cache.borrow_mut().ensure_model(
                &self.title,
                self.doc.as_deref(),
                &self.reading_figures_cache,
                self.doc_intel.links_by_page.as_slice(),
            )
        }
    }

    /// Cached Reading View match `(child_index, span_slot, byte_range)` for the active spoken
    /// sentence. Returns in O(1) across scroll/paint frames while the sentence is unchanged.
    pub(super) fn reading_view_read_aloud_match(&self) -> Option<(usize, usize, Range<usize>)> {
        let ra = self.read_aloud.as_ref()?;
        let doc = ra.document()?;
        let sentence = doc.sentences.get(ra.sentence)?;
        let tier_a_gen = self.reading_view_tier_a_gen();
        let key = (ra.generation, tier_a_gen, ra.sentence);
        if let Some((cached_key, cached_val)) = ra.reading_match_cache.borrow().as_ref()
            && *cached_key == key
        {
            return cached_val.clone();
        }
        let sent_words: Vec<(usize, usize)> =
            sentence.words.iter().map(|w| (w.page, w.word)).collect();
        let matched = {
            let cache = self.reading_cache.borrow();
            cache
                .match_read_aloud_words(&sent_words, &[])
                .map(|(child_idx, span_slot, range, _)| (child_idx, span_slot, range))
                .or_else(|| {
                    let page_index = ra
                        .start_word()
                        .or_else(|| sentence.words.first().copied())
                        .map(|w| w.page)?;
                    let text = if sentence.text.trim().is_empty() {
                        sentence.spoken.as_str()
                    } else {
                        sentence.text.as_str()
                    };
                    crate::reading_view::find_reading_view_sentence_match(&cache, page_index, text)
                })
        };
        *ra.reading_match_cache.borrow_mut() = Some((key, matched.clone()));
        matched
    }

    /// Cached Reading View active word (or line, for estimated word timings) highlight
    /// `(span_slot, byte_range)`. Returns in O(1) across paint frames while unchanged.
    pub(super) fn reading_view_read_aloud_word_match(&self) -> Option<(usize, Range<usize>)> {
        let ra = self.read_aloud.as_ref()?;
        let range = ra.word.as_ref()?;
        let doc = ra.document()?;
        let sentence = doc.sentences.get(ra.sentence)?;
        let tier_a_gen = self.reading_view_tier_a_gen();
        let key = (ra.generation, tier_a_gen, ra.sentence, ra.word.clone());
        if let Some((cached_key, cached_val)) = ra.reading_word_match_cache.borrow().as_ref()
            && *cached_key == key
        {
            return cached_val.clone();
        }
        let spoken = sentence.words_at(range.start);
        let matched = if spoken.is_empty() {
            None
        } else {
            let sent_words: Vec<(usize, usize)> =
                sentence.words.iter().map(|w| (w.page, w.word)).collect();
            let active_refs: Vec<WordRef> = match spoken.first() {
                Some(&at) if !ra.exact_words => {
                    let from = ra.cut.map_or(0, |c| c.1).min(sentence.words.len());
                    self.read_aloud_line_of(&sentence.words[from..], at)
                }
                _ => spoken.to_vec(),
            };
            let active_words: Vec<(usize, usize)> =
                active_refs.iter().map(|w| (w.page, w.word)).collect();
            self.reading_cache
                .borrow()
                .match_read_aloud_words(&sent_words, &active_words)
                .and_then(|(_, span_slot, _, word_range)| word_range.map(|r| (span_slot, r)))
        };
        *ra.reading_word_match_cache.borrow_mut() = Some((key, matched.clone()));
        matched
    }

    fn follow_read_aloud_in_reading_view(&mut self) {
        if self.reading_cache.borrow().tier_a_gen() == 0 {
            self.ensure_reading_figures();
        }
        let matched = self.reading_view_read_aloud_match();
        let active_page = self
            .read_aloud
            .as_ref()
            .and_then(|ra| ra.start_word())
            .and_then(|w| self.display_page_for_raw(w.page));
        if let Some(display_page) = active_page {
            self.current_page = display_page;
        }
        let Some((child_index, _, _)) = matched else {
            return;
        };
        let Some(ra) = self.read_aloud.as_mut() else {
            return;
        };
        if ra.last_followed_reading_child == Some(child_index) {
            return;
        }
        ra.last_followed_reading_child = Some(child_index);
        self.reading_elastic.reset();
        if let Some(new_y) = crate::reading_view::request_reading_child_jump(
            &self.reading_ref_bounds,
            &self.reading_scroll,
            child_index,
            true,
        ) {
            self.last_scroll_y = new_y;
        }
    }

    /// Autoscroll: keep the line or Reading View block being read in view when the person wants
    /// that. Scrolls only when the active line/block leaves the comfort zone of the view.
    fn follow_read_aloud(&mut self, cx: &mut Context<Self>) {
        if !self.state.read(cx).read_aloud.follow {
            return;
        }
        if self.reading_view {
            self.follow_read_aloud_in_reading_view();
            return;
        }
        let Some(ra) = self.read_aloud.as_ref() else {
            return;
        };
        let current = ra
            .word
            .as_ref()
            .zip(ra.document())
            .and_then(|(range, doc)| {
                doc.sentences
                    .get(ra.sentence)
                    .and_then(|s| s.words_at(range.start).first().copied())
            })
            .or_else(|| ra.start_word());
        let Some(at) = current else {
            return;
        };
        let Some(word) = self.read_aloud_words(at.page).and_then(|w| w.get(at.word)) else {
            return;
        };
        let (y_top, y_bottom) = (word.y, word.y + word.h);
        let (lo, hi) = self.visible_raw_page_window();
        let page = self.page_bounds.borrow().get(&at.page).copied();
        let pane = *self.pane_bounds.borrow();
        let comfortable = at.page >= lo
            && at.page <= hi
            && match (page, pane) {
                (Some(page), Some(pane)) => {
                    let h = f32::from(page.size.height);
                    let top = f32::from(page.origin.y) + y_top * h;
                    let bottom = f32::from(page.origin.y) + y_bottom * h;
                    let pane_top = f32::from(pane.origin.y);
                    let pane_h = f32::from(pane.size.height);
                    top >= pane_top + pane_h * 0.08 && bottom <= pane_top + pane_h * 0.78
                }
                _ => false,
            };
        if comfortable {
            return;
        }
        // Put the line about a third of the way down the view.
        let lead = match (page, pane) {
            (Some(page), Some(pane)) => {
                f32::from(pane.size.height) * 0.3 / f32::from(page.size.height).max(1.0)
            }
            _ => 0.12,
        };
        self.go_to_page_at(at.page, (y_top - lead).clamp(0.0, 0.95), cx);
    }

    /// The words of `words` on the same printed line as `at` (sub- and superscripts included).
    fn read_aloud_line_of(&self, words: &[WordRef], at: WordRef) -> Vec<WordRef> {
        let Some(page_words) = self.read_aloud_words(at.page) else {
            return vec![at];
        };
        let Some(w) = page_words.get(at.word) else {
            return vec![at];
        };
        let (top, bottom) = (w.y - w.h * 0.3, w.y + w.h * 1.3);
        words
            .iter()
            .copied()
            .filter(|r| {
                r.page == at.page
                    && page_words.get(r.word).is_some_and(|o| {
                        let middle = o.y + o.h / 2.0;
                        middle >= top && middle <= bottom
                    })
            })
            .collect()
    }

    /// Where to shade, for the PDF pages.
    pub(super) fn read_aloud_marks(&self, cx: &App) -> Option<ReadAloudMarks> {
        let ra = self.read_aloud.as_ref()?;
        let doc = ra.document()?;
        let sentence = doc.sentences.get(ra.sentence)?;
        let prefs = &self.state.read(cx).read_aloud;
        let rects_for = |refs: &[WordRef]| -> Vec<(usize, NormalizedRect)> {
            let mut out = Vec::new();
            let mut start = 0;
            while start < refs.len() {
                let page = refs[start].page;
                let end = refs[start..]
                    .iter()
                    .position(|w| w.page != page)
                    .map_or(refs.len(), |n| start + n);
                if let Some(words) = self.read_aloud_words(page) {
                    let picked: Vec<&TextWord> =
                        refs[start..end].iter().filter_map(|w| words.get(w.word)).collect();
                    out.extend(merge_words_to_rects(&picked).into_iter().map(|r| (page, r)));
                }
                start = end;
            }
            out
        };
        let mut marks = ReadAloudMarks::default();
        if prefs.highlight_sentence {
            let from = ra.cut.map_or(0, |c| c.1).min(sentence.words.len());
            marks.sentence = rects_for(&sentence.words[from..]);
        }
        if prefs.highlight_word
            && let Some(range) = &ra.word
        {
            let spoken = sentence.words_at(range.start);
            marks.word = match spoken.first() {
                // Estimated word times drift: mark the line being read instead.
                Some(&at) if !ra.exact_words => {
                    let from = ra.cut.map_or(0, |c| c.1).min(sentence.words.len());
                    rects_for(&self.read_aloud_line_of(&sentence.words[from..], at))
                }
                _ => rects_for(spoken),
            };
        }
        Some(marks)
    }

    /// Release the speaker when the tab closes.
    pub(super) fn release_read_aloud_on_close(cx: &mut Context<Self>) -> Subscription {
        let me = cx.entity_id();
        cx.on_release(move |_view, cx| {
            if cx
                .try_global::<ra::ReadAloudPlayer>()
                .is_some_and(|p| p.owner == Some(me))
            {
                ra::player(cx).release(me);
            }
        })
    }

    fn change_read_aloud_speed(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.update_read_aloud(cx, |r| {
                let stepped = ((r.speed + delta) / SPEED_STEP).round() * SPEED_STEP;
                r.speed = stepped.clamp(ra::MIN_SPEED, ra::MAX_SPEED);
            });
        });
    }

    fn status_line(&self, ra: &ReadAloud) -> (String, bool) {
        if let Some(e) = &ra.error {
            return (e.clone(), true);
        }
        let Some(doc) = ra.document() else {
            return (
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadAloudPreparingText).to_string(),
                false,
            );
        };
        if ra.reached_end {
            return (
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadAloudFinished).to_string(),
                false,
            );
        }
        let Some(sentence) = doc.sentences.get(ra.sentence) else {
            return (
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadAloudPreparingNext).to_string(),
                false,
            );
        };
        if ra.playing && ra.utterance.is_some() && !ra.started {
            return (
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadAloudGettingVoice).to_string(),
                false,
            );
        }
        let page = ra
            .start_word()
            .and_then(|w| self.display_page_for_raw(w.page))
            .map_or(1, |p| p + 1);
        let pages = self.page_count();
        let msg_id = match sentence.kind {
            SentenceKind::Heading => zn_i18n::MsgId::ReaderReadAloudPageOfHeading,
            SentenceKind::Equation => zn_i18n::MsgId::ReaderReadAloudPageOfEquation,
            SentenceKind::Text => zn_i18n::MsgId::ReaderReadAloudPageOf,
        };
        (
            zn_ui_theme::tf(
                msg_id,
                &[
                    ("page", zn_i18n::Arg::Int(page as i64)),
                    ("pages", zn_i18n::Arg::Int(pages as i64)),
                ],
            )
            .to_string(),
            false,
        )
    }

    /// The bar under the toolbar.
    pub(super) fn render_read_aloud_bar(
        &self,
        theme: &ThemeTokens,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let ra = self.read_aloud.as_ref()?;
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let open = ra.voice_menu;
        // What the bar shows of the voice list, read without copying it: it can hold hundreds
        // of voices, and the bar is drawn again with every word.
        let (speed, place, short_voice, has_languages, open_menu) = {
            let st = self.state.read(cx);
            let catalogue = &st.read_aloud_voices;
            let voice_id = st.read_aloud_voice();
            let place = st.read_aloud_voice_place();
            let short_voice = voice_id
                .as_deref()
                .and_then(|id| catalogue.find(id))
                .map_or_else(|| st.read_aloud_voice_label(), |v| v.name.clone());
            // Providers whose voices do not say their language (OpenAI's speak any) get no
            // language menu.
            let has_languages = place
                .as_ref()
                .is_some_and(|(kind, _)| catalogue.languages(*kind).iter().any(|l| !l.is_empty()));
            let open_menu = open.map(|menu| VoiceMenuData {
                entries: voice_menu_entries(menu, place.as_ref(), voice_id.as_deref(), catalogue),
                loading: catalogue.loading,
                problems: if menu == VoiceMenu::Provider {
                    catalogue
                        .problems
                        .iter()
                        .map(|(kind, why)| format!("{}: {why}", ra::provider_label(*kind)))
                        .collect()
                } else {
                    Vec::new()
                },
            });
            (st.read_aloud.speed, place, short_voice, has_languages, open_menu)
        };
        let (status, is_error) = self.status_line(ra);
        let waiting = ra.busy();
        let play_icon = if ra.playing { "pause" } else { "play" };

        let play = div()
            .id("reader-read-aloud-play")
            .debug_selector(|| "reader-read-aloud-play".into())
            .flex()
            .flex_none()
            .size(px(30.))
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme.primary)
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .on_click(cx.listener(|this, _, _, cx| this.read_aloud_play_pause(cx)))
            .child(if waiting {
                spinner(14., theme.primary_foreground).into_any_element()
            } else {
                icon(play_icon, 14., theme.primary_foreground).into_any_element()
            });

        let speed_text = format!("{}\u{d7}", trim_speed(speed));
        let speed_group = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(2.))
            .child(
                icon_button("reader-read-aloud-slower", "minus", 24., 12., false, false, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.change_read_aloud_speed(-SPEED_STEP, cx))),
            )
            .child(
                div()
                    .min_w(px(38.))
                    .text_center()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(speed_text),
            )
            .child(
                icon_button("reader-read-aloud-faster", "plus", 24., 12., false, false, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.change_read_aloud_speed(SPEED_STEP, cx))),
            );

        let provider_name = place
            .as_ref()
            .map_or_else(
                || zn_ui_theme::tr(zn_i18n::MsgId::SettingsGrpVoice).to_string(),
                |(kind, _)| ra::provider_label(*kind).to_string(),
            );
        let language_name = place
            .as_ref()
            .filter(|_| has_languages)
            .map_or_else(String::new, |(_, l)| ra::language_label(l));
        let widths: [f32; 3] = if is_narrow { [70., 70., 90.] } else { [150., 130., 170.] };
        let menu_button = |menu: VoiceMenu, id: &'static str, label: String, max_w: f32, cx: &mut Context<Self>| {
            let mut button = div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .h(px(26.))
                .px(px(7.))
                .max_w(px(max_w))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(if open == Some(menu) { theme.ring } else { theme.border })
                .bg(theme.background)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ra) = this.read_aloud.as_mut() {
                        ra.voice_menu = (ra.voice_menu != Some(menu)).then_some(menu);
                    }
                    this.state
                        .update(cx, |s, cx| s.refresh_read_aloud_voices(false, cx));
                    cx.notify();
                }));
            if menu == VoiceMenu::Provider {
                button = button.child(icon("speech", 13., theme.muted_foreground));
            }
            let mut anchor = div().relative().flex_none().child(
                button
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(label),
                    )
                    .child(icon("chevron-down", 12., theme.muted_foreground)),
            );
            if open == Some(menu)
                && let Some(data) = &open_menu
            {
                anchor = anchor.child(
                    div().absolute().top(px(30.)).left_0().child(deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .snap_to_window_with_margin(px(8.))
                            .child(self.render_voice_menu(menu, data, theme, cx)),
                    )),
                );
            }
            anchor
        };
        let voice_menus = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(3.))
            .child(menu_button(
                VoiceMenu::Provider,
                "reader-read-aloud-provider",
                provider_name,
                widths[0],
                cx,
            ))
            .when(!language_name.is_empty(), |d| {
                d.child(menu_button(
                    VoiceMenu::Language,
                    "reader-read-aloud-language",
                    language_name,
                    widths[1],
                    cx,
                ))
            })
            .child(menu_button(
                VoiceMenu::Voice,
                "reader-read-aloud-voice",
                short_voice,
                widths[2],
                cx,
            ));

        let follow = self.state.read(cx).read_aloud.follow;
        let autoscroll = div()
            .id("reader-read-aloud-autoscroll")
            .debug_selector(|| "reader-read-aloud-autoscroll".into())
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .h(px(26.))
            .px(px(7.))
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .when(follow, |d| d.bg(theme.border))
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .update(cx, |s, cx| s.update_read_aloud(cx, |r| r.follow = !r.follow));
                if let Some(ra) = this.read_aloud.as_mut() {
                    ra.last_followed_reading_child = None;
                }
                this.follow_read_aloud(cx);
                cx.notify();
            }))
            .child(icon(
                "scroll-text",
                13.,
                if follow { theme.foreground } else { theme.muted_foreground },
            ))
            .when(!is_narrow, |d| {
                d.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(if follow { theme.foreground } else { theme.muted_foreground })
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAutoscroll)),
                )
            });

        let bar = div()
            .id("reader-read-aloud-bar")
            .debug_selector(|| "reader-read-aloud-bar".into())
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .w_full()
            .min_w_0()
            .h(px(40.))
            .gap(px(if is_narrow { 4. } else { 8. }))
            .px(px(if is_narrow { 6. } else { 12. }))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .child(
                icon_button("reader-read-aloud-back", "skip-back", 28., 14., false, false, theme)
                    .debug_selector(|| "reader-read-aloud-back".into())
                    .on_click(cx.listener(|this, _, _, cx| this.step_read_aloud(-1, cx))),
            )
            .child(play)
            .child(
                icon_button("reader-read-aloud-next", "skip-forward", 28., 14., false, false, theme)
                    .debug_selector(|| "reader-read-aloud-next".into())
                    .on_click(cx.listener(|this, _, _, cx| this.step_read_aloud(1, cx))),
            )
            .child(v_divider(18., theme))
            .child(speed_group)
            .child(voice_menus)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(if is_error {
                        theme.destructive
                    } else {
                        theme.muted_foreground
                    })
                    .child(status),
            )
            .children((is_error && !ra.saw_words && self.can_offer_recognition()).then(|| {
                zn_ui_theme::button(
                    "reader-read-aloud-recognise",
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderRecogniseTextLower),
                    None,
                    zn_ui_theme::ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "reader-read-aloud-recognise".into())
                .on_click(cx.listener(|this, _, _, cx| this.offer_recognition(cx)))
            }))
            .child(autoscroll)
            .child(
                icon_button("reader-read-aloud-settings", "settings", 26., 13., false, false, theme)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.open_settings(Some("read-aloud"), cx));
                    })),
            )
            .child(
                icon_button("reader-read-aloud-close", "x", 26., 13., false, false, theme)
                    .debug_selector(|| "reader-read-aloud-close".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_read_aloud(cx))),
            );
        Some(bar)
    }

    /// One of the bar's voice menus: providers, the languages of the provider in use, or its
    /// voices in the language in use.
    fn render_voice_menu(
        &self,
        menu: VoiceMenu,
        data: &VoiceMenuData,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let mut list = div()
            .id("reader-read-aloud-voice-menu")
            .debug_selector(|| "reader-read-aloud-voice-menu".into())
            .occlude()
            .min_w(px(220.))
            .max_w(px(340.))
            .max_h(px(340.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if let Some(ra) = this.read_aloud.as_mut() {
                    ra.voice_menu = None;
                }
                cx.notify();
            }));
        let note = |text: String, color| {
            div()
                .px(px(8.))
                .py(px(5.))
                .text_size(px(11.5 * theme.scale))
                .text_color(color)
                .child(text)
        };
        if data.loading {
            list = list.child(note(
                zn_i18n::t(zn_i18n::MsgId::ReaderReadAloudAskingVoices).to_string(),
                theme.muted_foreground,
            ));
        }
        for problem in &data.problems {
            list = list.child(note(problem.clone(), theme.destructive));
        }
        let empty = data.entries.is_empty();
        for (idx, (label, hint, active, pick)) in data.entries.iter().cloned().enumerate() {
            list = list.child(
                div()
                    .id(SharedString::from(format!("reader-read-aloud-voice-option-{idx}")))
                    .debug_selector(move || format!("reader-read-aloud-voice-option-{idx}"))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .px(px(8.))
                    .py(px(4.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.accent))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_read_aloud_voice(pick.clone(), cx);
                    }))
                    .child(if active {
                        icon("check", 12., theme.primary).into_any_element()
                    } else {
                        div().size(px(12.)).flex_none().into_any_element()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child(label),
                    )
                    .when(!hint.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .pl(px(10.))
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(hint),
                        )
                    }),
            );
        }
        if empty && !data.loading {
            list = list.child(note(
                zn_i18n::t(zn_i18n::MsgId::ReaderReadAloudNoVoices).to_string(),
                theme.muted_foreground,
            ));
        }
        if menu == VoiceMenu::Provider {
            list = list.child(
                div()
                    .id("reader-read-aloud-voice-settings")
                    .mt(px(4.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ra) = this.read_aloud.as_mut() {
                            ra.voice_menu = None;
                        }
                        this.state
                            .update(cx, |s, cx| s.open_settings(Some("read-aloud"), cx));
                    }))
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSetupMoreVoices)),
            );
        }
        list
    }

    /// Use what was picked in a voice menu. A provider or language switches to its best voice
    /// at once, so reading never waits on the next menu.
    fn pick_read_aloud_voice(&mut self, pick: VoicePick, cx: &mut Context<Self>) {
        if let Some(ra) = self.read_aloud.as_mut() {
            ra.voice_menu = None;
        }
        self.state.update(cx, |s, cx| match pick {
            VoicePick::Provider(kind) => s.choose_read_aloud_provider(kind, cx),
            VoicePick::Language(tag) => s.choose_read_aloud_language(&tag, cx),
            VoicePick::Voice(id) => s.update_read_aloud(cx, |r| r.voice = id),
        });
        cx.notify();
    }

    /// Handle a Read Aloud shortcut. Returns `true` when the key was one.
    pub(super) fn try_read_aloud_shortcut(
        &mut self,
        keystroke: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let shortcuts = self.state.read(cx).shortcuts.clone();
        if shortcuts.matches("reader.read_aloud", keystroke) {
            self.read_aloud_play_pause(cx);
            return true;
        }
        if !self.read_aloud_open() {
            return false;
        }
        if shortcuts.matches("reader.read_aloud_next", keystroke) {
            self.step_read_aloud(1, cx);
        } else if shortcuts.matches("reader.read_aloud_previous", keystroke) {
            self.step_read_aloud(-1, cx);
        } else if shortcuts.matches("reader.read_aloud_next_paragraph", keystroke) {
            self.step_read_aloud_paragraph(true, cx);
        } else if shortcuts.matches("reader.read_aloud_previous_paragraph", keystroke) {
            self.step_read_aloud_paragraph(false, cx);
        } else {
            return false;
        }
        true
    }

    /// Test hook: what Read Aloud is doing (`None` while its bar is closed).
    #[doc(hidden)]
    pub fn read_aloud_probe_for_test(&self) -> Option<ReadAloudProbe> {
        let ra = self.read_aloud.as_ref()?;
        let doc = ra.document();
        Some(ReadAloudProbe {
            ready: doc.is_some(),
            playing: ra.playing,
            sentence: ra.sentence,
            sentences: doc.map_or(0, |d| d.sentences.len()),
            spoken: doc
                .and_then(|d| d.sentences.get(ra.sentence))
                .map(|s| s.spoken[ra.cut.map_or(0, |c| c.0).min(s.spoken.len())..].to_owned()),
            error: ra.error.clone(),
            piece: ra.chunk.as_ref().map(|c| c.text.clone()),
            status: self.status_line(ra).0,
            pages: (ra.first_page, ra.next_page),
            start: ra.start_word().map(|w| (w.page, w.word)),
        })
    }

    /// Test hook: where on screen the point `(x, y)` (0 to 1 across and down) of a page was
    /// last drawn.
    #[doc(hidden)]
    pub fn page_point_for_test(&self, page: usize, x: f32, y: f32) -> Option<Point<Pixels>> {
        let b = self.page_bounds.borrow().get(&page).copied()?;
        Some(point(
            b.origin.x + b.size.width * x,
            b.origin.y + b.size.height * y,
        ))
    }

    /// Test hook: a page's words, including those pulled out later for reading.
    #[doc(hidden)]
    pub fn page_words_for_test(&self, page: usize) -> Vec<TextWord> {
        self.read_aloud_words(page).map(<[TextWord]>::to_vec).unwrap_or_default()
    }

    /// Test hook: where Read Aloud will carry on from, as `(page, word)`.
    #[doc(hidden)]
    pub fn read_aloud_resume_for_test(&self) -> Option<(usize, usize)> {
        self.read_aloud_resume.map(|w| (w.page, w.word))
    }

    /// Test hook: active Reading View Read Aloud highlight as `(child_index, span_slot, byte_range)`.
    #[doc(hidden)]
    pub fn reading_view_read_aloud_highlight_for_test(
        &self,
    ) -> Option<(usize, usize, Range<usize>)> {
        self.reading_view_read_aloud_match()
    }
}

/// "1", "1.25", "0.75".
fn trim_speed(speed: f32) -> String {
    let s = format!("{speed:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentence(spoken: &str, paragraph: usize, kind: SentenceKind) -> zn_speech::Sentence {
        zn_speech::Sentence {
            words: Vec::new(),
            text: spoken.to_owned(),
            spoken: spoken.to_owned(),
            spans: Vec::new(),
            paragraph,
            kind,
        }
    }

    #[test]
    fn a_paragraph_is_spoken_as_one_piece() {
        let mut doc = SpeechDocument::default();
        doc.sentences = vec![
            sentence("Methods", 0, SentenceKind::Heading),
            sentence("We heat water.", 1, SentenceKind::Text),
            sentence("It boils.", 1, SentenceKind::Text),
            sentence("Then it cools.", 1, SentenceKind::Text),
            sentence("A new paragraph.", 2, SentenceKind::Text),
        ];
        // A heading goes alone.
        let heading = Chunk::make(&doc, 0, 0, 1500).unwrap_or_else(|| panic!("a piece"));
        assert_eq!((heading.text.as_str(), heading.end), ("Methods", 1));
        // The rest of a paragraph goes together, from where reading starts in its first
        // sentence, and stops at the next paragraph.
        let piece = Chunk::make(&doc, 1, 3, 1500).unwrap_or_else(|| panic!("a piece"));
        assert_eq!(piece.text, "heat water. It boils. Then it cools.");
        assert_eq!(piece.end, 4);
        // Word events in the piece are found in their own sentence again.
        assert_eq!(piece.locate(0), (1, 3));
        assert_eq!(piece.locate(5), (1, 8));
        assert_eq!(piece.locate(12), (2, 0));
        assert_eq!(piece.locate(22), (3, 0));
        assert_eq!(piece.locate(27), (3, 5));
        // A short limit keeps the piece to what fits (always at least one sentence).
        let short = Chunk::make(&doc, 1, 0, 20).unwrap_or_else(|| panic!("a piece"));
        assert_eq!((short.text.as_str(), short.end), ("We heat water.", 2));
        assert!(Chunk::make(&doc, 5, 0, 1500).is_none());

        // A passage ends with its last sentence, also in the middle of a paragraph.
        let mut to_the_end = Chunk::make(&doc, 1, 0, 1500).unwrap_or_else(|| panic!("a piece"));
        let whole = to_the_end.clone();
        to_the_end.end_before(2);
        assert_eq!((to_the_end.text.as_str(), to_the_end.end), ("We heat water.", 2));
        assert_eq!(to_the_end.starts, [0]);
        let mut after = whole.clone();
        after.end_before(whole.end);
        assert_eq!(after, whole);
    }

    #[test]
    fn speeds_print_without_trailing_zeros() {
        assert_eq!(trim_speed(1.0), "1");
        assert_eq!(trim_speed(1.25), "1.25");
        assert_eq!(trim_speed(0.5), "0.5");
    }

    #[test]
    fn pdf_words_feed_the_sentence_builder() {
        let w = |t: &str, x: f32, line: u32| TextWord {
            text: t.to_owned(),
            x,
            y: 0.3 + line as f32 * 0.02,
            w: 0.05,
            h: 0.012,
            line,
            vertical: false,
            style: Default::default(),
        };
        let page = vec![w("Water,", 0.1, 0), w("H2O,", 0.17, 0), w("boils.", 0.24, 0)];
        let doc = SpeechDocument::build([(0usize, page.as_slice())], &SpeechOptions::default());
        assert_eq!(doc.sentences.len(), 1);
        assert!(doc.sentences[0].spoken.contains("H 2 O"), "{}", doc.sentences[0].spoken);
        assert_eq!(doc.sentences[0].words.len(), 3);
    }

    #[test]
    fn resolve_phrase_matches_selected_sentence_on_page() {
        let w = |t: &str, x: f32, line: u32| TextWord {
            text: t.to_owned(),
            x,
            y: 0.3 + line as f32 * 0.02,
            w: 0.06,
            h: 0.012,
            line,
            vertical: false,
            style: Default::default(),
        };
        let page0 = vec![
            w("First", 0.10, 0),
            w("sentence.", 0.18, 0),
            w("Second", 0.30, 0),
            w("sentence", 0.38, 0),
            w("boils", 0.48, 0),
            w("water.", 0.56, 0),
        ];
        let doc = SpeechDocument::build([(0usize, page0.as_slice())], &SpeechOptions::default());
        assert_eq!(doc.sentences.len(), 2);
        assert_eq!(resolve_phrase_in_doc(&doc, 0, "boils water", true), Some(1));
        assert_eq!(
            resolve_phrase_in_doc(&doc, 0, "FIRST SENTENCE", true),
            Some(0)
        );
        assert_eq!(resolve_phrase_in_doc(&doc, 2, "boils water", false), None);
        assert_eq!(resolve_phrase_in_doc(&doc, 0, "absent text", true), Some(0));
    }
}
