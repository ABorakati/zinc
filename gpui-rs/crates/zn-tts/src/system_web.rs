//! Browser (`wasm32`) system voices via the Web Speech API (`window.speechSynthesis`).
//!
//! Reports word boundaries directly from `SpeechSynthesisUtterance.onboundary`, translating
//! JavaScript UTF-16 code-unit offsets into valid UTF-8 byte ranges.

use std::ops::Range;

/// Build a lookup table mapping each UTF-16 code-unit offset in `text` (plus one past the end)
/// to its starting UTF-8 byte offset.
fn build_utf16_to_byte(text: &str) -> Vec<usize> {
    let mut map = Vec::with_capacity(text.len() + 1);
    for (byte, ch) in text.char_indices() {
        for _ in 0..ch.len_utf16() {
            map.push(byte);
        }
    }
    map.push(text.len());
    map
}

/// Convert a Web Speech `onboundary` UTF-16 `charIndex` (and optional `charLength`) into a
/// non-empty UTF-8 byte range inside `text`.
fn utf16_word_range(
    text: &str,
    utf16_to_byte: &[usize],
    char_index: usize,
    char_length: Option<usize>,
) -> Option<Range<usize>> {
    let last = utf16_to_byte.len().saturating_sub(1);
    let start = utf16_to_byte[char_index.min(last)];
    if start >= text.len() {
        return None;
    }
    let end = match char_length.filter(|&n| n > 0) {
        Some(len) => utf16_to_byte[char_index.saturating_add(len).min(last)],
        None => {
            let rest = &text[start..];
            let word_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            start + word_len
        }
    };
    (end > start).then_some(start..end)
}

#[cfg(target_arch = "wasm32")]
mod runtime {
    use std::sync::mpsc::Sender;

    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    use super::{build_utf16_to_byte, utf16_word_range};
    use crate::{ProviderKind, SpeechEvent, Voice};

    fn speech_synthesis() -> Option<JsValue> {
        let global = js_sys::global();
        let synth = js_sys::Reflect::get(&global, &JsValue::from_str("speechSynthesis")).ok()?;
        if !synth.is_null() && synth.is_object() {
            Some(synth)
        } else {
            None
        }
    }

    fn utterance_ctor() -> Option<js_sys::Function> {
        let global = js_sys::global();
        let ctor =
            js_sys::Reflect::get(&global, &JsValue::from_str("SpeechSynthesisUtterance")).ok()?;
        ctor.dyn_into::<js_sys::Function>().ok()
    }

    pub(crate) fn is_available() -> bool {
        speech_synthesis().is_some() && utterance_ctor().is_some()
    }

    fn call_method(target: &JsValue, name: &str, args: &js_sys::Array) -> Result<JsValue, JsValue> {
        let func_val = js_sys::Reflect::get(target, &JsValue::from_str(name))?;
        let func: js_sys::Function = func_val.dyn_into()?;
        js_sys::Reflect::apply(&func, target, args)
    }

    fn set_prop(target: &JsValue, key: &str, value: &JsValue) {
        if let Err(e) = js_sys::Reflect::set(target, &JsValue::from_str(key), value) {
            log::debug!("read aloud: could not set {key} on SpeechSynthesisUtterance: {e:?}");
        }
    }

    fn get_string(obj: &JsValue, key: &str) -> String {
        js_sys::Reflect::get(obj, &JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    }

    fn get_bool(obj: &JsValue, key: &str) -> bool {
        js_sys::Reflect::get(obj, &JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn get_usize(obj: &JsValue, key: &str) -> Option<usize> {
        let v = js_sys::Reflect::get(obj, &JsValue::from_str(key)).ok()?;
        let n = v.as_f64()?;
        if n.is_finite() && n >= 0.0 {
            Some(n as usize)
        } else {
            None
        }
    }

    fn raw_voices(synth: &JsValue) -> Vec<JsValue> {
        let Ok(val) = call_method(synth, "getVoices", &js_sys::Array::new()) else {
            return Vec::new();
        };
        if let Ok(arr) = val.clone().dyn_into::<js_sys::Array>() {
            return arr.iter().collect();
        }
        if !val.is_null() && val.is_object() {
            return js_sys::Array::from(&val).iter().collect();
        }
        Vec::new()
    }

    fn js_voice_to_voice(obj: &JsValue) -> Option<(Voice, bool)> {
        let name = get_string(obj, "name");
        let uri = get_string(obj, "voiceURI");
        let lang = get_string(obj, "lang");
        let local = get_bool(obj, "localService");
        let is_default = get_bool(obj, "default");
        let id = if uri.is_empty() {
            name.as_str()
        } else {
            uri.as_str()
        };
        if id.is_empty() {
            return None;
        }
        let display_name = if name.is_empty() { id } else { name.as_str() };
        let detail = if local { "Local" } else { "Browser" };
        Some((
            Voice::new(ProviderKind::System, id, display_name, &lang, detail),
            is_default,
        ))
    }

    pub(crate) fn voices() -> Vec<Voice> {
        let Some(synth) = speech_synthesis() else {
            return Vec::new();
        };
        raw_voices(&synth)
            .iter()
            .filter_map(|v| js_voice_to_voice(v).map(|(voice, _)| voice))
            .collect()
    }

    pub(crate) fn default_voice() -> Option<Voice> {
        let synth = speech_synthesis()?;
        let mut first = None;
        for raw in raw_voices(&synth) {
            let Some((voice, is_default)) = js_voice_to_voice(&raw) else {
                continue;
            };
            if is_default {
                return Some(voice);
            }
            if first.is_none() {
                first = Some(voice);
            }
        }
        first
    }

    fn emit_event(events: &Sender<SpeechEvent>, event: SpeechEvent) {
        if events.send(event).is_err() {
            log::debug!("read aloud: no one is listening for events");
        }
    }

    struct ActiveCallbacks {
        utterance: JsValue,
        _onboundary: Closure<dyn FnMut(JsValue)>,
        _onend: Closure<dyn FnMut(JsValue)>,
        _onerror: Closure<dyn FnMut(JsValue)>,
    }

    pub(crate) struct SystemSpeaker {
        events: Sender<SpeechEvent>,
        active: Option<ActiveCallbacks>,
    }

    impl SystemSpeaker {
        pub(crate) fn new(events: Sender<SpeechEvent>) -> Self {
            Self {
                events,
                active: None,
            }
        }

        fn detach_active(&mut self) -> bool {
            let Some(active) = self.active.take() else {
                return false;
            };
            // Clear JS event handler properties before dropping the Rust closures so a delayed
            // browser callback (e.g. `onerror: "canceled"`) never invokes a dropped closure.
            set_prop(&active.utterance, "onboundary", &JsValue::NULL);
            set_prop(&active.utterance, "onend", &JsValue::NULL);
            set_prop(&active.utterance, "onerror", &JsValue::NULL);
            drop(active);
            true
        }

        pub(crate) fn speak(&mut self, utterance: u64, text: &str, voice: &str, speed: f32) {
            self.detach_active();
            let Some(synth) = speech_synthesis() else {
                emit_event(
                    &self.events,
                    SpeechEvent::Failed {
                        utterance,
                        message: "Browser speech is not available.".to_owned(),
                    },
                );
                return;
            };
            if let Err(e) = call_method(&synth, "cancel", &js_sys::Array::new()) {
                log::debug!("read aloud: speechSynthesis.cancel failed: {e:?}");
            }
            if text.trim().is_empty() {
                emit_event(
                    &self.events,
                    SpeechEvent::Started {
                        utterance,
                        exact_words: true,
                    },
                );
                emit_event(&self.events, SpeechEvent::Finished { utterance });
                return;
            }
            let Some(ctor) = utterance_ctor() else {
                emit_event(
                    &self.events,
                    SpeechEvent::Failed {
                        utterance,
                        message: "Browser speech is not available.".to_owned(),
                    },
                );
                return;
            };
            let Ok(js_utterance) =
                js_sys::Reflect::construct(&ctor, &js_sys::Array::of1(&JsValue::from_str(text)))
            else {
                emit_event(
                    &self.events,
                    SpeechEvent::Failed {
                        utterance,
                        message: "Could not start browser speech.".to_owned(),
                    },
                );
                return;
            };

            let rate = if speed.is_finite() { speed } else { 1.0 }.clamp(0.5, 3.0);
            set_prop(&js_utterance, "rate", &JsValue::from_f64(f64::from(rate)));

            if !voice.is_empty()
                && let Some(js_voice) = raw_voices(&synth)
                    .into_iter()
                    .find(|v| get_string(v, "voiceURI") == voice || get_string(v, "name") == voice)
            {
                set_prop(&js_utterance, "voice", &js_voice);
            }

            let utf16_to_byte = build_utf16_to_byte(text);
            let text_owned = text.to_owned();
            let tx_boundary = self.events.clone();
            let onboundary = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                let kind = get_string(&ev, "name");
                if !kind.is_empty() && kind != "word" {
                    return;
                }
                let Some(char_index) = get_usize(&ev, "charIndex") else {
                    return;
                };
                let char_length = get_usize(&ev, "charLength");
                if let Some(range) =
                    utf16_word_range(&text_owned, &utf16_to_byte, char_index, char_length)
                {
                    emit_event(&tx_boundary, SpeechEvent::Word { utterance, range });
                }
            });

            let tx_end = self.events.clone();
            let onend = Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                emit_event(&tx_end, SpeechEvent::Finished { utterance });
            });

            let tx_err = self.events.clone();
            let onerror = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                let code = get_string(&ev, "error");
                if code == "canceled" || code == "interrupted" {
                    return;
                }
                let message = if code.is_empty() {
                    "Browser speech failed.".to_owned()
                } else {
                    format!("Browser speech failed: {code}")
                };
                emit_event(&tx_err, SpeechEvent::Failed { utterance, message });
            });

            set_prop(&js_utterance, "onboundary", onboundary.as_js_value());
            set_prop(&js_utterance, "onend", onend.as_js_value());
            set_prop(&js_utterance, "onerror", onerror.as_js_value());

            self.active = Some(ActiveCallbacks {
                utterance: js_utterance.clone(),
                _onboundary: onboundary,
                _onend: onend,
                _onerror: onerror,
            });

            emit_event(
                &self.events,
                SpeechEvent::Started {
                    utterance,
                    exact_words: true,
                },
            );

            if let Err(e) = call_method(&synth, "speak", &js_sys::Array::of1(&js_utterance)) {
                log::debug!("read aloud: speechSynthesis.speak failed: {e:?}");
                self.detach_active();
                emit_event(
                    &self.events,
                    SpeechEvent::Failed {
                        utterance,
                        message: "Browser speech could not start.".to_owned(),
                    },
                );
            }
        }

        pub(crate) fn pause(&mut self) {
            if let Some(synth) = speech_synthesis()
                && let Err(e) = call_method(&synth, "pause", &js_sys::Array::new())
            {
                log::debug!("read aloud: speechSynthesis.pause failed: {e:?}");
            }
        }

        pub(crate) fn resume(&mut self) {
            if let Some(synth) = speech_synthesis()
                && let Err(e) = call_method(&synth, "resume", &js_sys::Array::new())
            {
                log::debug!("read aloud: speechSynthesis.resume failed: {e:?}");
            }
        }

        pub(crate) fn stop(&mut self) {
            if self.detach_active()
                && let Some(synth) = speech_synthesis()
                && let Err(e) = call_method(&synth, "cancel", &js_sys::Array::new())
            {
                log::debug!("read aloud: speechSynthesis.cancel failed: {e:?}");
            }
        }
    }

    impl Drop for SystemSpeaker {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use runtime::{SystemSpeaker, default_voice, is_available, voices};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_word_range_maps_ascii_and_surrogate_pairs() {
        // "café 𝐱=1 ok"
        // UTF-8:  c(0) a(1) f(2) é(3..5) ' '(5) 𝐱(6..10) =(10) 1(11) ' '(12) o(13) k(14)
        // UTF-16: c(0) a(1) f(2) é(3)    ' '(4) 𝐱(5,6)   =(7)  1(8)  ' '(9)  o(10) k(11)
        let text = "caf\u{00e9} \u{1d431}=1 ok";
        let map = build_utf16_to_byte(text);

        assert_eq!(utf16_word_range(text, &map, 0, Some(4)), Some(0..5));
        assert_eq!(utf16_word_range(text, &map, 5, Some(4)), Some(6..12));
        // Without charLength (e.g. Firefox), scans until whitespace.
        assert_eq!(utf16_word_range(text, &map, 5, None), Some(6..12));
        assert_eq!(utf16_word_range(text, &map, 10, None), Some(13..15));
        // Out-of-bounds offset safely returns None.
        assert_eq!(utf16_word_range(text, &map, 99, Some(2)), None);
    }
}
