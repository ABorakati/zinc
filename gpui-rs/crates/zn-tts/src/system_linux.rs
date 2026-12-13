//! Linux system voices via Speech Dispatcher (`spd-say`) or eSpeak (`espeak-ng` / `espeak`).
//!
//! Uses only standard-library subprocess calls (zero C/FFI linking) with lazy voice discovery
//! and zero background threads when idle.

use std::collections::HashSet;

use crate::{ProviderKind, Voice};

/// Maximum number of voices kept if `spd-say -L` reports no base (`none`) variants.
const SPD_SAY_FALLBACK_LIMIT: usize = 200;

/// Split a fixed-width table row on runs of two or more spaces (or tabs) so voice names that
/// contain single spaces (such as `"English (Great Britain)"`) remain intact.
fn split_wide_columns(line: &str) -> Vec<&str> {
    let mut cols = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut end = i;
        while i < bytes.len() {
            if bytes[i] == b'\t' {
                break;
            }
            if bytes[i] == b' ' {
                if i + 1 < bytes.len() && (bytes[i + 1] == b' ' || bytes[i + 1] == b'\t') {
                    break;
                }
                i += 1;
            } else {
                i += 1;
                end = i;
            }
        }
        if end > start {
            cols.push(&line[start..end]);
        }
    }
    cols
}

/// Parse one row of `spd-say -L` output into `(name, language, variant)`.
fn split_spd_say_row(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cols = split_wide_columns(trimmed);
    match cols.as_slice() {
        [name, lang, variant, ..] => Some((*name, *lang, *variant)),
        [name, lang] => {
            // Very long variant names can overflow `spd-say`'s fixed-width column into the
            // language column (`Afrikaans+LongVariant  afLongVariant`). Treat `+variant`
            // names as variants so they do not pollute the base-voice list.
            if let Some((_, suffix)) = name.split_once('+') {
                Some((*name, *lang, suffix))
            } else {
                Some((*name, *lang, ""))
            }
        }
        [_] => {
            // Fallback for single-space-separated rows: peel VARIANT then LANGUAGE from the right.
            let (rest, variant) = trimmed.rsplit_once(char::is_whitespace)?;
            let (name, lang) = rest.trim_end().rsplit_once(char::is_whitespace)?;
            Some((name.trim(), lang.trim(), variant.trim()))
        }
        [] => None,
    }
}

/// Parse `spd-say -L` output (`NAME  LANGUAGE  VARIANT`), keeping base voices (`VARIANT == "none"`
/// or empty) so ~14,800 eSpeak variants do not flood the voice picker. Falls back to the first
/// 200 voices if no base voices match.
pub(crate) fn parse_spd_say_voices(output: &str) -> Vec<Voice> {
    let mut base = Vec::new();
    let mut base_seen = HashSet::new();
    let mut fallback = Vec::new();
    let mut fallback_seen = HashSet::new();

    for line in output.lines() {
        let Some((name, lang, variant)) = split_spd_say_row(line) else {
            continue;
        };
        if name.is_empty()
            || (name.eq_ignore_ascii_case("name") && lang.eq_ignore_ascii_case("language"))
        {
            continue;
        }
        let is_base = variant.is_empty() || variant.eq_ignore_ascii_case("none");
        if is_base {
            if base_seen.insert(name) {
                base.push(Voice::new(
                    ProviderKind::System,
                    name,
                    name,
                    lang,
                    "Speech Dispatcher",
                ));
            }
        } else if fallback.len() < SPD_SAY_FALLBACK_LIMIT && fallback_seen.insert(name) {
            fallback.push(Voice::new(
                ProviderKind::System,
                name,
                name,
                lang,
                "Speech Dispatcher",
            ));
        }
    }

    if !base.is_empty() { base } else { fallback }
}

/// Parse `espeak-ng --voices` / `espeak --voices` output (`Pty Language Age/Gender VoiceName File`).
pub(crate) fn parse_espeak_voices(output: &str) -> Vec<Voice> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for line in output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 || parts[0].eq_ignore_ascii_case("pty") {
            continue;
        }
        let lang = parts[1];
        let raw_name = parts[3];
        let id = parts.get(4).copied().unwrap_or(raw_name);
        if id.is_empty() || !seen.insert(id) {
            continue;
        }
        let display_name = raw_name.replace('_', " ");
        out.push(Voice::new(
            ProviderKind::System,
            id,
            &display_name,
            lang,
            "eSpeak",
        ));
    }

    out
}

/// Map a speed multiplier (`1.0` = normal) to `spd-say -r` percentage (`-80..=100`).
pub(crate) fn spd_say_rate(speed: f32) -> i32 {
    let speed = if speed.is_finite() { speed } else { 1.0 };
    ((speed - 1.0) * 100.0).round().clamp(-80.0, 100.0) as i32
}

/// Map a speed multiplier (`1.0` = normal) to `espeak-ng -s` words per minute (`80..=450`).
pub(crate) fn espeak_wpm(speed: f32) -> u32 {
    let speed = if speed.is_finite() { speed } else { 1.0 };
    (165.0 * speed).round().clamp(80.0, 450.0) as u32
}

#[cfg(target_os = "linux")]
mod runtime {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use super::{espeak_wpm, parse_espeak_voices, parse_spd_say_voices, spd_say_rate};
    use crate::{SpeechEvent, Voice};

    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Backend {
        SpdSay,
        EspeakNg,
        Espeak,
    }

    impl Backend {
        fn binary(self) -> &'static str {
            match self {
                Self::SpdSay => "spd-say",
                Self::EspeakNg => "espeak-ng",
                Self::Espeak => "espeak",
            }
        }
    }

    fn is_executable_on_path(binary: &str) -> bool {
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary);
            if let Ok(meta) = std::fs::metadata(&candidate)
                && meta.is_file()
                && (meta.permissions().mode() & 0o111 != 0)
            {
                return true;
            }
        }
        false
    }

    fn detect_backend() -> Option<Backend> {
        static BACKEND: OnceLock<Option<Backend>> = OnceLock::new();
        *BACKEND.get_or_init(|| {
            if is_executable_on_path("spd-say") {
                Some(Backend::SpdSay)
            } else if is_executable_on_path("espeak-ng") {
                Some(Backend::EspeakNg)
            } else if is_executable_on_path("espeak") {
                Some(Backend::Espeak)
            } else {
                None
            }
        })
    }

    pub(crate) fn is_available() -> bool {
        detect_backend().is_some()
    }

    fn query_voices() -> Vec<Voice> {
        let Some(backend) = detect_backend() else {
            return Vec::new();
        };
        let args: &[&str] = match backend {
            Backend::SpdSay => &["-L"],
            Backend::EspeakNg | Backend::Espeak => &["--voices"],
        };
        let output = match Command::new(backend.binary())
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => out,
            Ok(out) => {
                log::debug!(
                    "read aloud: {} exited with status {:?}",
                    backend.binary(),
                    out.status.code()
                );
                return Vec::new();
            }
            Err(e) => {
                log::debug!("read aloud: could not run {}: {e}", backend.binary());
                return Vec::new();
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        match backend {
            Backend::SpdSay => parse_spd_say_voices(&stdout),
            Backend::EspeakNg | Backend::Espeak => parse_espeak_voices(&stdout),
        }
    }

    pub(crate) fn voices() -> Vec<Voice> {
        static VOICES: OnceLock<Vec<Voice>> = OnceLock::new();
        VOICES.get_or_init(query_voices).clone()
    }

    pub(crate) fn default_voice() -> Option<Voice> {
        let all = voices();
        for wanted in ["en-us", "en-gb", "en"] {
            if let Some(v) = all.iter().find(|v| v.language.eq_ignore_ascii_case(wanted)) {
                return Some(v.clone());
            }
        }
        if let Some(v) = all.iter().find(|v| {
            let lower = v.language.to_ascii_lowercase();
            lower.starts_with("en-") || lower.starts_with("en_")
        }) {
            return Some(v.clone());
        }
        all.into_iter().next()
    }

    #[derive(Clone)]
    struct UtteranceRequest {
        utterance: u64,
        text: String,
        voice: String,
        speed: f32,
    }

    pub(crate) struct SystemSpeaker {
        events: Sender<SpeechEvent>,
        generation: Arc<AtomicU64>,
        active: Arc<Mutex<Option<Child>>>,
        current: Option<UtteranceRequest>,
        paused: Option<UtteranceRequest>,
    }

    impl SystemSpeaker {
        pub(crate) fn new(events: Sender<SpeechEvent>) -> Self {
            Self {
                events,
                generation: Arc::new(AtomicU64::new(0)),
                active: Arc::new(Mutex::new(None)),
                current: None,
                paused: None,
            }
        }

        fn emit(&self, event: SpeechEvent) {
            emit_event(&self.events, event);
        }

        /// Stop any running child process and bump the cancellation generation.
        /// Returns `true` if a child process was actively running.
        fn cancel_active_child(&self) -> bool {
            self.generation.fetch_add(1, Ordering::SeqCst);
            let taken = {
                let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
                guard.take()
            };
            let was_active = if let Some(mut child) = taken {
                if let Err(e) = child.kill() {
                    log::debug!("read aloud: could not kill speech process: {e}");
                }
                if let Err(e) = child.wait() {
                    log::debug!("read aloud: wait after kill failed: {e}");
                }
                true
            } else {
                false
            };
            if was_active
                && detect_backend() == Some(Backend::SpdSay)
                && let Err(e) = Command::new("spd-say")
                    .arg("-C")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
            {
                log::debug!("read aloud: spd-say -C failed: {e}");
            }
            was_active
        }

        pub(crate) fn speak(&mut self, utterance: u64, text: &str, voice: &str, speed: f32) {
            self.stop();
            if text.trim().is_empty() {
                self.emit(SpeechEvent::Started {
                    utterance,
                    exact_words: false,
                });
                self.emit(SpeechEvent::Finished { utterance });
                return;
            }
            let Some(backend) = detect_backend() else {
                self.emit(SpeechEvent::Failed {
                    utterance,
                    message: "No Linux system speech tool (spd-say or espeak-ng) was found."
                        .to_owned(),
                });
                return;
            };

            let mut cmd = Command::new(backend.binary());
            match backend {
                Backend::SpdSay => {
                    cmd.arg("--wait")
                        .arg("-r")
                        .arg(spd_say_rate(speed).to_string());
                    if !voice.is_empty() {
                        cmd.arg("-y").arg(voice);
                    }
                    cmd.arg("--").arg(text);
                }
                Backend::EspeakNg | Backend::Espeak => {
                    cmd.arg("-s").arg(espeak_wpm(speed).to_string());
                    if !voice.is_empty() {
                        cmd.arg("-v").arg(voice);
                    }
                    cmd.arg("--").arg(text);
                }
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());

            let child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    self.emit(SpeechEvent::Failed {
                        utterance,
                        message: format!("Could not start {}: {e}", backend.binary()),
                    });
                    return;
                }
            };

            let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            {
                let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(child);
            }
            self.current = Some(UtteranceRequest {
                utterance,
                text: text.to_owned(),
                voice: voice.to_owned(),
                speed,
            });
            self.emit(SpeechEvent::Started {
                utterance,
                exact_words: false,
            });

            let events = self.events.clone();
            let generation = Arc::clone(&self.generation);
            let active = Arc::clone(&self.active);
            let bin_name = backend.binary();
            let spawned = std::thread::Builder::new()
                .name("zinc-tts-linux".into())
                .spawn(move || {
                    wait_for_child(my_gen, utterance, bin_name, &generation, &active, &events);
                });
            if let Err(e) = spawned {
                log::error!("read aloud: could not start Linux TTS watcher thread: {e}");
                self.cancel_active_child();
                self.current = None;
                self.emit(SpeechEvent::Failed {
                    utterance,
                    message: format!("Could not monitor speech playback: {e}"),
                });
            }
        }

        pub(crate) fn pause(&mut self) {
            if self.cancel_active_child() {
                self.paused = self.current.take();
            }
        }

        pub(crate) fn resume(&mut self) {
            if let Some(req) = self.paused.take() {
                self.speak(req.utterance, &req.text, &req.voice, req.speed);
            }
        }

        pub(crate) fn stop(&mut self) {
            self.current = None;
            self.paused = None;
            self.cancel_active_child();
        }
    }

    impl Drop for SystemSpeaker {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn emit_event(events: &Sender<SpeechEvent>, event: SpeechEvent) {
        if events.send(event).is_err() {
            log::debug!("read aloud: no one is listening for events");
        }
    }

    fn wait_for_child(
        my_gen: u64,
        utterance: u64,
        bin_name: &'static str,
        generation: &AtomicU64,
        active: &Mutex<Option<Child>>,
        events: &Sender<SpeechEvent>,
    ) {
        loop {
            if generation.load(Ordering::SeqCst) != my_gen {
                return;
            }
            let outcome = {
                let mut guard = active.lock().unwrap_or_else(|e| e.into_inner());
                let Some(child) = guard.as_mut() else {
                    return;
                };
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let finished = guard.take();
                        let stderr = finished.and_then(read_stderr_snippet);
                        Some(Ok((status, stderr)))
                    }
                    Ok(None) => None,
                    Err(e) => {
                        guard.take();
                        Some(Err(e))
                    }
                }
            };
            match outcome {
                None => std::thread::sleep(POLL_INTERVAL),
                Some(Ok((status, stderr))) => {
                    if generation.load(Ordering::SeqCst) != my_gen {
                        return;
                    }
                    if status.success() {
                        emit_event(events, SpeechEvent::Finished { utterance });
                    } else {
                        let detail = stderr
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("{bin_name} exited with {status}"));
                        emit_event(
                            events,
                            SpeechEvent::Failed {
                                utterance,
                                message: detail,
                            },
                        );
                    }
                    return;
                }
                Some(Err(e)) => {
                    if generation.load(Ordering::SeqCst) == my_gen {
                        emit_event(
                            events,
                            SpeechEvent::Failed {
                                utterance,
                                message: format!("Speech process failed: {e}"),
                            },
                        );
                    }
                    return;
                }
            }
        }
    }

    fn read_stderr_snippet(mut child: Child) -> Option<String> {
        let mut stderr = child.stderr.take()?;
        let mut buf = String::new();
        if stderr.read_to_string(&mut buf).is_ok() {
            let trimmed = buf.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.chars().take(240).collect());
            }
        }
        None
    }
}

#[cfg(target_os = "linux")]
pub(crate) use runtime::{SystemSpeaker, default_voice, is_available, voices};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_spd_say_voices_filters_variants_to_base_voices() {
        let sample = "\
                     NAME                 LANGUAGE                  VARIANT
                Afrikaans                       af                     none
           Afrikaans+Adam                       af                     Adam
  English (Great Britain)                    en-GB                     none
English (Great Britain)+Alex                 en-GB                     Alex
        English (America)                    en-US                     none
Afrikaans+Half-LifeAnnouncementSystem                       afHalf-LifeAnnouncementSystem
          French (France)                       fr-FR
";
        let voices = parse_spd_say_voices(sample);
        assert_eq!(voices.len(), 4);
        assert_eq!(voices[0].id, "system:Afrikaans");
        assert_eq!(voices[0].language, "af");
        assert_eq!(voices[0].detail, "Speech Dispatcher");
        assert_eq!(voices[1].id, "system:English (Great Britain)");
        assert_eq!(voices[1].name, "English (Great Britain)");
        assert_eq!(voices[1].language, "en-GB");
        assert_eq!(voices[2].id, "system:English (America)");
        assert_eq!(voices[2].language, "en-US");
        assert_eq!(voices[3].id, "system:French (France)");
        assert_eq!(voices[3].language, "fr-FR");
    }

    #[test]
    fn parse_spd_say_voices_falls_back_when_no_base_voices_match() {
        let mut sample = String::from("NAME   LANGUAGE   VARIANT\n");
        for i in 0..250 {
            sample.push_str(&format!("Voice{i}   en-US   v{i}\n"));
        }
        let voices = parse_spd_say_voices(&sample);
        assert_eq!(voices.len(), SPD_SAY_FALLBACK_LIMIT);
        assert_eq!(voices[0].id, "system:Voice0");
        assert_eq!(voices[199].id, "system:Voice199");
    }

    #[test]
    fn parse_espeak_voices_reads_table() {
        let sample = "\
Pty Language       Age/Gender VoiceName          File                 Other Languages
 5  af              --/M      Afrikaans          gmw/af
 5  en-gb           --/M      English_(Great_Britain) gmw/en          (en 2)
 2  en-us           --/M      English_(America)  gmw/en-US            (en 3)
";
        let voices = parse_espeak_voices(sample);
        assert_eq!(voices.len(), 3);
        assert_eq!(voices[0].id, "system:gmw/af");
        assert_eq!(voices[0].name, "Afrikaans");
        assert_eq!(voices[0].language, "af");
        assert_eq!(voices[0].detail, "eSpeak");
        assert_eq!(voices[1].id, "system:gmw/en");
        assert_eq!(voices[1].name, "English (Great Britain)");
        assert_eq!(voices[1].language, "en-gb");
        assert_eq!(voices[2].id, "system:gmw/en-US");
        assert_eq!(voices[2].name, "English (America)");
    }

    #[test]
    fn linux_rate_helpers_scale_and_clamp() {
        assert_eq!(spd_say_rate(1.0), 0);
        assert_eq!(spd_say_rate(1.5), 50);
        assert_eq!(spd_say_rate(3.0), 100);
        assert_eq!(spd_say_rate(0.1), -80);
        assert_eq!(spd_say_rate(f32::NAN), 0);

        assert_eq!(espeak_wpm(1.0), 165);
        assert_eq!(espeak_wpm(2.0), 330);
        assert_eq!(espeak_wpm(4.0), 450);
        assert_eq!(espeak_wpm(0.2), 80);
        assert_eq!(espeak_wpm(f32::INFINITY), 165);
    }
}
