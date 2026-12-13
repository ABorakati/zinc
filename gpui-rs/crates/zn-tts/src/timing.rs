//! When each word is heard, for voices that send audio without word times.
//!
//! A first guess shares the audio's length out over the words by their letters, with extra
//! time after commas and full stops. Over a whole paragraph that guess drifts, so the times are
//! fitted to the pauses actually heard in the audio: the silence after each sentence pins down
//! where the next one starts, and only the words within a sentence are guessed.

use std::ops::Range;
use std::time::Duration;

/// A silence at least this long between two sounds counts as a pause.
const MIN_PAUSE: Duration = Duration::from_millis(120);
/// The audio is measured in windows of this length.
const WINDOW: Duration = Duration::from_millis(10);

/// Where speech starts and ends in some audio, and the pauses in between (start, end).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pauses {
    pub speech: (Duration, Duration),
    pub pauses: Vec<(Duration, Duration)>,
}

/// Find the pauses in interleaved `samples` with `channels` channels at `rate` samples a second.
pub fn find_pauses(samples: &[f32], channels: usize, rate: u32) -> Pauses {
    let channels = channels.max(1);
    let per_window = ((rate as f64 * WINDOW.as_secs_f64()) as usize).max(1) * channels;
    let loudness: Vec<f32> = samples
        .chunks(per_window)
        .map(|w| (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt())
        .collect();
    if loudness.is_empty() {
        return Pauses::default();
    }
    // Quiet compared with the speech itself, so a soft voice still has pauses.
    let mut sorted = loudness.clone();
    sorted.sort_by(f32::total_cmp);
    let loud = sorted[(sorted.len() * 9 / 10).min(sorted.len() - 1)];
    let quiet = (loud * 0.06).max(1e-4);
    let at = |i: usize| WINDOW * i as u32;
    let Some(first) = loudness.iter().position(|&l| l >= quiet) else {
        return Pauses::default();
    };
    let last = loudness.iter().rposition(|&l| l >= quiet).unwrap_or(first);
    let min_windows = (MIN_PAUSE.as_millis() / WINDOW.as_millis()) as usize;
    let mut pauses = Vec::new();
    let mut run: Option<usize> = None;
    for (i, &l) in loudness.iter().enumerate().take(last + 1).skip(first) {
        match (l < quiet, run) {
            (true, None) => run = Some(i),
            (false, Some(s)) => {
                if i - s >= min_windows {
                    pauses.push((at(s), at(i)));
                }
                run = None;
            }
            _ => {}
        }
    }
    Pauses {
        speech: (at(first), at(last + 1)),
        pauses,
    }
}

/// The words of `text` (byte ranges), how long each takes compared with the others, and
/// whether it ends a sentence.
fn weighted_words(text: &str) -> Vec<(Range<usize>, f32, bool)> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                let w = &text[s..i];
                let mut weight = w.chars().filter(|c| c.is_alphanumeric()).count() as f32 + 1.5;
                let ends_sentence = w.ends_with(['.', '?', '!']);
                if w.ends_with([',', ';', ':']) {
                    weight += 3.0;
                } else if ends_sentence {
                    weight += 5.0;
                }
                words.push((s..i, weight, ends_sentence));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    words
}

/// Share `from..to` out over `words` by weight.
fn spread(words: &[(Range<usize>, f32, bool)], from: Duration, to: Duration, out: &mut Vec<(Duration, Range<usize>)>) {
    let sum: f32 = words.iter().map(|(_, w, _)| *w).sum::<f32>().max(1.0);
    let span = to.saturating_sub(from);
    let mut acc = 0.0f32;
    for (range, w, _) in words {
        out.push((from + span.mul_f32((acc / sum).clamp(0.0, 1.0)), range.clone()));
        acc += w;
    }
}

/// When each word of `text` starts, spread over `total` by the length of the words.
pub fn estimate_word_times(text: &str, total: Duration) -> Vec<(Duration, Range<usize>)> {
    let words = weighted_words(text);
    let mut out = Vec::with_capacity(words.len());
    spread(&words, Duration::ZERO, total, &mut out);
    out
}

/// When each word of `text` starts, fitted to the pauses heard in its audio: each sentence
/// after the first starts as a pause ends, the pause chosen for being long and about where the
/// sentence was expected.
pub fn fit_word_times(text: &str, heard: &Pauses) -> Vec<(Duration, Range<usize>)> {
    let words = weighted_words(text);
    let (s0, s1) = heard.speech;
    if words.is_empty() || s1 <= s0 {
        return estimate_word_times(text, s1);
    }
    let span = (s1 - s0).as_secs_f32();
    let sum: f32 = words.iter().map(|(_, w, _)| *w).sum::<f32>().max(1.0);
    // Where each sentence after the first is expected to start, from the first guess.
    let mut anchors: Vec<(usize, f32)> = Vec::new();
    let mut acc = 0.0f32;
    for (i, (_, w, ends)) in words.iter().enumerate() {
        acc += w;
        if *ends && i + 1 < words.len() {
            anchors.push((i + 1, s0.as_secs_f32() + span * acc / sum));
        }
    }
    let pauses = &heard.pauses;
    // Pair sentences with pauses in order (some of either may be left over), preferring long
    // pauses near where the sentence was expected.
    let score = |a: usize, p: usize| -> Option<f32> {
        let (start, end) = pauses[p];
        let off = (end.as_secs_f32() - anchors[a].1).abs() / span;
        (off <= 0.35).then(|| (end - start).as_secs_f32().min(1.0) * 2.0 - off * 3.0)
    };
    let (n, m) = (anchors.len(), pauses.len());
    let mut best = vec![vec![0.0f32; m + 1]; n + 1];
    for a in 1..=n {
        for p in 1..=m {
            let mut b = best[a - 1][p].max(best[a][p - 1]);
            if let Some(s) = score(a - 1, p - 1).filter(|s| *s > 0.0) {
                b = b.max(best[a - 1][p - 1] + s);
            }
            best[a][p] = b;
        }
    }
    // Walk back to find the pairs.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let (mut a, mut p) = (n, m);
    while a > 0 && p > 0 {
        if let Some(s) = score(a - 1, p - 1).filter(|s| *s > 0.0)
            && (best[a][p] - (best[a - 1][p - 1] + s)).abs() < 1e-6
        {
            pairs.push((a - 1, p - 1));
            a -= 1;
            p -= 1;
        } else if (best[a][p] - best[a - 1][p]).abs() < 1e-6 {
            a -= 1;
        } else {
            p -= 1;
        }
    }
    pairs.reverse();
    // Each stretch between pinned sentence starts is shared out by weight.
    let mut out = Vec::with_capacity(words.len());
    let (mut from_word, mut from_time) = (0usize, s0);
    for (a, p) in pairs {
        let (word, _) = anchors[a];
        let (pause_start, pause_end) = pauses[p];
        spread(&words[from_word..word], from_time, pause_start, &mut out);
        from_word = word;
        from_time = pause_end;
    }
    spread(&words[from_word..], from_time, s1, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mono audio at 1000 samples a second: sound for each length in `parts`, with silence
    /// between them (and before and after).
    fn audio(parts: &[(f32, f32)]) -> Vec<f32> {
        let mut out = Vec::new();
        for &(sound, silence) in parts {
            out.extend((0..(sound * 1000.0) as usize).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }));
            out.extend(std::iter::repeat_n(0.0, (silence * 1000.0) as usize));
        }
        out
    }

    fn start_of(times: &[(Duration, Range<usize>)], text: &str, word: &str) -> f32 {
        let at = text.find(word).unwrap_or(usize::MAX);
        times
            .iter()
            .find(|(_, r)| r.start == at)
            .map_or(-1.0, |(t, _)| t.as_secs_f32())
    }

    #[test]
    fn pauses_are_found_between_sounds() {
        let mut samples = vec![0.0; 300];
        samples.extend(audio(&[(1.0, 0.5), (0.8, 0.05), (0.6, 0.4)]));
        let heard = find_pauses(&samples, 1, 1000);
        assert_eq!(heard.speech.0, Duration::from_millis(300));
        assert_eq!(heard.speech.1, Duration::from_millis(300 + 1000 + 500 + 800 + 50 + 600));
        // The 50 ms gap is too short to be a pause.
        assert_eq!(heard.pauses, vec![(Duration::from_millis(1300), Duration::from_millis(1800))]);
        assert_eq!(find_pauses(&[0.0; 500], 1, 1000), Pauses::default());
    }

    #[test]
    fn sentences_start_where_the_voice_paused() {
        // The first sentence is short in letters but spoken slowly; a guess by letters alone
        // would start the second sentence far too early.
        let text = "One two. Three four five six seven eight. Nine ten eleven.";
        let samples = audio(&[(4.0, 0.5), (2.0, 0.15), (1.5, 0.6), (2.0, 0.0)]);
        let heard = find_pauses(&samples, 1, 1000);
        assert_eq!(heard.pauses.len(), 3, "{heard:?}");
        let times = fit_word_times(text, &heard);
        assert_eq!(times.len(), 11);
        assert!((start_of(&times, text, "Three") - 4.5).abs() < 0.03, "{times:?}");
        assert!((start_of(&times, text, "Nine") - 8.75).abs() < 0.03, "{times:?}");
        // Words keep their order.
        assert!(times.windows(2).all(|w| w[0].0 <= w[1].0));
        let guess = estimate_word_times(text, heard.speech.1);
        assert!(start_of(&guess, text, "Three") < 3.0, "the guess alone drifts: {guess:?}");
    }

    #[test]
    fn without_pauses_the_guess_is_used() {
        let text = "Hello there, world.";
        let heard = Pauses {
            speech: (Duration::ZERO, Duration::from_secs(3)),
            pauses: Vec::new(),
        };
        assert_eq!(fit_word_times(text, &heard), estimate_word_times(text, Duration::from_secs(3)));
        assert!(fit_word_times("", &heard).is_empty());
    }
}
