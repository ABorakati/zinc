//! Read Aloud: its preferences (Settings > Read Aloud), the list of voices, and the one
//! speaker every reader tab shares.
//!
//! Everything in [`ReadAloudPrefs`] is saved with the other preferences, except API keys: those
//! live in the system keychain (a file only the current user can read on Linux) and are loaded
//! into [`ReadAloudPrefs::providers`] when Read Aloud is first used (the reader's bar opens or
//! Settings › Read Aloud is shown), never when the app starts.

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{App, Context, EntityId, Global};
use serde::{Deserialize, Serialize};
pub use zn_speech::{MathReading, Replacement, SpeechOptions};
pub use zn_tts::{
    MissingSetting, ProviderKind, ProviderSettings, Providers, SpeechEvent, Speaker, Voice,
    split_voice_id,
};

use crate::AppState;

/// The slowest and fastest reading speeds offered.
pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 3.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadAloudPrefs {
    /// The voice to read with, as `provider:voice`. Empty means the computer's default voice.
    pub voice: String,
    /// 1.0 is normal speed.
    pub speed: f32,
    /// 0 to 1, for voices Zinc plays itself.
    pub volume: f32,
    /// Shade the sentence being read.
    pub highlight_sentence: bool,
    /// Mark the word being read (the line, for voices whose word times are guessed).
    pub highlight_word: bool,
    /// Autoscroll: scroll so the line being read stays in view.
    pub follow: bool,
    pub math: MathReading,
    pub chemistry: bool,
    pub skip_citations: bool,
    pub skip_references: bool,
    pub shorten_links: bool,
    pub replacements: Vec<Replacement>,
    pub providers: Providers,
}

impl Default for ReadAloudPrefs {
    fn default() -> Self {
        let options = SpeechOptions::default();
        Self {
            voice: String::new(),
            speed: 1.0,
            volume: 1.0,
            highlight_sentence: true,
            highlight_word: true,
            follow: true,
            math: options.math,
            chemistry: options.chemistry,
            skip_citations: options.skip_citations,
            skip_references: options.skip_references,
            shorten_links: options.shorten_links,
            replacements: Vec::new(),
            providers: Providers::default(),
        }
    }
}

impl ReadAloudPrefs {
    /// What changes the spoken text.
    pub fn speech_options(&self) -> SpeechOptions {
        SpeechOptions {
            math: self.math,
            chemistry: self.chemistry,
            skip_citations: self.skip_citations,
            skip_references: self.skip_references,
            shorten_links: self.shorten_links,
            replacements: self.replacements.clone(),
        }
    }

    /// Keep values from a hand-edited or older preferences file in range.
    pub fn sanitized(mut self) -> Self {
        if !self.speed.is_finite() {
            self.speed = 1.0;
        }
        self.speed = self.speed.clamp(MIN_SPEED, MAX_SPEED);
        if !self.volume.is_finite() {
            self.volume = 1.0;
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        self
    }

    /// Load the API keys of providers that are switched on (others are loaded when Settings
    /// asks). Called when the voices are gathered, that is when Read Aloud is used, so starting
    /// the app never reads the keychain.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_keys(&mut self) {
        let dir = zn_ui_theme::platform::app_config_dir();
        self.load_keys_from(|kind| zn_tts::keys::load(kind, Some(&dir)));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn load_keys_from(&mut self, saved: impl Fn(ProviderKind) -> Option<String>) {
        for kind in ProviderKind::CONFIGURABLE {
            if !kind.takes_key() {
                continue;
            }
            if let Some(p) = self.providers.get_mut(kind)
                && p.enabled
                && p.api_key.is_empty()
            {
                p.api_key = saved(kind).unwrap_or_default();
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn load_keys(&mut self) {}
}

impl AppState {
    /// Change the Read Aloud settings and save them.
    pub fn update_read_aloud(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ReadAloudPrefs),
    ) {
        let before = self.read_aloud.providers.clone();
        change(&mut self.read_aloud);
        self.read_aloud = std::mem::take(&mut self.read_aloud).sanitized();
        if self.read_aloud.providers != before {
            // A provider was switched on or changed: its voices need asking for again. Other
            // changes (speed, Autoscroll) keep the list.
            self.read_aloud_voices.outdated();
        }
        self.read_aloud_seq = self.read_aloud_seq.wrapping_add(1);
        self.save_prefs_now();
        cx.notify();
    }

    /// The name of the voice Read Aloud uses when it is an online one that may cost money:
    /// OpenAI, Azure, Speechify, and a server that is not on this computer or the local
    /// network or that has a key.
    pub fn paid_read_aloud_voice(&self) -> Option<String> {
        let id = self.read_aloud_voice()?;
        let (kind, _) = split_voice_id(&id)?;
        let free = match kind {
            ProviderKind::System => true,
            ProviderKind::Kokoro | ProviderKind::Compatible => {
                self.read_aloud.providers.get(kind).is_some_and(|p| {
                    on_local_network(&p.address_or_default(kind))
                        && p.api_key.is_empty()
                        && !has_saved_key(kind)
                })
            }
            _ => false,
        };
        (!free).then(|| self.read_aloud_voice_label() + " \u{2013} " + &provider_label(kind))
    }

    /// Save a provider's API key in the keychain (an empty key removes it) and use it now.
    pub fn set_read_aloud_key(
        &mut self,
        kind: ProviderKind,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let key = key.trim();
        #[cfg(not(target_arch = "wasm32"))]
        zn_tts::keys::save(kind, key, Some(&zn_ui_theme::platform::app_config_dir()))
            .map_err(|e| format!("Could not save the key: {e}"))?;
        if let Some(p) = self.read_aloud.providers.get_mut(kind) {
            p.api_key = key.to_owned();
        }
        self.read_aloud_voices.outdated();
        self.read_aloud_seq = self.read_aloud_seq.wrapping_add(1);
        cx.notify();
        Ok(())
    }

    /// Load one provider's saved key, for Settings.
    pub fn load_read_aloud_key(&mut self, kind: ProviderKind) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(p) = self.read_aloud.providers.get_mut(kind)
            && kind.takes_key()
            && p.api_key.is_empty()
        {
            p.api_key = zn_tts::keys::load(kind, Some(&zn_ui_theme::platform::app_config_dir()))
                .unwrap_or_default();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = kind;
    }
}

/// The voices people can choose from, gathered from the computer and every provider that is
/// set up.
#[derive(Debug, Clone, Default)]
pub struct VoiceCatalogue {
    pub voices: Vec<Voice>,
    /// Still asking the providers.
    pub loading: bool,
    /// Providers that could not list their voices, and why.
    pub problems: Vec<(ProviderKind, String)>,
    /// The list matches the providers' settings; cleared when they or a key change.
    pub current: bool,
    /// Counts the times the list was gathered, so a late answer to an older gathering is
    /// dropped rather than added twice.
    generation: u64,
}

impl VoiceCatalogue {
    /// The providers' settings changed: gather the list again when it is next needed, and
    /// drop the answer to a gathering already under way.
    pub fn outdated(&mut self) {
        self.current = false;
        self.loading = false;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn find(&self, id: &str) -> Option<&Voice> {
        self.voices.iter().find(|v| v.id == id)
    }

    /// The providers that have voices, in the order they were listed.
    pub fn providers(&self) -> Vec<ProviderKind> {
        let mut out = Vec::new();
        for v in &self.voices {
            if !out.contains(&v.provider) {
                out.push(v.provider);
            }
        }
        out
    }

    /// The languages of one provider's voices ([`language_tag`]), ordered by name, with
    /// voices that do not say last.
    pub fn languages(&self, provider: ProviderKind) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for v in self.voices.iter().filter(|v| v.provider == provider) {
            let tag = language_tag(v);
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
        out.sort_by_cached_key(|t| (t.is_empty(), language_label(t).to_lowercase()));
        out
    }

    /// One provider's voices in one language, ordered by name.
    pub fn voices_in(&self, provider: ProviderKind, language: &str) -> Vec<&Voice> {
        let mut out: Vec<&Voice> = self
            .voices
            .iter()
            .filter(|v| v.provider == provider && language_tag(v) == language)
            .collect();
        out.sort_by_cached_key(|v| v.name.to_lowercase());
        out
    }

    /// The voice to switch to when someone picks a provider or a language: the computer's
    /// own default voice if it is one of them, else the best-sounding (premium, then
    /// enhanced), else the first by name.
    fn best_in(&self, provider: ProviderKind, language: &str) -> Option<&Voice> {
        let voices = self.voices_in(provider, language);
        if let Some(default) = Speaker::default_system_voice()
            && let Some(v) = voices.iter().find(|v| v.id == default.id)
        {
            return Some(v);
        }
        let rank = |v: &&&Voice| {
            let d = v.detail.to_lowercase();
            if d.contains("premium") {
                0
            } else if d.contains("enhanced") || d.contains("neural") {
                1
            } else {
                2
            }
        };
        voices.iter().min_by_key(rank).copied()
    }
}

/// A voice's language, the same way for every provider: "en-GB" (also from "en_GB" or
/// "en-gb"), or empty when the provider does not say.
pub fn language_tag(voice: &Voice) -> String {
    let tag = voice.language.trim().replace('_', "-");
    let mut parts = tag.split('-').filter(|p| !p.is_empty());
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mut out = first.to_ascii_lowercase();
    for p in parts {
        out.push('-');
        match p.len() {
            2 => out.push_str(&p.to_ascii_uppercase()),
            4 => {
                let mut c = p.chars();
                if let Some(f) = c.next() {
                    out.push(f.to_ascii_uppercase());
                    out.push_str(&c.as_str().to_ascii_lowercase());
                }
            }
            _ => out.push_str(p),
        }
    }
    out
}

/// Localized display label for a Read Aloud voice provider (`System voices` and
/// `OpenAI-compatible server` are translated; third-party brand names stay as-is).
pub fn provider_label(kind: ProviderKind) -> zn_i18n::SharedText {
    match kind {
        ProviderKind::System => zn_i18n::t(zn_i18n::MsgId::ReadAloudProviderSystem),
        ProviderKind::Compatible => zn_i18n::t(zn_i18n::MsgId::ReadAloudProviderCompatible),
        _ => zn_i18n::SharedText::Static(kind.label()),
    }
}

/// Localized display sentence for a missing TTS provider configuration field.
pub fn missing_setting_label(missing: zn_tts::MissingSetting) -> zn_i18n::SharedText {
    match missing {
        zn_tts::MissingSetting::ApiKey => zn_i18n::t(zn_i18n::MsgId::ReadAloudMissingApiKey),
        zn_tts::MissingSetting::AzureRegion => {
            zn_i18n::t(zn_i18n::MsgId::ReadAloudMissingAzureRegion)
        }
        zn_tts::MissingSetting::ServerAddress => {
            zn_i18n::t(zn_i18n::MsgId::ReadAloudMissingServerAddress)
        }
    }
}

/// Language names for the voice menus.
const LANGUAGES: &[(&str, zn_i18n::MsgId)] = {
    use zn_i18n::MsgId;
    &[
        ("af", MsgId::ReadAloudLangAf), ("am", MsgId::ReadAloudLangAm),
        ("ar", MsgId::ReadAloudLangAr), ("as", MsgId::ReadAloudLangAs),
        ("az", MsgId::ReadAloudLangAz), ("be", MsgId::ReadAloudLangBe),
        ("bg", MsgId::ReadAloudLangBg), ("bn", MsgId::ReadAloudLangBn),
        ("bs", MsgId::ReadAloudLangBs), ("ca", MsgId::ReadAloudLangCa),
        ("cs", MsgId::ReadAloudLangCs), ("cy", MsgId::ReadAloudLangCy),
        ("da", MsgId::ReadAloudLangDa), ("de", MsgId::ReadAloudLangDe),
        ("el", MsgId::ReadAloudLangEl), ("en", MsgId::ReadAloudLangEn),
        ("es", MsgId::ReadAloudLangEs), ("et", MsgId::ReadAloudLangEt),
        ("eu", MsgId::ReadAloudLangEu), ("fa", MsgId::ReadAloudLangFa),
        ("fi", MsgId::ReadAloudLangFi), ("fil", MsgId::ReadAloudLangFil),
        ("fr", MsgId::ReadAloudLangFr), ("ga", MsgId::ReadAloudLangGa),
        ("gl", MsgId::ReadAloudLangGl), ("gu", MsgId::ReadAloudLangGu),
        ("he", MsgId::ReadAloudLangHe), ("hi", MsgId::ReadAloudLangHi),
        ("hr", MsgId::ReadAloudLangHr), ("hu", MsgId::ReadAloudLangHu),
        ("hy", MsgId::ReadAloudLangHy), ("id", MsgId::ReadAloudLangId),
        ("is", MsgId::ReadAloudLangIs), ("it", MsgId::ReadAloudLangIt),
        ("ja", MsgId::ReadAloudLangJa), ("jv", MsgId::ReadAloudLangJv),
        ("ka", MsgId::ReadAloudLangKa), ("kk", MsgId::ReadAloudLangKk),
        ("km", MsgId::ReadAloudLangKm), ("kn", MsgId::ReadAloudLangKn),
        ("ko", MsgId::ReadAloudLangKo), ("lo", MsgId::ReadAloudLangLo),
        ("lt", MsgId::ReadAloudLangLt), ("lv", MsgId::ReadAloudLangLv),
        ("mk", MsgId::ReadAloudLangMk), ("ml", MsgId::ReadAloudLangMl),
        ("mn", MsgId::ReadAloudLangMn), ("mr", MsgId::ReadAloudLangMr),
        ("ms", MsgId::ReadAloudLangMs), ("mt", MsgId::ReadAloudLangMt),
        ("my", MsgId::ReadAloudLangMy), ("nb", MsgId::ReadAloudLangNb),
        ("ne", MsgId::ReadAloudLangNe), ("nl", MsgId::ReadAloudLangNl),
        ("no", MsgId::ReadAloudLangNb), ("or", MsgId::ReadAloudLangOr),
        ("pa", MsgId::ReadAloudLangPa), ("pl", MsgId::ReadAloudLangPl),
        ("ps", MsgId::ReadAloudLangPs), ("pt", MsgId::ReadAloudLangPt),
        ("ro", MsgId::ReadAloudLangRo), ("ru", MsgId::ReadAloudLangRu),
        ("si", MsgId::ReadAloudLangSi), ("sk", MsgId::ReadAloudLangSk),
        ("sl", MsgId::ReadAloudLangSl), ("so", MsgId::ReadAloudLangSo),
        ("sq", MsgId::ReadAloudLangSq), ("sr", MsgId::ReadAloudLangSr),
        ("su", MsgId::ReadAloudLangSu), ("sv", MsgId::ReadAloudLangSv),
        ("sw", MsgId::ReadAloudLangSw), ("ta", MsgId::ReadAloudLangTa),
        ("te", MsgId::ReadAloudLangTe), ("th", MsgId::ReadAloudLangTh),
        ("tr", MsgId::ReadAloudLangTr), ("uk", MsgId::ReadAloudLangUk),
        ("ur", MsgId::ReadAloudLangUr), ("uz", MsgId::ReadAloudLangUz),
        ("vi", MsgId::ReadAloudLangVi), ("wuu", MsgId::ReadAloudLangWuu),
        ("yue", MsgId::ReadAloudLangYue), ("zh", MsgId::ReadAloudLangZh),
        ("zu", MsgId::ReadAloudLangZu),
    ]
};

/// Country and region names for the voice menus, where they differ from the code.
const REGIONS: &[(&str, zn_i18n::MsgId)] = {
    use zn_i18n::MsgId;
    &[
        ("AE", MsgId::ReadAloudRegionAe), ("AR", MsgId::ReadAloudRegionAr),
        ("AT", MsgId::ReadAloudRegionAt), ("AU", MsgId::ReadAloudRegionAu),
        ("BE", MsgId::ReadAloudRegionBe), ("BR", MsgId::ReadAloudRegionBr),
        ("CA", MsgId::ReadAloudRegionCa), ("CH", MsgId::ReadAloudRegionCh),
        ("CL", MsgId::ReadAloudRegionCl), ("CN", MsgId::ReadAloudRegionCn),
        ("CO", MsgId::ReadAloudRegionCo), ("DE", MsgId::ReadAloudRegionDe),
        ("EG", MsgId::ReadAloudRegionEg), ("ES", MsgId::ReadAloudRegionEs),
        ("FR", MsgId::ReadAloudRegionFr), ("GB", MsgId::ReadAloudRegionGb),
        ("HK", MsgId::ReadAloudRegionHk), ("IE", MsgId::ReadAloudRegionIe),
        ("IN", MsgId::ReadAloudRegionIn), ("IT", MsgId::ReadAloudRegionIt),
        ("JP", MsgId::ReadAloudRegionJp), ("KE", MsgId::ReadAloudRegionKe),
        ("KR", MsgId::ReadAloudRegionKr), ("MX", MsgId::ReadAloudRegionMx),
        ("MY", MsgId::ReadAloudRegionMy), ("NG", MsgId::ReadAloudRegionNg),
        ("NL", MsgId::ReadAloudRegionNl), ("NZ", MsgId::ReadAloudRegionNz),
        ("PH", MsgId::ReadAloudRegionPh), ("PK", MsgId::ReadAloudRegionPk),
        ("PT", MsgId::ReadAloudRegionPt), ("SA", MsgId::ReadAloudRegionSa),
        ("SG", MsgId::ReadAloudRegionSg), ("TW", MsgId::ReadAloudRegionTw),
        ("TZ", MsgId::ReadAloudRegionTz), ("US", MsgId::ReadAloudRegionUs),
        ("ZA", MsgId::ReadAloudRegionZa),
    ]
};

/// How a language is named in the voice menus: "en-GB" is "English (UK)", and voices that do
/// not say are under "Any language".
pub fn language_label(tag: &str) -> String {
    if tag.is_empty() {
        return zn_i18n::t(zn_i18n::MsgId::StateReadAloudAnyLang).to_string();
    }
    let mut parts = tag.split('-');
    let code = parts.next().unwrap_or("");
    let Some(lang_id) = LANGUAGES.iter().find(|(c, _)| *c == code).map(|(_, id)| *id) else {
        return tag.to_owned();
    };
    let name = zn_i18n::t(lang_id);
    let region = parts.find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_uppercase()));
    match region {
        Some(r) => {
            let place = REGIONS
                .iter()
                .find(|(c, _)| *c == r)
                .map(|(_, id)| zn_i18n::t(*id));
            let place_str = place.as_deref().unwrap_or(r);
            zn_i18n::tf(
                zn_i18n::MsgId::ReadAloudLangWithRegion,
                &[
                    ("language", zn_i18n::Arg::Text(&name)),
                    ("region", zn_i18n::Arg::Text(place_str)),
                ],
            )
        }
        None => name.to_string(),
    }
}

/// How a voice is named in menus: "Ava (en-US, Neural)".
pub fn voice_label(voice: &Voice) -> String {
    let mut extra: Vec<&str> = Vec::new();
    if !voice.language.is_empty() {
        extra.push(&voice.language);
    }
    if !voice.detail.is_empty() {
        extra.push(&voice.detail);
    }
    if extra.is_empty() {
        voice.name.clone()
    } else {
        format!("{} ({})", voice.name, extra.join(", "))
    }
}

/// The one speaker of the app. Starting to read in one tab stops another tab's reading;
/// `owner` says which reader (or Settings, when it plays a sample) the events belong to.
#[derive(Default)]
pub struct ReadAloudPlayer {
    pub speaker: Speaker,
    pub owner: Option<EntityId>,
    next_utterance: u64,
}

impl Global for ReadAloudPlayer {}

impl ReadAloudPlayer {
    /// A new number for [`Speaker::speak`], never used before.
    pub fn next_utterance(&mut self) -> u64 {
        self.next_utterance = self.next_utterance.wrapping_add(1);
        self.next_utterance
    }

    /// Become the owner, stopping whatever another owner was playing.
    pub fn claim(&mut self, owner: EntityId) {
        if self.owner != Some(owner) {
            self.speaker.stop();
            self.owner = Some(owner);
        }
    }

    /// Stop if `owner` is the one playing.
    pub fn release(&mut self, owner: EntityId) {
        if self.owner == Some(owner) {
            self.speaker.stop();
            self.owner = None;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn has_saved_key(kind: ProviderKind) -> bool {
    zn_tts::keys::load(kind, Some(&zn_ui_theme::platform::app_config_dir()))
        .is_some_and(|k| !k.is_empty())
}

#[cfg(target_arch = "wasm32")]
fn has_saved_key(_: ProviderKind) -> bool {
    false
}

/// Whether a server address is on this computer or the local network.
fn on_local_network(address: &str) -> bool {
    let after = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = after.split(['/', '?', '#']).next().unwrap_or_default();
    // A name before "@" is a user's, not the host.
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            std::net::IpAddr::V6(ip) => {
                // Loopback, unique local (fc00::/7) and link-local (fe80::/10).
                ip.is_loopback()
                    || ip.segments()[0] & 0xfe00 == 0xfc00
                    || ip.segments()[0] & 0xffc0 == 0xfe80
            }
        };
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !host.is_empty() && (!host.contains('.') || host.ends_with(".local") || host == "localhost")
}

#[cfg(test)]
mod local_network_tests {
    use super::on_local_network;

    #[test]
    fn only_addresses_of_this_computer_or_network_are_local() {
        for local in [
            "http://localhost:8880/v1",
            "http://127.0.0.1:1234/v1",
            "192.168.1.20:8000/v1",
            "http://10.0.0.2/v1",
            "http://[::1]:80/v1",
            "http://[fd00::5]:80/v1",
            "http://nas:8880/v1",
            "http://speech.local/v1",
        ] {
            assert!(on_local_network(local), "{local}");
        }
        for online in [
            "https://api.openai.com/v1",
            "http://8.8.8.8/v1",
            "https://localhost.example.com/v1",
            "http://localhost@example.com/v1",
            "http://[2001:db8::1]/v1",
            "",
        ] {
            assert!(!on_local_network(online), "{online}");
        }
    }
}

/// The app's speaker, made when first needed.
pub fn player(cx: &mut App) -> &mut ReadAloudPlayer {
    cx.default_global::<ReadAloudPlayer>()
}

/// A short passage for trying a voice, with a little mathematics and chemistry in it. It goes
/// through the same spelling-out as a paper ([`sample_speech`]).
pub const SAMPLE_TEXT: &str = "This is how papers will sound: E = mc², and water, H₂O, boils at 100 °C.";

/// [`SAMPLE_TEXT`] as the voice will say it with these settings.
pub fn sample_speech(prefs: &ReadAloudPrefs) -> String {
    zn_speech::speak_text(SAMPLE_TEXT, &prefs.speech_options())
}

impl AppState {
    /// The voice to read with: the chosen one, else the computer's own voice for the person's
    /// language, else the first voice of a provider that is set up.
    pub fn read_aloud_voice(&self) -> Option<String> {
        let chosen = self.read_aloud.voice.trim();
        if !chosen.is_empty() {
            return Some(chosen.to_owned());
        }
        if let Some(v) = Speaker::default_system_voice() {
            return Some(v.id);
        }
        self.read_aloud_voices.voices.first().map(|v| v.id.clone())
    }

    /// The name of the voice that will be used, for Settings and the reader's bar.
    pub fn read_aloud_voice_label(&self) -> String {
        let Some(id) = self.read_aloud_voice() else {
            return zn_i18n::t(zn_i18n::MsgId::StateReadAloudNoVoiceYet).to_string();
        };
        if let Some(v) = self.read_aloud_voices.find(&id) {
            return voice_label(v);
        }
        if let Some(v) = Speaker::default_system_voice().filter(|v| v.id == id) {
            return voice_label(&v);
        }
        match zn_tts::split_voice_id(&id) {
            Some((kind, voice)) => format!("{voice} ({})", provider_label(kind)),
            None => id,
        }
    }

    /// The provider and language of the voice in use, for the voice menus.
    pub fn read_aloud_voice_place(&self) -> Option<(ProviderKind, String)> {
        let id = self.read_aloud_voice()?;
        if let Some(v) = self.read_aloud_voices.find(&id) {
            return Some((v.provider, language_tag(v)));
        }
        if let Some(v) = Speaker::default_system_voice().filter(|v| v.id == id) {
            return Some((v.provider, language_tag(&v)));
        }
        zn_tts::split_voice_id(&id).map(|(kind, _)| (kind, String::new()))
    }

    /// Switch to another provider's voice: one in the language in use if it has one, else in
    /// the same language from another country, else in the computer's language, else its first.
    pub fn choose_read_aloud_provider(&mut self, provider: ProviderKind, cx: &mut Context<Self>) {
        let catalogue = &self.read_aloud_voices;
        let languages = catalogue.languages(provider);
        let now = self.read_aloud_voice_place().map(|(_, l)| l).unwrap_or_default();
        let own = Speaker::default_system_voice()
            .map(|v| language_tag(&v))
            .unwrap_or_default();
        let base = |t: &str| t.split('-').next().unwrap_or("").to_owned();
        let pick = [now.as_str(), own.as_str()]
            .iter()
            .filter(|t| !t.is_empty())
            .find_map(|t| {
                languages
                    .iter()
                    .find(|l| l == t)
                    .or_else(|| languages.iter().find(|l| base(l) == base(t)))
            })
            .or_else(|| languages.first())
            .cloned();
        let Some(voice) = pick.and_then(|l| catalogue.best_in(provider, &l)) else {
            return;
        };
        let id = voice.id.clone();
        self.update_read_aloud(cx, |r| r.voice = id);
    }

    /// Switch to a voice in another language, from the provider in use.
    pub fn choose_read_aloud_language(&mut self, language: &str, cx: &mut Context<Self>) {
        let Some((provider, _)) = self.read_aloud_voice_place() else {
            return;
        };
        let Some(voice) = self.read_aloud_voices.best_in(provider, language) else {
            return;
        };
        let id = voice.id.clone();
        self.update_read_aloud(cx, |r| r.voice = id);
    }

    /// Gather the voices again (system voices at once, providers in the background), unless
    /// a list for the current settings is already here or on its way.
    pub fn refresh_read_aloud_voices(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && (self.read_aloud_voices.loading || self.read_aloud_voices.current) {
            return;
        }
        // Providers with a key are listed (and can speak) only once it is loaded.
        self.read_aloud.load_keys();
        let catalogue = &mut self.read_aloud_voices;
        catalogue.voices = Speaker::system_voices();
        catalogue.problems.clear();
        catalogue.current = true;
        catalogue.generation = catalogue.generation.wrapping_add(1);
        #[cfg(not(target_arch = "wasm32"))]
        let generation = catalogue.generation;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ready: Vec<(ProviderKind, ProviderSettings)> = self
                .read_aloud
                .providers
                .ready()
                .into_iter()
                .filter_map(|k| self.read_aloud.providers.get(k).map(|s| (k, s.clone())))
                .collect();
            if ready.is_empty() {
                catalogue.loading = false;
                cx.notify();
                return;
            }
            catalogue.loading = true;
            cx.notify();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        ready
                            .into_iter()
                            .map(|(kind, settings)| {
                                (kind, zn_tts::providers::list_voices(kind, &settings))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    if st.read_aloud_voices.generation != generation {
                        return;
                    }
                    for (kind, result) in found {
                        match result {
                            Ok(mut voices) => st.read_aloud_voices.voices.append(&mut voices),
                            Err(e) => st.read_aloud_voices.problems.push((kind, e.to_string())),
                        }
                    }
                    st.read_aloud_voices.loading = false;
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_keys_come_back_also_for_the_users_own_server() {
        let mut p = ReadAloudPrefs::default();
        p.providers.openai.enabled = true;
        p.providers.compatible.enabled = true;
        p.providers.compatible.address = "http://speech.local/v1".into();
        p.load_keys_from(|kind| Some(format!("{}-key", kind.id())));
        assert_eq!(p.providers.openai.api_key, "openai-key");
        assert_eq!(p.providers.compatible.api_key, "compatible-key");
        // Switched off, or without a key field: nothing is read.
        assert_eq!(p.providers.azure.api_key, "");
        assert_eq!(p.providers.kokoro.api_key, "");
    }

    #[test]
    fn prefs_survive_a_save_and_load_without_keys() {
        let mut p = ReadAloudPrefs {
            voice: "azure:en-GB-SoniaNeural".into(),
            speed: 1.5,
            math: MathReading::Announce,
            replacements: vec![Replacement::exact("et al.", "and colleagues")],
            ..ReadAloudPrefs::default()
        };
        p.providers.azure.enabled = true;
        p.providers.azure.region = "uksouth".into();
        p.providers.azure.api_key = "secret-key".into();
        let text = serde_json::to_string(&p).unwrap_or_default();
        assert!(!text.contains("secret-key"));
        let back: ReadAloudPrefs = serde_json::from_str(&text).unwrap_or_default();
        assert_eq!(back.voice, p.voice);
        assert_eq!(back.math, MathReading::Announce);
        assert_eq!(back.replacements, p.replacements);
        assert_eq!(back.providers.azure.region, "uksouth");
        assert!(back.providers.azure.api_key.is_empty());
    }

    #[test]
    fn voices_are_grouped_by_provider_and_language() {
        let catalogue = VoiceCatalogue {
            voices: vec![
                Voice::new(ProviderKind::Kokoro, "bf_emma", "bf_emma", "en_gb", ""),
                Voice::new(ProviderKind::Kokoro, "af_heart", "af_heart", "en-US", ""),
                Voice::new(ProviderKind::Kokoro, "af_bella", "af_bella", "en-US", ""),
                Voice::new(ProviderKind::OpenAi, "alloy", "Alloy", "", ""),
                Voice::new(ProviderKind::Azure, "de-DE-KatjaNeural", "Katja", "de-DE", "Neural"),
                Voice::new(ProviderKind::Azure, "en-GB-SoniaNeural", "Sonia", "en-GB", "Neural"),
            ],
            ..VoiceCatalogue::default()
        };
        assert_eq!(
            catalogue.providers(),
            vec![ProviderKind::Kokoro, ProviderKind::OpenAi, ProviderKind::Azure]
        );
        assert_eq!(catalogue.languages(ProviderKind::Kokoro), vec!["en-GB", "en-US"]);
        assert_eq!(catalogue.languages(ProviderKind::Azure), vec!["en-GB", "de-DE"]);
        assert_eq!(catalogue.languages(ProviderKind::OpenAi), vec![""]);
        let names: Vec<&str> = catalogue
            .voices_in(ProviderKind::Kokoro, "en-US")
            .iter()
            .map(|v| v.name.as_str())
            .collect();
        assert_eq!(names, vec!["af_bella", "af_heart"]);
        assert_eq!(language_label("en-GB"), "English (UK)");
        assert_eq!(language_label("de-DE"), "German (Germany)");
        assert_eq!(language_label("zh-Hans-CN"), "Chinese (China)");
        assert_eq!(language_label("fr"), "French");
        assert_eq!(language_label(""), "Any language");
        assert_eq!(language_label("xx-YY"), "xx-YY");
    }

    #[test]
    fn old_files_and_odd_values_fall_back() {
        let p: ReadAloudPrefs = serde_json::from_str(r#"{"speed": 40}"#).unwrap_or_default();
        let p = p.sanitized();
        assert_eq!(p.speed, MAX_SPEED);
        assert!(p.highlight_sentence && p.chemistry && p.skip_citations);
        assert_eq!(p.speech_options(), SpeechOptions::default());
    }
}
