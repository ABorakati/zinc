//! macOS system voices through AVSpeechSynthesizer, with the word being spoken reported by
//! the system.

use std::sync::mpsc::Sender;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_avf_audio::{
    AVSpeechBoundary, AVSpeechSynthesisVoice, AVSpeechSynthesisVoiceQuality, AVSpeechSynthesizer,
    AVSpeechSynthesizerDelegate, AVSpeechUtterance,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSRange, NSString};

use crate::{system_rate, ProviderKind, SpeechEvent, Voice};

/// Novelty and sound-effect voices that cannot read a paper.
const NOVELTY: &[&str] = &[
    "Albert", "Bad News", "Bahh", "Bells", "Boing", "Bubbles", "Cellos", "Good News", "Jester",
    "Organ", "Superstar", "Trinoids", "Whisper", "Wobble", "Zarvox", "Deranged", "Hysterical",
    "Pipe Organ",
];

fn to_voice(v: &AVSpeechSynthesisVoice) -> Voice {
    // SAFETY: plain property reads on a voice object the system returned.
    let (id, name, lang, quality) = unsafe { (v.identifier(), v.name(), v.language(), v.quality()) };
    let detail = if quality == AVSpeechSynthesisVoiceQuality(3) {
        "Premium"
    } else if quality == AVSpeechSynthesisVoiceQuality(2) {
        "Enhanced"
    } else {
        ""
    };
    Voice::new(
        ProviderKind::System,
        &id.to_string(),
        &name.to_string(),
        &lang.to_string(),
        detail,
    )
}

pub(crate) fn voices() -> Vec<Voice> {
    // SAFETY: a class method with no arguments; the array holds voice objects.
    let all = unsafe { AVSpeechSynthesisVoice::speechVoices() };
    let mut out: Vec<Voice> = all
        .iter()
        .map(|v| to_voice(&v))
        .filter(|v| !NOVELTY.contains(&v.name.as_str()))
        .collect();
    out.sort_by(|a, b| {
        a.language
            .cmp(&b.language)
            .then_with(|| quality_rank(&b.detail).cmp(&quality_rank(&a.detail)))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn quality_rank(detail: &str) -> u8 {
    match detail {
        "Premium" => 2,
        "Enhanced" => 1,
        _ => 0,
    }
}

pub(crate) fn default_voice() -> Option<Voice> {
    // SAFETY: passing no language asks for the voice of the user's current language.
    let v = unsafe { AVSpeechSynthesisVoice::voiceWithLanguage(None) }?;
    Some(to_voice(&v))
}

/// One spoken utterance and how to turn the system's UTF-16 offsets into byte offsets.
struct Pending {
    utterance_ptr: usize,
    id: u64,
    /// Byte offset of each UTF-16 position, plus one past the end.
    utf16_to_byte: Vec<usize>,
}

struct DelegateIvars {
    events: Sender<SpeechEvent>,
    pending: Mutex<Vec<Pending>>,
}

impl DelegateIvars {
    fn with<R>(&self, utterance: &AVSpeechUtterance, f: impl FnOnce(&Pending) -> R) -> Option<R> {
        let ptr = utterance as *const AVSpeechUtterance as usize;
        let list = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        list.iter().find(|p| p.utterance_ptr == ptr).map(f)
    }

    fn remove(&self, utterance: &AVSpeechUtterance) -> Option<u64> {
        let ptr = utterance as *const AVSpeechUtterance as usize;
        let mut list = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let i = list.iter().position(|p| p.utterance_ptr == ptr)?;
        Some(list.remove(i).id)
    }

    fn emit(&self, e: SpeechEvent) {
        if self.events.send(e).is_err() {
            log::debug!("read aloud: no one is listening for events");
        }
    }
}

// SAFETY:
// - `NSObject` has no subclassing requirements.
// - The class does not implement `Drop`; its ivars are `Send + Sync`, as the delegate protocol
//   requires, because the system may call it on any thread.
define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct ZincReadAloudDelegate;

    unsafe impl NSObjectProtocol for ZincReadAloudDelegate {}

    unsafe impl AVSpeechSynthesizerDelegate for ZincReadAloudDelegate {
        #[unsafe(method(speechSynthesizer:didStartSpeechUtterance:))]
        fn did_start(&self, _synth: &AVSpeechSynthesizer, utterance: &AVSpeechUtterance) {
            if let Some(id) = self.ivars().with(utterance, |p| p.id) {
                self.ivars().emit(SpeechEvent::Started {
                    utterance: id,
                    exact_words: true,
                });
            }
        }

        #[unsafe(method(speechSynthesizer:willSpeakRangeOfSpeechString:utterance:))]
        fn will_speak(&self, _synth: &AVSpeechSynthesizer, range: NSRange, utterance: &AVSpeechUtterance) {
            let event = self.ivars().with(utterance, |p| {
                let map = &p.utf16_to_byte;
                let last = map.len().saturating_sub(1);
                let start = map[range.location.min(last)];
                let end = map[(range.location + range.length).min(last)];
                SpeechEvent::Word {
                    utterance: p.id,
                    range: start..end,
                }
            });
            if let Some(e) = event {
                self.ivars().emit(e);
            }
        }

        #[unsafe(method(speechSynthesizer:didFinishSpeechUtterance:))]
        fn did_finish(&self, _synth: &AVSpeechSynthesizer, utterance: &AVSpeechUtterance) {
            if let Some(id) = self.ivars().remove(utterance) {
                self.ivars().emit(SpeechEvent::Finished { utterance: id });
            }
        }

        #[unsafe(method(speechSynthesizer:didCancelSpeechUtterance:))]
        fn did_cancel(&self, _synth: &AVSpeechSynthesizer, utterance: &AVSpeechUtterance) {
            // Cancelled by Zinc itself: no event.
            self.ivars().remove(utterance);
        }
    }
);

impl ZincReadAloudDelegate {
    fn new(events: Sender<SpeechEvent>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars {
            events,
            pending: Mutex::new(Vec::new()),
        });
        // SAFETY: `NSObject`'s `-init` is safe on a freshly allocated subclass with ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct SystemSpeaker {
    synth: Retained<AVSpeechSynthesizer>,
    delegate: Retained<ZincReadAloudDelegate>,
}

impl SystemSpeaker {
    pub(crate) fn new(events: Sender<SpeechEvent>) -> Self {
        // SAFETY: creating a synthesizer has no preconditions.
        let synth = unsafe { AVSpeechSynthesizer::new() };
        let delegate = ZincReadAloudDelegate::new(events);
        // SAFETY: the delegate is a weak property; `self.delegate` keeps it alive for as long
        // as the synthesizer is used.
        unsafe { synth.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Self { synth, delegate }
    }

    pub(crate) fn speak(&self, id: u64, text: &str, voice_id: &str, speed: f32) {
        self.stop();
        let ns_text = NSString::from_str(text);
        // SAFETY: building an utterance from a string and setting its properties.
        let utterance = unsafe { AVSpeechUtterance::speechUtteranceWithString(&ns_text) };
        // SAFETY: looking up a voice by identifier returns `None` when it is not installed.
        let voice = unsafe { AVSpeechSynthesisVoice::voiceWithIdentifier(&NSString::from_str(voice_id)) };
        // SAFETY: plain property setters on the new utterance.
        unsafe {
            utterance.setVoice(voice.as_deref());
            utterance.setRate(system_rate(speed));
            utterance.setPreUtteranceDelay(0.0);
            utterance.setPostUtteranceDelay(0.0);
        }
        let mut utf16_to_byte = Vec::with_capacity(text.len() + 1);
        for (byte, c) in text.char_indices() {
            for _ in 0..c.len_utf16() {
                utf16_to_byte.push(byte);
            }
        }
        utf16_to_byte.push(text.len());
        {
            let mut list = self
                .delegate
                .ivars()
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            list.push(Pending {
                utterance_ptr: Retained::as_ptr(&utterance) as usize,
                id,
                utf16_to_byte,
            });
        }
        // SAFETY: the utterance is retained by the synthesizer while it is queued.
        unsafe { self.synth.speakUtterance(&utterance) };
    }

    pub(crate) fn pause(&self) {
        // SAFETY: pausing has no preconditions; it returns false when nothing is speaking.
        unsafe { self.synth.pauseSpeakingAtBoundary(AVSpeechBoundary::Word) };
    }

    pub(crate) fn resume(&self) {
        // SAFETY: continuing has no preconditions; it returns false when nothing is paused.
        unsafe { self.synth.continueSpeaking() };
    }

    pub(crate) fn stop(&self) {
        // SAFETY: stopping has no preconditions; it returns false when nothing is speaking.
        unsafe { self.synth.stopSpeakingAtBoundary(AVSpeechBoundary::Immediate) };
    }
}

impl Drop for SystemSpeaker {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: clearing the weak delegate property.
        unsafe { self.synth.setDelegate(None) };
    }
}
