//! Voices for Zinc's Read Aloud.
//!
//! A [`Speaker`] reads one sentence at a time with a voice from one of these providers:
//!
//! | Provider | What it needs | Word timing |
//! | --- | --- | --- |
//! | System voices (macOS, Windows, Linux, browser) | nothing (Linux: `spd-say` or `espeak-ng`) | reported on macOS & browser; sentence on Windows & Linux |
//! | OpenAI | an API key | estimated |
//! | Azure Speech | a key and a region | estimated |
//! | Speechify | an API key | reported by the service |
//! | Kokoro | a Kokoro-FastAPI server on this computer or the network | estimated |
//! | OpenAI-compatible | the address of any server that speaks OpenAI's speech API (LM Studio, Chatterbox, a local model, a proxy), and a key if it wants one | estimated |
//!
//! Online and server voices are fetched over HTTP, decoded and played in-process (`rodio`),
//! so they work the same on Windows, macOS and Linux. Events (a sentence starts, a word is
//! reached, a sentence ends, something failed) are collected with [`Speaker::poll`].

use std::ops::Range;

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
mod apple;
#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
mod system_linux;
#[cfg(any(target_arch = "wasm32", test))]
mod system_web;
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
mod system_windows;

#[cfg(target_os = "macos")]
use apple as system_backend;
#[cfg(target_os = "linux")]
use system_linux as system_backend;
#[cfg(target_arch = "wasm32")]
use system_web as system_backend;
#[cfg(target_os = "windows")]
use system_windows as system_backend;
#[cfg(not(target_arch = "wasm32"))]
pub mod keys;
#[cfg(not(target_arch = "wasm32"))]
mod player;

mod timing;
pub use timing::{estimate_word_times, find_pauses, fit_word_times, Pauses};
#[cfg(not(target_arch = "wasm32"))]
pub mod providers;

/// Where voices come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    System,
    OpenAi,
    Azure,
    Speechify,
    Kokoro,
    Compatible,
}

impl ProviderKind {
    /// Every provider, in the order Settings lists them.
    pub const ALL: [ProviderKind; 6] = [
        Self::System,
        Self::OpenAi,
        Self::Azure,
        Self::Speechify,
        Self::Kokoro,
        Self::Compatible,
    ];

    /// The online and server providers, which have settings of their own.
    pub const CONFIGURABLE: [ProviderKind; 5] = [
        Self::OpenAi,
        Self::Azure,
        Self::Speechify,
        Self::Kokoro,
        Self::Compatible,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::OpenAi => "openai",
            Self::Azure => "azure",
            Self::Speechify => "speechify",
            Self::Kokoro => "kokoro",
            Self::Compatible => "compatible",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    /// The name shown to people.
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System voices",
            Self::OpenAi => "OpenAI",
            Self::Azure => "Azure Speech",
            Self::Speechify => "Speechify",
            Self::Kokoro => "Kokoro",
            Self::Compatible => "OpenAI-compatible server",
        }
    }

    /// Does this provider need an API key?
    pub fn needs_key(self) -> bool {
        matches!(self, Self::OpenAi | Self::Azure | Self::Speechify)
    }

    /// Can an API key be set for this provider? A server of the user's own may ask for one.
    pub fn takes_key(self) -> bool {
        self.needs_key() || self == Self::Compatible
    }

    /// Does this provider take a server address?
    pub fn has_address(self) -> bool {
        matches!(self, Self::OpenAi | Self::Kokoro | Self::Compatible)
    }

    /// Does this provider take a model name?
    pub fn has_model(self) -> bool {
        matches!(self, Self::OpenAi | Self::Speechify | Self::Kokoro | Self::Compatible)
    }

    pub fn default_address(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Kokoro => "http://localhost:8880/v1",
            _ => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-4o-mini-tts",
            Self::Speechify => "simba-english",
            Self::Kokoro => "kokoro",
            _ => "",
        }
    }

    /// Are word positions reported by the provider (rather than estimated from the audio length)?
    pub fn reports_words(self) -> bool {
        matches!(self, Self::System | Self::Speechify)
    }
}

/// Settings of one online or server provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderSettings {
    pub enabled: bool,
    /// Server address, ending in `/v1` for OpenAI-style servers. Empty means the default.
    pub address: String,
    /// Azure region, such as `westeurope`.
    pub region: String,
    /// Model name. Empty means the default.
    pub model: String,
    /// Voices to offer when the server cannot list its own, separated by commas.
    pub voices: String,
    /// The API key, loaded from the system keychain; never written to the settings file.
    #[serde(skip)]
    pub api_key: String,
}

/// Which required configuration field is missing before a TTS provider can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingSetting {
    ApiKey,
    AzureRegion,
    ServerAddress,
}

impl MissingSetting {
    pub fn english_message(self) -> &'static str {
        match self {
            Self::ApiKey => "Add an API key.",
            Self::AzureRegion => "Add the region of your Speech resource.",
            Self::ServerAddress => "Add the server's address.",
        }
    }
}

impl ProviderSettings {
    pub fn address_or_default(&self, kind: ProviderKind) -> String {
        let a = self.address.trim().trim_end_matches('/');
        if a.is_empty() {
            kind.default_address().to_owned()
        } else {
            a.to_owned()
        }
    }

    pub fn model_or_default(&self, kind: ProviderKind) -> String {
        let m = self.model.trim();
        if m.is_empty() {
            kind.default_model().to_owned()
        } else {
            m.to_owned()
        }
    }

    /// Voices typed in Settings, in order.
    pub fn listed_voices(&self) -> Vec<String> {
        self.voices
            .split([',', '\n'])
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Structured reason why this provider cannot be used yet, so UI crates can translate it.
    pub fn missing_kind(&self, kind: ProviderKind) -> Option<MissingSetting> {
        if kind.needs_key() && self.api_key.trim().is_empty() {
            return Some(MissingSetting::ApiKey);
        }
        if kind == ProviderKind::Azure && self.region.trim().is_empty() {
            return Some(MissingSetting::AzureRegion);
        }
        if kind == ProviderKind::Compatible && self.address.trim().is_empty() {
            return Some(MissingSetting::ServerAddress);
        }
        None
    }

    /// What is missing before the provider can be used, in words for Settings.
    pub fn missing(&self, kind: ProviderKind) -> Option<&'static str> {
        self.missing_kind(kind).map(MissingSetting::english_message)
    }
}

/// Settings of every online and server provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Providers {
    pub openai: ProviderSettings,
    pub azure: ProviderSettings,
    pub speechify: ProviderSettings,
    pub kokoro: ProviderSettings,
    pub compatible: ProviderSettings,
}

impl Providers {
    pub fn get(&self, kind: ProviderKind) -> Option<&ProviderSettings> {
        Some(match kind {
            ProviderKind::System => return None,
            ProviderKind::OpenAi => &self.openai,
            ProviderKind::Azure => &self.azure,
            ProviderKind::Speechify => &self.speechify,
            ProviderKind::Kokoro => &self.kokoro,
            ProviderKind::Compatible => &self.compatible,
        })
    }

    pub fn get_mut(&mut self, kind: ProviderKind) -> Option<&mut ProviderSettings> {
        Some(match kind {
            ProviderKind::System => return None,
            ProviderKind::OpenAi => &mut self.openai,
            ProviderKind::Azure => &mut self.azure,
            ProviderKind::Speechify => &mut self.speechify,
            ProviderKind::Kokoro => &mut self.kokoro,
            ProviderKind::Compatible => &mut self.compatible,
        })
    }

    /// Providers that are switched on and have what they need.
    pub fn ready(&self) -> Vec<ProviderKind> {
        ProviderKind::CONFIGURABLE
            .into_iter()
            .filter(|k| {
                self.get(*k)
                    .is_some_and(|s| s.enabled && s.missing(*k).is_none())
            })
            .collect()
    }
}

/// A voice, from any provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Voice {
    /// `provider:voice`, as stored in settings (`system:com.apple.voice.premium.en-GB.Malcolm`,
    /// `azure:en-US-AvaMultilingualNeural`).
    pub id: String,
    pub provider: ProviderKind,
    pub name: String,
    /// Language tag such as `en-GB`, or empty when the provider does not say.
    pub language: String,
    /// Quality or other detail ("Premium", "Neural").
    pub detail: String,
}

impl Voice {
    pub fn new(provider: ProviderKind, voice: &str, name: &str, language: &str, detail: &str) -> Self {
        Self {
            id: format!("{}:{voice}", provider.id()),
            provider,
            name: name.to_owned(),
            language: language.to_owned(),
            detail: detail.to_owned(),
        }
    }

    /// The provider's own name for the voice (the part of the id after the provider).
    pub fn provider_voice(&self) -> &str {
        split_voice_id(&self.id).map(|(_, v)| v).unwrap_or("")
    }
}

/// Split `provider:voice` into its parts.
pub fn split_voice_id(id: &str) -> Option<(ProviderKind, &str)> {
    let (p, v) = id.split_once(':')?;
    Some((ProviderKind::from_id(p)?, v))
}

/// Something that happened while speaking. `utterance` is the number given to [`Speaker::speak`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechEvent {
    /// The voice started. `exact_words` says whether the word events that follow come from
    /// the voice itself (system voices, Speechify) or are estimated from the audio's length.
    Started { utterance: u64, exact_words: bool },
    /// The voice reached the word at this byte range of the utterance's text.
    Word { utterance: u64, range: Range<usize> },
    Finished { utterance: u64 },
    Failed { utterance: u64, message: String },
}

/// macOS system voice rate (0 to 1, 0.5 is normal) for a speed multiplier.
pub fn system_rate(speed: f32) -> f32 {
    (0.5 + 0.25 * speed.clamp(0.25, 4.0).log2()).clamp(0.05, 1.0)
}

/// Reads sentences aloud with any provider's voices.
pub struct Speaker {
    events: std::sync::mpsc::Receiver<SpeechEvent>,
    sender: std::sync::mpsc::Sender<SpeechEvent>,
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_arch = "wasm32"
    ))]
    system: Option<system_backend::SystemSpeaker>,
    #[cfg(not(target_arch = "wasm32"))]
    player: Option<player::Player>,
    active: Option<ProviderKind>,
}

impl Default for Speaker {
    fn default() -> Self {
        Self::new()
    }
}

impl Speaker {
    pub fn new() -> Self {
        let (sender, events) = std::sync::mpsc::channel();
        Self {
            events,
            sender,
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "windows",
                target_arch = "wasm32"
            ))]
            system: None,
            #[cfg(not(target_arch = "wasm32"))]
            player: None,
            active: None,
        }
    }

    /// Whether this computer has voices of its own that Zinc can use.
    pub fn has_system_voices() -> bool {
        #[cfg(target_os = "macos")]
        {
            true
        }
        #[cfg(target_os = "linux")]
        {
            system_linux::is_available()
        }
        #[cfg(target_os = "windows")]
        {
            system_windows::is_available()
        }
        #[cfg(target_arch = "wasm32")]
        {
            system_web::is_available()
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        )))]
        {
            false
        }
    }

    /// The computer's own voices (empty where none are installed or supported).
    pub fn system_voices() -> Vec<Voice> {
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        ))]
        {
            system_backend::voices()
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        )))]
        {
            Vec::new()
        }
    }

    /// The system voice for the person's language, if there is one.
    pub fn default_system_voice() -> Option<Voice> {
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        ))]
        {
            system_backend::default_voice()
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        )))]
        {
            None
        }
    }

    /// Start reading `text` with `voice_id` at `speed` (1.0 is normal), stopping anything
    /// still playing. Progress arrives as events tagged with `utterance`.
    pub fn speak(
        &mut self,
        utterance: u64,
        text: &str,
        voice_id: &str,
        speed: f32,
        providers: &Providers,
    ) -> anyhow::Result<()> {
        let Some((kind, voice)) = split_voice_id(voice_id) else {
            anyhow::bail!("Choose a voice first.");
        };
        if self.active.is_some_and(|a| a != kind) {
            self.stop();
        }
        self.active = Some(kind);
        match kind {
            ProviderKind::System => {
                #[cfg(any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "windows",
                    target_arch = "wasm32"
                ))]
                {
                    if !Self::has_system_voices() {
                        anyhow::bail!("System voices are not available on this computer.");
                    }
                    let sender = self.sender.clone();
                    let system = self
                        .system
                        .get_or_insert_with(|| system_backend::SystemSpeaker::new(sender));
                    system.speak(utterance, text, voice, speed);
                    Ok(())
                }
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "windows",
                    target_arch = "wasm32"
                )))]
                {
                    let _ = (utterance, text, voice, speed);
                    anyhow::bail!("System voices are not available on this computer yet.")
                }
            }
            _ => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let Some(settings) = providers.get(kind) else {
                        anyhow::bail!("Unknown provider.");
                    };
                    if let Some(missing) = settings.missing(kind) {
                        anyhow::bail!("{} is not set up: {missing}", kind.label());
                    }
                    let sender = self.sender.clone();
                    let player = self.player.get_or_insert_with(|| player::Player::start(sender));
                    player.speak(utterance, text, kind, voice, speed, settings);
                    Ok(())
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = (utterance, text, voice, speed, providers);
                    anyhow::bail!("Online and server voices are not available in the browser yet.")
                }
            }
        }
    }

    /// Fetch the audio for a sentence that comes next, so it starts without a wait.
    /// Does nothing for system voices, which start at once.
    pub fn prepare(&mut self, text: &str, voice_id: &str, speed: f32, providers: &Providers) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some((kind, voice)) = split_voice_id(voice_id) else {
                return;
            };
            if kind == ProviderKind::System {
                return;
            }
            let Some(settings) = providers.get(kind).filter(|s| s.missing(kind).is_none()) else {
                return;
            };
            let sender = self.sender.clone();
            let player = self.player.get_or_insert_with(|| player::Player::start(sender));
            player.prepare(text, kind, voice, speed, settings);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (text, voice_id, speed, providers);
        }
    }

    pub fn pause(&mut self) {
        match self.active {
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "windows",
                target_arch = "wasm32"
            ))]
            Some(ProviderKind::System) => {
                if let Some(s) = self.system.as_mut() {
                    s.pause();
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(_) => {
                if let Some(p) = &self.player {
                    p.pause();
                }
            }
            _ => {}
        }
    }

    pub fn resume(&mut self) {
        match self.active {
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "windows",
                target_arch = "wasm32"
            ))]
            Some(ProviderKind::System) => {
                if let Some(s) = self.system.as_mut() {
                    s.resume();
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(_) => {
                if let Some(p) = &self.player {
                    p.resume();
                }
            }
            _ => {}
        }
    }

    /// Stop at once. No `Finished` event follows for the stopped sentence.
    pub fn stop(&mut self) {
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        ))]
        if let Some(s) = self.system.as_mut() {
            s.stop();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(p) = &self.player {
            p.stop();
        }
        self.active = None;
    }

    /// Volume from 0 to 1, for voices played by Zinc (system voices follow the system volume).
    pub fn set_volume(&mut self, volume: f32) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(p) = &self.player {
            p.set_volume(volume);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = volume;
    }

    /// Events since the last call.
    pub fn poll(&self) -> Vec<SpeechEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn word_times_cover_every_word_in_order() {
        let t = estimate_word_times("Hello there, world.", Duration::from_secs(3));
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].0, Duration::ZERO);
        assert_eq!(t[0].1, 0..5);
        assert_eq!(t[2].1, 13..19);
        assert!(t[1].0 < t[2].0 && t[2].0 < Duration::from_secs(3));
        assert!(estimate_word_times("", Duration::from_secs(1)).is_empty());
    }

    #[test]
    fn system_rate_follows_speed() {
        assert!((system_rate(1.0) - 0.5).abs() < 1e-6);
        assert!(system_rate(2.0) > system_rate(1.0));
        assert!(system_rate(0.5) < system_rate(1.0));
        assert!(system_rate(8.0) <= 1.0);
    }

    #[test]
    fn voice_ids_round_trip() {
        let v = Voice::new(ProviderKind::Azure, "en-US-AvaNeural", "Ava", "en-US", "Neural");
        assert_eq!(v.id, "azure:en-US-AvaNeural");
        assert_eq!(v.provider_voice(), "en-US-AvaNeural");
        assert_eq!(split_voice_id("system:com.apple.x:y"), Some((ProviderKind::System, "com.apple.x:y")));
        assert_eq!(split_voice_id("nope:x"), None);
    }

    #[test]
    fn providers_report_what_is_missing() {
        let mut p = Providers::default();
        assert!(p.ready().is_empty());
        p.kokoro.enabled = true;
        assert_eq!(p.ready(), vec![ProviderKind::Kokoro]);
        p.azure.enabled = true;
        p.azure.api_key = "k".into();
        assert_eq!(p.azure.missing(ProviderKind::Azure), Some("Add the region of your Speech resource."));
        p.azure.region = "westeurope".into();
        assert_eq!(p.ready(), vec![ProviderKind::Azure, ProviderKind::Kokoro]);
        // Keys never reach the settings file.
        let json = serde_json::to_string(&p).unwrap_or_default();
        assert!(!json.contains("\"k\""));
        assert_eq!(p.kokoro.address_or_default(ProviderKind::Kokoro), "http://localhost:8880/v1");
    }
}
