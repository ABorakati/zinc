//! Plays online and server voices: fetches audio on worker threads, keeps a few sentences
//! ready, and plays them in-process with `rodio`, reporting word progress as it goes.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::ops::Range;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use rodio::buffer::SamplesBuffer;
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Sample, SampleRate, Source};

use crate::providers::synthesize;
use crate::{find_pauses, fit_word_times, ProviderKind, ProviderSettings, SpeechEvent};

/// Decoded clips kept: the one playing, the one fetched ahead, and a couple of recent ones for
/// going back. A clip can be a whole paragraph (about 45 s, a few megabytes of samples).
const CACHE_SIZE: usize = 4;
const TICK: Duration = Duration::from_millis(20);

#[derive(Clone)]
struct Job {
    kind: ProviderKind,
    voice: String,
    text: String,
    speed: f32,
    settings: ProviderSettings,
}

impl Job {
    fn key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.kind.hash(&mut h);
        self.voice.hash(&mut h);
        self.text.hash(&mut h);
        ((self.speed * 100.0).round() as i32).hash(&mut h);
        self.settings.address.hash(&mut h);
        self.settings.model.hash(&mut h);
        self.settings.region.hash(&mut h);
        self.settings.api_key.hash(&mut h);
        h.finish()
    }
}

enum Cmd {
    Speak { utterance: u64, job: Job },
    Prepare(Job),
    Pause,
    Resume,
    Stop,
    Volume(f32),
}

/// Decoded audio for one sentence.
struct Clip {
    channels: ChannelCount,
    rate: SampleRate,
    samples: Arc<Vec<Sample>>,
    words: Vec<(Duration, Range<usize>)>,
    /// The word times came from the service, not estimated.
    exact_words: bool,
}

fn decode(bytes: Vec<u8>, text: &str, words: Option<Vec<(Duration, Range<usize>)>>) -> Result<Clip, String> {
    let decoder = Decoder::try_from(Cursor::new(bytes))
        .map_err(|e| format!("The audio could not be played: {e}"))?;
    let channels = decoder.channels();
    let rate = decoder.sample_rate();
    let samples: Vec<Sample> = decoder.collect();
    if samples.is_empty() {
        return Err("The service sent empty audio.".into());
    }
    let exact_words = words.is_some();
    // Without word times from the service, fit a guess to the pauses heard in the audio.
    let words = words.unwrap_or_else(|| {
        let heard = find_pauses(&samples, usize::from(channels.get()), rate.get());
        fit_word_times(text, &heard)
    });
    Ok(Clip {
        channels,
        rate,
        samples: Arc::new(samples),
        words,
        exact_words,
    })
}

struct Current {
    utterance: u64,
    key: u64,
    player: Option<rodio::Player>,
    words: Vec<(Duration, Range<usize>)>,
    next_word: usize,
}

pub(crate) struct Player {
    cmd: Sender<Cmd>,
}

impl Player {
    pub(crate) fn start(events: Sender<SpeechEvent>) -> Self {
        let (cmd, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("zinc-read-aloud".into())
            .spawn(move || Worker::new(events).run(rx));
        if let Err(e) = spawned {
            log::error!("read aloud: could not start the audio thread: {e}");
        }
        Self { cmd }
    }

    fn send(&self, c: Cmd) {
        if self.cmd.send(c).is_err() {
            log::warn!("read aloud: the audio thread has stopped");
        }
    }

    pub(crate) fn speak(&self, utterance: u64, text: &str, kind: ProviderKind, voice: &str, speed: f32, settings: &ProviderSettings) {
        self.send(Cmd::Speak {
            utterance,
            job: Job {
                kind,
                voice: voice.to_owned(),
                text: text.to_owned(),
                speed,
                settings: settings.clone(),
            },
        });
    }

    pub(crate) fn prepare(&self, text: &str, kind: ProviderKind, voice: &str, speed: f32, settings: &ProviderSettings) {
        self.send(Cmd::Prepare(Job {
            kind,
            voice: voice.to_owned(),
            text: text.to_owned(),
            speed,
            settings: settings.clone(),
        }));
    }

    pub(crate) fn pause(&self) {
        self.send(Cmd::Pause);
    }

    pub(crate) fn resume(&self) {
        self.send(Cmd::Resume);
    }

    pub(crate) fn stop(&self) {
        self.send(Cmd::Stop);
    }

    pub(crate) fn set_volume(&self, v: f32) {
        self.send(Cmd::Volume(v.clamp(0.0, 1.0)));
    }
}

struct Worker {
    events: Sender<SpeechEvent>,
    done_tx: Sender<(u64, Result<Clip, String>)>,
    done_rx: Receiver<(u64, Result<Clip, String>)>,
    cache: VecDeque<(u64, Arc<Clip>)>,
    pending: HashSet<u64>,
    current: Option<Current>,
    sink: Option<MixerDeviceSink>,
    volume: f32,
    paused: bool,
}

impl Worker {
    fn new(events: Sender<SpeechEvent>) -> Self {
        let (done_tx, done_rx) = channel();
        Self {
            events,
            done_tx,
            done_rx,
            cache: VecDeque::new(),
            pending: HashSet::new(),
            current: None,
            sink: None,
            volume: 1.0,
            paused: false,
        }
    }

    fn emit(&self, e: SpeechEvent) {
        // The reader may have closed; nothing to tell then.
        if self.events.send(e).is_err() {
            log::debug!("read aloud: no one is listening for events");
        }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            // Nothing playing (or paused) and nothing being fetched: sleep until told to do
            // something, rather than waking every tick.
            let idle = (self.current.is_none() || self.paused) && self.pending.is_empty();
            let got = if idle {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(TICK)
            };
            match got {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            while let Ok((key, result)) = self.done_rx.try_recv() {
                self.fetched(key, result);
            }
            self.tick();
        }
        if let Some(cur) = self.current.take()
            && let Some(p) = cur.player {
                p.stop();
            }
    }

    fn cached(&self, key: u64) -> Option<Arc<Clip>> {
        self.cache.iter().find(|(k, _)| *k == key).map(|(_, c)| c.clone())
    }

    fn fetch(&mut self, job: Job) {
        let key = job.key();
        if self.pending.contains(&key) || self.cached(key).is_some() {
            return;
        }
        self.pending.insert(key);
        let done = self.done_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("zinc-read-aloud-fetch".into())
            .spawn(move || {
                let result = synthesize(job.kind, &job.voice, &job.text, job.speed, &job.settings)
                    .map_err(|e| e.to_string())
                    .and_then(|audio| decode(audio.bytes, &job.text, audio.words));
                // The worker may have stopped; then the clip is not needed.
                if done.send((key, result)).is_err() {
                    log::debug!("read aloud: fetched audio after the reader closed");
                }
            });
        if let Err(e) = spawned {
            log::error!("read aloud: could not start a fetch: {e}");
            self.fetched(key, Err(format!("Could not start fetching the speech: {e}")));
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Speak { utterance, job } => {
                self.stop_current();
                self.paused = false;
                let key = job.key();
                self.current = Some(Current {
                    utterance,
                    key,
                    player: None,
                    words: Vec::new(),
                    next_word: 0,
                });
                match self.cached(key) {
                    Some(clip) => self.play(clip),
                    None => self.fetch(job),
                }
            }
            Cmd::Prepare(job) => self.fetch(job),
            Cmd::Pause => {
                self.paused = true;
                if let Some(p) = self.current.as_ref().and_then(|c| c.player.as_ref()) {
                    p.pause();
                }
            }
            Cmd::Resume => {
                self.paused = false;
                if let Some(p) = self.current.as_ref().and_then(|c| c.player.as_ref()) {
                    p.play();
                }
            }
            Cmd::Stop => {
                self.stop_current();
                self.paused = false;
            }
            Cmd::Volume(v) => {
                self.volume = v;
                if let Some(p) = self.current.as_ref().and_then(|c| c.player.as_ref()) {
                    p.set_volume(v);
                }
            }
        }
    }

    fn stop_current(&mut self) {
        if let Some(cur) = self.current.take()
            && let Some(p) = cur.player {
                p.stop();
            }
    }

    fn fetched(&mut self, key: u64, result: Result<Clip, String>) {
        self.pending.remove(&key);
        let waiting = self.current.as_ref().is_some_and(|c| c.key == key && c.player.is_none());
        match result {
            Ok(clip) => {
                let clip = Arc::new(clip);
                self.cache.push_back((key, clip.clone()));
                while self.cache.len() > CACHE_SIZE {
                    self.cache.pop_front();
                }
                if waiting {
                    self.play(clip);
                }
            }
            Err(message) => {
                // Only the sentence being read fails; a sentence fetched ahead of time that
                // failed is fetched again when its turn comes.
                if waiting && let Some(cur) = self.current.take() {
                    self.emit(SpeechEvent::Failed {
                        utterance: cur.utterance,
                        message,
                    });
                }
            }
        }
    }

    fn play(&mut self, clip: Arc<Clip>) {
        if self.sink.is_none() {
            match DeviceSinkBuilder::open_default_sink() {
                Ok(mut s) => {
                    s.log_on_drop(false);
                    self.sink = Some(s);
                }
                Err(e) => {
                    if let Some(cur) = self.current.take() {
                        self.emit(SpeechEvent::Failed {
                            utterance: cur.utterance,
                            message: format!("No sound output is available: {e}"),
                        });
                    }
                    return;
                }
            }
        }
        let (Some(sink), Some(cur)) = (self.sink.as_ref(), self.current.as_mut()) else {
            return;
        };
        let player = rodio::Player::connect_new(sink.mixer());
        player.set_volume(self.volume);
        player.append(SamplesBuffer::new(clip.channels, clip.rate, clip.samples.as_ref().clone()));
        if self.paused {
            player.pause();
        }
        cur.player = Some(player);
        cur.words = clip.words.clone();
        cur.next_word = 0;
        let utterance = cur.utterance;
        self.emit(SpeechEvent::Started {
            utterance,
            exact_words: clip.exact_words,
        });
    }

    fn tick(&mut self) {
        let mut out = Vec::new();
        let mut finished = None;
        if let Some(cur) = self.current.as_mut()
            && let Some(player) = cur.player.as_ref() {
                let pos = player.get_pos();
                while let Some((at, range)) = cur.words.get(cur.next_word) {
                    if *at > pos {
                        break;
                    }
                    out.push(SpeechEvent::Word {
                        utterance: cur.utterance,
                        range: range.clone(),
                    });
                    cur.next_word += 1;
                }
                if player.empty() {
                    finished = Some(cur.utterance);
                }
            }
        for e in out {
            self.emit(e);
        }
        if let Some(utterance) = finished {
            self.current = None;
            self.emit(SpeechEvent::Finished { utterance });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny mono WAV file.
    fn wav(samples: usize) -> Vec<u8> {
        let rate: u32 = 8000;
        let data_len = (samples * 2) as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * 2).to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.extend(std::iter::repeat_n(0u8, samples * 2));
        v
    }

    #[test]
    fn decoded_audio_gets_estimated_word_times() {
        let clip = decode(wav(8000), "one two three", None);
        let Ok(clip) = clip else {
            panic!("decode failed");
        };
        assert_eq!(clip.words.len(), 3);
        assert!(!clip.exact_words, "these times are estimated");
        assert!(clip.words[2].0 < Duration::from_secs(1));
        assert!(decode(b"junk".to_vec(), "x", None).is_err());
    }

    #[test]
    fn a_failed_fetch_ahead_leaves_the_sentence_being_read_alone() {
        let (tx, rx) = channel();
        let mut worker = Worker::new(tx);
        worker.current = Some(Current {
            utterance: 7,
            key: 10,
            player: None,
            words: Vec::new(),
            next_word: 0,
        });
        // The next sentence, fetched ahead, fails: nothing to tell, still waiting for 10.
        worker.fetched(20, Err("refused".into()));
        assert!(rx.try_recv().is_err());
        assert!(worker.current.as_ref().is_some_and(|c| c.utterance == 7));
        // The sentence being read fails: that is told.
        worker.fetched(10, Err("refused".into()));
        match rx.try_recv() {
            Ok(SpeechEvent::Failed { utterance, message }) => {
                assert_eq!(utterance, 7);
                assert_eq!(message, "refused");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(worker.current.is_none());
    }

    #[test]
    fn job_keys_change_with_voice_and_speed() {
        let job = Job {
            kind: ProviderKind::Kokoro,
            voice: "af_bella".into(),
            text: "Hello.".into(),
            speed: 1.0,
            settings: ProviderSettings::default(),
        };
        let mut faster = job.clone();
        faster.speed = 1.5;
        let mut other = job.clone();
        other.voice = "bm_george".into();
        assert_ne!(job.key(), faster.key());
        assert_ne!(job.key(), other.key());
        assert_eq!(job.key(), job.clone().key());
    }
}
