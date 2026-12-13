//! Windows system voices via built-in PowerShell and `System.Speech.Synthesis.SpeechSynthesizer`.
//!
//! Launches PowerShell with `CREATE_NO_WINDOW` so no console window ever flashes, passes all
//! untrusted text strictly through environment variables (`ZN_TTS_TEXT`, `ZN_TTS_VOICE`,
//! `ZN_TTS_RATE`), caches voice discovery lazily, and keeps zero background threads when idle.

use std::collections::HashSet;

use crate::{ProviderKind, Voice};

/// Parse tab-separated `Name\tCulture` lines emitted by Windows SAPI voice discovery.
pub(crate) fn parse_sapi_voices(output: &str) -> Vec<Voice> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let Some((raw_name, raw_lang)) = line.split_once('\t') else {
            continue;
        };
        let name = raw_name.trim();
        let lang = raw_lang.trim();
        if name.is_empty() || !seen.insert(name) {
            continue;
        }
        out.push(Voice::new(
            ProviderKind::System,
            name,
            name,
            lang,
            "Windows",
        ));
    }

    out
}

/// Map a speed multiplier (`0.5..=3.0`, `1.0` = normal) to SAPI `SpeechSynthesizer.Rate`
/// (`-10..=10`).
pub(crate) fn sapi_rate(speed: f32) -> i32 {
    let speed = if speed.is_finite() { speed } else { 1.0 };
    ((speed - 1.0) * 6.0).round().clamp(-10.0, 10.0) as i32
}

#[cfg(target_os = "windows")]
mod runtime {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use super::{parse_sapi_voices, sapi_rate};
    use crate::{SpeechEvent, Voice};

    /// Win32 process creation flag that suppresses the console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    const LIST_VOICES_SCRIPT: &str = "\
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
Add-Type -AssemblyName System.Speech; \
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
try { \
  foreach ($v in $s.GetInstalledVoices()) { \
    if ($v.Enabled) { \
      [Console]::WriteLine($v.VoiceInfo.Name + [string][char]9 + $v.VoiceInfo.Culture.Name) \
    } \
  } \
} finally { $s.Dispose() }";

    const SPEAK_SCRIPT: &str = "\
Add-Type -AssemblyName System.Speech; \
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
try { \
  $v = $env:ZN_TTS_VOICE; \
  if ($v) { try { $s.SelectVoice($v) } catch {} }; \
  $r = 0; \
  if ([int]::TryParse($env:ZN_TTS_RATE, [ref]$r)) { $s.Rate = $r }; \
  $s.Speak($env:ZN_TTS_TEXT) \
} finally { $s.Dispose() }";

    fn find_powershell() -> Option<PathBuf> {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("powershell.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        if let Some(sys_root) = std::env::var_os("SystemRoot") {
            let fallback = PathBuf::from(sys_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            if fallback.is_file() {
                return Some(fallback);
            }
        }
        None
    }

    fn powershell_path() -> Option<&'static PathBuf> {
        static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
        PATH.get_or_init(find_powershell).as_ref()
    }

    pub(crate) fn is_available() -> bool {
        powershell_path().is_some()
    }

    fn query_voices() -> Vec<Voice> {
        let Some(ps) = powershell_path() else {
            return Vec::new();
        };
        let output = match Command::new(ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                LIST_VOICES_SCRIPT,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => out,
            Ok(out) => {
                log::debug!(
                    "read aloud: Windows voice query exited with status {:?}",
                    out.status.code()
                );
                return Vec::new();
            }
            Err(e) => {
                log::debug!("read aloud: could not query Windows voices: {e}");
                return Vec::new();
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_sapi_voices(&stdout)
    }

    pub(crate) fn voices() -> Vec<Voice> {
        static VOICES: OnceLock<Vec<Voice>> = OnceLock::new();
        VOICES.get_or_init(query_voices).clone()
    }

    pub(crate) fn default_voice() -> Option<Voice> {
        voices().into_iter().next()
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

        fn cancel_active_child(&self) -> bool {
            self.generation.fetch_add(1, Ordering::SeqCst);
            let taken = {
                let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
                guard.take()
            };
            if let Some(mut child) = taken {
                if let Err(e) = child.kill() {
                    log::debug!("read aloud: could not stop Windows speech process: {e}");
                }
                if let Err(e) = child.wait() {
                    log::debug!("read aloud: wait after kill failed: {e}");
                }
                true
            } else {
                false
            }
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
            let Some(ps) = powershell_path() else {
                self.emit(SpeechEvent::Failed {
                    utterance,
                    message: "Windows PowerShell is not available for system voices.".to_owned(),
                });
                return;
            };

            let child = match Command::new(ps)
                .args(["-NoProfile", "-NonInteractive", "-Command", SPEAK_SCRIPT])
                .env("ZN_TTS_TEXT", text)
                .env("ZN_TTS_VOICE", voice)
                .env("ZN_TTS_RATE", sapi_rate(speed).to_string())
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(e) => {
                    self.emit(SpeechEvent::Failed {
                        utterance,
                        message: format!("Could not start Windows speech: {e}"),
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
            let spawned = std::thread::Builder::new()
                .name("zinc-tts-windows".into())
                .spawn(move || {
                    wait_for_child(my_gen, utterance, &generation, &active, &events);
                });
            if let Err(e) = spawned {
                log::error!("read aloud: could not start Windows TTS watcher thread: {e}");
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
                            .unwrap_or_else(|| format!("Windows speech exited with {status}"));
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
                                message: format!("Windows speech failed: {e}"),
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

#[cfg(target_os = "windows")]
pub(crate) use runtime::{SystemSpeaker, default_voice, is_available, voices};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_windows_sapi_voices() {
        let sample = "\
Microsoft David Desktop\ten-US\r\n\
Microsoft Zira Desktop\ten-US\n\
Microsoft Hazel Desktop\ten-GB\n\
\n\
Malformed line without tab\n\
\ten-US\n\
Microsoft David Desktop\ten-US\n";
        let voices = parse_sapi_voices(sample);
        assert_eq!(voices.len(), 3);
        assert_eq!(voices[0].id, "system:Microsoft David Desktop");
        assert_eq!(voices[0].name, "Microsoft David Desktop");
        assert_eq!(voices[0].language, "en-US");
        assert_eq!(voices[0].detail, "Windows");
        assert_eq!(voices[1].id, "system:Microsoft Zira Desktop");
        assert_eq!(voices[1].language, "en-US");
        assert_eq!(voices[2].id, "system:Microsoft Hazel Desktop");
        assert_eq!(voices[2].language, "en-GB");
    }

    #[test]
    fn windows_sapi_rate_scales_and_clamps() {
        assert_eq!(sapi_rate(1.0), 0);
        assert_eq!(sapi_rate(0.5), -3);
        assert_eq!(sapi_rate(1.5), 3);
        assert_eq!(sapi_rate(2.0), 6);
        assert_eq!(sapi_rate(3.0), 10);
        assert_eq!(sapi_rate(0.0), -6);
        assert_eq!(sapi_rate(f32::NAN), 0);
    }
}
