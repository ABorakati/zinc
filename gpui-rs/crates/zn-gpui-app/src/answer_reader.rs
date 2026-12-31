//! Reads an answer of AI Chat aloud, a paragraph after another, with the app's one speaker.
//!
//! The voices, their settings and the speaker are Read Aloud's (`zn_ui_state::read_aloud`).
//! Whoever else starts to speak, such as a paper in a reader, takes the speaker over.

use std::time::Duration;

use gpui::{AsyncApp, Context, Entity, Task, WeakEntity};
use zn_chat_ui::{AnswerSpeech, AnswerVoice};
use zn_i18n::{MsgId, t};
use zn_ui_state::AppState;
use zn_ui_state::read_aloud::{self as ra, ProviderKind, SpeechEvent, Speaker};

const POLL_EVERY: Duration = Duration::from_millis(100);

struct Reading {
    message: String,
    pieces: Vec<String>,
    /// The piece being spoken.
    at: usize,
    voice: String,
    utterance: u64,
    paused: bool,
    /// A model is rewriting the answer before it is read.
    preparing: bool,
    failed: Option<String>,
}

impl Reading {
    fn of(message: String, pieces: Vec<String>) -> Self {
        Self {
            message,
            pieces,
            at: 0,
            voice: String::new(),
            utterance: 0,
            paused: false,
            preparing: false,
            failed: None,
        }
    }
}

pub(crate) struct AnswerReader {
    state: Entity<AppState>,
    reading: Option<Reading>,
    poll: Option<Task<()>>,
}

/// The voice to read answers with, or why there is none, in words for the user.
pub(crate) fn voice_for(st: &AppState, choice: AnswerVoice) -> Result<String, MsgId> {
    let own = st.read_aloud.voice.trim();
    let of = |kind: ProviderKind| {
        ra::split_voice_id(own)
            .filter(|(k, _)| *k == kind)
            .map(|_| own.to_owned())
    };
    match choice {
        AnswerVoice::ReadAloud => st
            .read_aloud_voice()
            .ok_or(MsgId::AppChatNoVoice),
        AnswerVoice::System => of(ProviderKind::System)
            .or_else(|| Speaker::default_system_voice().map(|v| v.id))
            .ok_or(MsgId::AppChatNoSystemVoice),
        AnswerVoice::Server => {
            let kind = ProviderKind::Compatible;
            if !st.read_aloud.providers.ready().contains(&kind) {
                return Err(MsgId::ChatVoiceServerHint);
            }
            of(kind)
                .or_else(|| {
                    let listed = st.read_aloud.providers.get(kind)?.listed_voices();
                    Some(format!("{}:{}", kind.id(), listed.first()?))
                })
                .or_else(|| {
                    st.read_aloud_voices
                        .voices
                        .iter()
                        .find(|v| v.provider == kind)
                        .map(|v| v.id.clone())
                })
                .ok_or(MsgId::AppChatServerNoVoice)
        }
    }
}

impl AnswerReader {
    pub(crate) fn new(state: Entity<AppState>) -> Self {
        Self {
            state,
            reading: None,
            poll: None,
        }
    }

    /// The answer being read, and what its reading is doing.
    pub(crate) fn status(&self) -> Option<(&str, AnswerSpeech)> {
        let reading = self.reading.as_ref()?;
        let speech = match &reading.failed {
            Some(why) => AnswerSpeech::Failed(why.clone()),
            None if reading.preparing => AnswerSpeech::Preparing,
            None if reading.paused => AnswerSpeech::Paused,
            None => AnswerSpeech::Playing,
        };
        Some((&reading.message, speech))
    }

    /// Shows that `message` is being rewritten before it is read.
    pub(crate) fn prepare(&mut self, message: String, cx: &mut Context<Self>) {
        self.stop(cx);
        self.reading = Some(Reading {
            preparing: true,
            ..Reading::of(message, Vec::new())
        });
        cx.notify();
    }

    /// The rewritten text of `message` arrived, or why there is none. Nothing happens when the
    /// user has moved on, to another answer or to something else that speaks.
    pub(crate) fn prepared(
        &mut self,
        message: &str,
        pieces: Result<Vec<String>, String>,
        choice: AnswerVoice,
        cx: &mut Context<Self>,
    ) {
        let Some(reading) = self
            .reading
            .as_mut()
            .filter(|r| r.preparing && r.message == message)
        else {
            return;
        };
        match pieces {
            Ok(pieces) => {
                if ra::player(cx).owner.is_some() {
                    self.stop(cx);
                    return;
                }
                let message = message.to_owned();
                self.start(message, pieces, choice, cx);
            }
            Err(why) => {
                reading.preparing = false;
                reading.failed = Some(why);
                cx.notify();
            }
        }
    }

    /// Reads `pieces`, the text of the answer `message`.
    pub(crate) fn start(
        &mut self,
        message: String,
        pieces: Vec<String>,
        choice: AnswerVoice,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        // Loads the keys of online voices, and lists the voices, when not done yet.
        self.state
            .update(cx, |st, cx| st.refresh_read_aloud_voices(false, cx));
        let voice = voice_for(self.state.read(cx), choice);
        let mut reading = Reading::of(message, pieces);
        match voice {
            Ok(voice) => reading.voice = voice,
            Err(why) => reading.failed = Some(t(why).to_string()),
        }
        if reading.pieces.is_empty() {
            reading.failed = Some(t(MsgId::AppChatNothingToRead).to_string());
        }
        let ready = reading.failed.is_none();
        self.reading = Some(reading);
        if ready {
            self.speak(cx);
            self.poll = Some(cx.spawn(async |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    cx.background_executor().timer(POLL_EVERY).await;
                    if !this.update(cx, |this, cx| this.listen(cx)).unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    /// Gives the current piece to the speaker, taking it over.
    fn speak(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let prefs = self.state.read(cx).read_aloud.clone();
        let Some(reading) = self.reading.as_mut() else {
            return;
        };
        let player = ra::player(cx);
        player.claim(me);
        player.speaker.set_volume(prefs.volume);
        reading.utterance = player.next_utterance();
        let piece = &reading.pieces[reading.at];
        match player.speaker.speak(
            reading.utterance,
            piece,
            &reading.voice,
            prefs.speed,
            &prefs.providers,
        ) {
            Ok(()) => {
                if let Some(next) = reading.pieces.get(reading.at + 1) {
                    player
                        .speaker
                        .prepare(next, &reading.voice, prefs.speed, &prefs.providers);
                }
            }
            Err(e) => {
                reading.failed = Some(e.to_string());
                player.release(me);
            }
        }
    }

    /// Hears what the speaker says. `false` ends the polling.
    fn listen(&mut self, cx: &mut Context<Self>) -> bool {
        let me = cx.entity_id();
        let Some(reading) = self.reading.as_ref().filter(|r| r.failed.is_none()) else {
            return false;
        };
        let utterance = reading.utterance;
        let player = ra::player(cx);
        if player.owner != Some(me) {
            // A paper, or a voice sample, took the speaker.
            self.reading = None;
            cx.notify();
            return false;
        }
        for event in player.speaker.poll() {
            match event {
                SpeechEvent::Finished { utterance: done } if done == utterance => {
                    let Some(reading) = self.reading.as_mut() else {
                        return false;
                    };
                    if reading.at + 1 < reading.pieces.len() {
                        reading.at += 1;
                        self.speak(cx);
                    } else {
                        self.stop(cx);
                        return false;
                    }
                    cx.notify();
                    return true;
                }
                SpeechEvent::Failed {
                    utterance: failed,
                    message,
                } if failed == utterance => {
                    if let Some(reading) = self.reading.as_mut() {
                        reading.failed = Some(message);
                    }
                    ra::player(cx).release(me);
                    cx.notify();
                    return false;
                }
                _ => {}
            }
        }
        true
    }

    pub(crate) fn pause(&mut self, cx: &mut Context<Self>) {
        self.set_paused(true, cx);
    }

    pub(crate) fn resume(&mut self, cx: &mut Context<Self>) {
        self.set_paused(false, cx);
    }

    fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        let Some(reading) = self.reading.as_mut().filter(|r| r.paused != paused) else {
            return;
        };
        let player = ra::player(cx);
        if player.owner != Some(me) {
            return;
        }
        reading.paused = paused;
        if paused {
            player.speaker.pause();
        } else {
            player.speaker.resume();
        }
        cx.notify();
    }

    /// Ends the reading. A paper being read by someone else goes on.
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        if self.reading.take().is_some() {
            let me = cx.entity_id();
            ra::player(cx).release(me);
            cx.notify();
        }
    }
}
