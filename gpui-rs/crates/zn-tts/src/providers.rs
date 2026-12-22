//! HTTP requests to online and server voices: synthesize a sentence, list voices, check a setup.
//!
//! Every function blocks; call them off the UI thread.

use std::ops::Range;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use ureq::http::{Method, Request};
use ureq::Agent;

use crate::{ProviderKind, ProviderSettings, Voice};

const USER_AGENT: &str = concat!("Zinc/", env!("CARGO_PKG_VERSION"), " (Read Aloud)");
const MAX_AUDIO_BYTES: u64 = 64 * 1024 * 1024;
const SYNTH_TIMEOUT: Duration = Duration::from_secs(90);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);

const SPEECHIFY_API: &str = "https://api.sws.speechify.com/v1";

/// OpenAI's built-in voices (its API has no voice list).
const OPENAI_VOICES: &[&str] = &[
    "alloy", "ash", "ballad", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer", "verse",
    "marin", "cedar",
];

/// Audio for one sentence.
#[derive(Debug, Clone)]
pub struct Audio {
    /// Encoded audio (WAV or MP3).
    pub bytes: Vec<u8>,
    /// When each word starts, when the provider says; byte ranges of the sentence text.
    pub words: Option<Vec<(Duration, Range<usize>)>>,
}

fn agent(timeout: Duration) -> Agent {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(3)
        .timeout_global(Some(timeout))
        .build();
    Agent::new_with_config(config)
}

/// The words of an error a service sent back.
fn service_message(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let pick = |v: &Value| -> Option<String> {
        v.as_str().map(str::to_owned).or_else(|| {
            v.get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    };
    v.get("error")
        .and_then(pick)
        .or_else(|| v.get("detail").and_then(pick))
        .or_else(|| v.get("message").and_then(pick))
        .map(|m| m.chars().take(300).collect())
}

fn explain(status: u16, url: &str, body: &[u8]) -> anyhow::Error {
    let said = service_message(body)
        .or_else(|| {
            let text = String::from_utf8_lossy(body);
            let t = text.trim();
            (!t.is_empty() && t.len() < 300 && !t.starts_with('<')).then(|| t.to_owned())
        })
        .map(|m| format!(" The service said: {m}"))
        .unwrap_or_default();
    let what = match status {
        400 => "The request was refused (400).".to_owned(),
        401 | 403 => "The key was refused. Check the API key (and, for Azure, the region).".to_owned(),
        404 => format!("Nothing answers at {url}. Check the address, the model and the voice."),
        429 => "Too many requests or no credit left. Try again in a moment.".to_owned(),
        s if s >= 500 => format!("The service had a problem ({s}). Try again later."),
        s => format!("The service answered {s}."),
    };
    anyhow!("{what}{said}")
}

/// Send a request and return the body, or an error in plain words.
fn send(agent: &Agent, req: Request<Vec<u8>>) -> Result<Vec<u8>> {
    let url = req.uri().to_string();
    let host = req.uri().host().unwrap_or("the server").to_owned();
    let resp = agent
        .run(req)
        .map_err(|e| {
            anyhow!(
                "Could not reach {host}. Check the address and the connection (a server on this \
                 computer has to be running). Details: {e}"
            )
        })?;
    let status = resp.status().as_u16();
    let body = resp
        .into_body()
        .with_config()
        .limit(MAX_AUDIO_BYTES)
        .read_to_vec()
        .context("The answer could not be read.")?;
    if !(200..300).contains(&status) {
        return Err(explain(status, &url, &body));
    }
    Ok(body)
}

fn get(agent: &Agent, url: &str, headers: &[(&str, String)]) -> Result<Vec<u8>> {
    let mut b = Request::builder()
        .method(Method::GET)
        .uri(url)
        .header("User-Agent", USER_AGENT);
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    send(agent, b.body(Vec::new()).context("Bad address.")?)
}

fn post(agent: &Agent, url: &str, content_type: &str, headers: &[(&str, String)], body: Vec<u8>) -> Result<Vec<u8>> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", content_type);
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    send(agent, b.body(body).context("Bad address.")?)
}

fn bearer(settings: &ProviderSettings) -> Vec<(&'static str, String)> {
    let key = settings.api_key.trim();
    if key.is_empty() {
        Vec::new()
    } else {
        vec![("Authorization", format!("Bearer {key}"))]
    }
}

fn azure_host(settings: &ProviderSettings) -> String {
    format!("https://{}.tts.speech.microsoft.com", settings.region.trim().to_lowercase())
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Prosody rate for SSML: `+25%`, `-10%`.
fn ssml_rate(speed: f32) -> String {
    let pct = ((speed.clamp(0.25, 4.0) - 1.0) * 100.0).round() as i32;
    format!("{pct:+}%")
}

/// Fetch the audio for `text` read by `voice`.
pub fn synthesize(
    kind: ProviderKind,
    voice: &str,
    text: &str,
    speed: f32,
    settings: &ProviderSettings,
) -> Result<Audio> {
    let agent = agent(SYNTH_TIMEOUT);
    match kind {
        ProviderKind::System => bail!("System voices are played by the system."),
        ProviderKind::OpenAi | ProviderKind::Kokoro | ProviderKind::Compatible => {
            let url = format!("{}/audio/speech", settings.address_or_default(kind));
            let mut body = json!({
                "input": text,
                "voice": voice,
                "response_format": "wav",
            });
            // A server with no model named gets none, rather than an empty one it may refuse.
            let model = settings.model_or_default(kind);
            if !model.is_empty() {
                body["model"] = json!(model);
            }
            if (speed - 1.0).abs() > 0.01 {
                body["speed"] = json!(speed.clamp(0.25, 4.0));
            }
            let bytes = post(
                &agent,
                &url,
                "application/json",
                &bearer(settings),
                serde_json::to_vec(&body)?,
            )?;
            Ok(Audio { bytes, words: None })
        }
        ProviderKind::Azure => {
            let lang = voice.splitn(3, '-').take(2).collect::<Vec<_>>().join("-");
            let lang = if lang.contains('-') { lang } else { "en-US".to_owned() };
            let ssml = format!(
                "<speak version='1.0' xml:lang='{lang}'><voice name='{}'><prosody rate='{}'>{}</prosody></voice></speak>",
                xml_escape(voice),
                ssml_rate(speed),
                xml_escape(text)
            );
            let url = format!("{}/cognitiveservices/v1", azure_host(settings));
            let bytes = post(
                &agent,
                &url,
                "application/ssml+xml",
                &[
                    ("Ocp-Apim-Subscription-Key", settings.api_key.trim().to_owned()),
                    ("X-Microsoft-OutputFormat", "riff-24khz-16bit-mono-pcm".to_owned()),
                ],
                ssml.into_bytes(),
            )?;
            Ok(Audio { bytes, words: None })
        }
        ProviderKind::Speechify => {
            let input = if (speed - 1.0).abs() > 0.01 {
                format!(
                    "<speak><prosody rate=\"{}\">{}</prosody></speak>",
                    ssml_rate(speed),
                    xml_escape(text)
                )
            } else {
                text.to_owned()
            };
            let body = json!({
                "input": input,
                "voice_id": voice,
                "audio_format": "wav",
                "model": settings.model_or_default(kind),
            });
            let raw = post(
                &agent,
                &format!("{SPEECHIFY_API}/audio/speech"),
                "application/json",
                &bearer(settings),
                serde_json::to_vec(&body)?,
            )?;
            let v: Value = serde_json::from_slice(&raw).context("Speechify sent an answer Zinc cannot read.")?;
            let data = v
                .get("audio_data")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Speechify sent no audio."))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .context("Speechify's audio could not be decoded.")?;
            let words = v.get("speech_marks").map(|m| align_marks(text, m)).filter(|w| !w.is_empty());
            Ok(Audio { bytes, words })
        }
    }
}

/// Word marks (`{"type": "word", "value": "Hello", "start_time": 0}`, anywhere in the JSON)
/// matched to `text` by their words, so the offsets the service counts in do not matter.
pub fn align_marks(text: &str, marks: &Value) -> Vec<(Duration, Range<usize>)> {
    fn collect<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Array(items) => items.iter().for_each(|i| collect(i, out)),
            Value::Object(map) => {
                if map.get("type").and_then(Value::as_str) == Some("word") {
                    out.push(v);
                }
                for (k, child) in map {
                    if k != "value" {
                        collect(child, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut words = Vec::new();
    collect(marks, &mut words);
    let mut out = Vec::new();
    let mut from = 0usize;
    for w in words {
        let Some(value) = w.get("value").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(ms) = w.get("start_time").and_then(Value::as_f64) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if let Some(at) = text.get(from..).and_then(|rest| rest.find(value)) {
            let start = from + at;
            let end = start + value.len();
            out.push((Duration::from_secs_f64(ms.max(0.0) / 1000.0), start..end));
            from = end;
        }
    }
    out
}

fn str_field<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .unwrap_or("")
}

/// The voices a provider offers.
pub fn list_voices(kind: ProviderKind, settings: &ProviderSettings) -> Result<Vec<Voice>> {
    let agent = agent(LIST_TIMEOUT);
    let typed: Vec<Voice> = settings
        .listed_voices()
        .iter()
        .map(|v| {
            let language = if kind == ProviderKind::Kokoro { kokoro_language(v) } else { "" };
            Voice::new(kind, v, v, language, "added by you")
        })
        .collect();
    let mut voices = match kind {
        ProviderKind::System => Vec::new(),
        ProviderKind::OpenAi => OPENAI_VOICES
            .iter()
            .map(|v| {
                let mut name = (*v).to_owned();
                if let Some(first) = name.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                Voice::new(kind, v, &name, "", "")
            })
            .collect(),
        ProviderKind::Kokoro | ProviderKind::Compatible => {
            let url = format!("{}/audio/voices", settings.address_or_default(kind));
            match get(&agent, &url, &bearer(settings)) {
                Ok(raw) => parse_server_voices(kind, &raw),
                // Many servers have no voice list; the typed voices are used instead.
                Err(e) if !typed.is_empty() => {
                    log::info!("read aloud: {} has no voice list: {e}", kind.label());
                    Vec::new()
                }
                Err(e) => return Err(e),
            }
        }
        ProviderKind::Azure => {
            let url = format!("{}/cognitiveservices/voices/list", azure_host(settings));
            let raw = get(
                &agent,
                &url,
                &[("Ocp-Apim-Subscription-Key", settings.api_key.trim().to_owned())],
            )?;
            let v: Value = serde_json::from_slice(&raw).context("Azure sent a voice list Zinc cannot read.")?;
            v.as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let short = str_field(item, &["ShortName"]);
                            (!short.is_empty()).then(|| {
                                Voice::new(
                                    kind,
                                    short,
                                    str_field(item, &["DisplayName", "LocalName", "ShortName"]),
                                    str_field(item, &["Locale"]),
                                    str_field(item, &["VoiceType"]),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        ProviderKind::Speechify => {
            let raw = get(&agent, &format!("{SPEECHIFY_API}/voices"), &bearer(settings))?;
            let v: Value = serde_json::from_slice(&raw).context("Speechify sent a voice list Zinc cannot read.")?;
            let items = v
                .as_array()
                .cloned()
                .or_else(|| v.get("voices").and_then(Value::as_array).cloned())
                .unwrap_or_default();
            items
                .iter()
                .filter_map(|item| {
                    let id = str_field(item, &["id", "voice_id"]);
                    (!id.is_empty()).then(|| {
                        Voice::new(
                            kind,
                            id,
                            str_field(item, &["display_name", "name", "id"]),
                            str_field(item, &["locale", "language"]),
                            str_field(item, &["type"]),
                        )
                    })
                })
                .collect()
        }
    };
    for t in typed {
        if !voices.iter().any(|v| v.id == t.id) {
            voices.push(t);
        }
    }
    Ok(voices)
}

/// Voice lists in the shapes OpenAI-style servers use: `{"voices": ["af_bella", …]}`,
/// `{"voices": [{"id": …, "name": …}]}`, `{"data": […]}` or a bare array.
pub fn parse_server_voices(kind: ProviderKind, raw: &[u8]) -> Vec<Voice> {
    let Ok(v) = serde_json::from_slice::<Value>(raw) else {
        return Vec::new();
    };
    let items = v
        .get("voices")
        .or_else(|| v.get("data"))
        .and_then(Value::as_array)
        .or_else(|| v.as_array())
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(Voice::new(kind, s, s, kokoro_language(s), "")),
            Value::Object(_) => {
                let id = str_field(item, &["id", "voice_id", "name"]);
                (!id.is_empty()).then(|| {
                    Voice::new(
                        kind,
                        id,
                        str_field(item, &["name", "display_name", "id"]),
                        str_field(item, &["language", "locale", "lang"]),
                        "",
                    )
                })
            }
            _ => None,
        })
        .collect()
}

/// Kokoro's voice names start with a language letter: `af_bella` is American English.
fn kokoro_language(name: &str) -> &'static str {
    let mut chars = name.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(l), Some('f' | 'm'), Some('_')) => match l {
            'a' => "en-US",
            'b' => "en-GB",
            'e' => "es",
            'f' => "fr",
            'h' => "hi",
            'i' => "it",
            'j' => "ja",
            'p' => "pt-BR",
            'z' => "zh",
            _ => "",
        },
        _ => "",
    }
}

/// Check that a provider answers, for the Test button in Settings.
pub fn check(kind: ProviderKind, settings: &ProviderSettings) -> Result<String> {
    if let Some(missing) = settings.missing(kind) {
        bail!("{missing}");
    }
    let voices = list_voices(kind, settings)?;
    let Some(first) = voices.first() else {
        bail!("The service answered but offered no voices. Type the voices to use in the Voices box.");
    };
    // A short request proves the key, model and voice work together.
    let audio = synthesize(kind, first.provider_voice(), "Hello.", 1.0, settings)?;
    if audio.bytes.len() < 64 {
        bail!("The service sent no audio.");
    }
    Ok(match voices.len() {
        1 => "Working: 1 voice.".to_owned(),
        n => format!("Working: {n} voices."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_voice_lists_in_every_shape() {
        let kokoro = br#"{"voices": ["af_bella", "bm_george"]}"#;
        let v = parse_server_voices(ProviderKind::Kokoro, kokoro);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "kokoro:af_bella");
        assert_eq!(v[0].language, "en-US");
        assert_eq!(v[1].language, "en-GB");
        let objects = br#"{"data": [{"id": "v1", "name": "Voice One", "language": "de"}]}"#;
        let v = parse_server_voices(ProviderKind::Compatible, objects);
        assert_eq!(v[0].name, "Voice One");
        assert_eq!(v[0].language, "de");
        assert!(parse_server_voices(ProviderKind::Compatible, b"not json").is_empty());
    }

    #[test]
    fn speechify_marks_are_matched_by_word() {
        let marks = json!({
            "type": "sentence", "value": "Hello big world.",
            "chunks": [
                {"type": "word", "value": "Hello", "start_time": 0, "start": 0, "end": 5},
                {"type": "word", "value": "big", "start_time": 400, "start": 99, "end": 102},
                {"type": "word", "value": "world", "start_time": 700}
            ]
        });
        let w = align_marks("Hello big world.", &marks);
        assert_eq!(w.len(), 3);
        assert_eq!(w[1], (Duration::from_millis(400), 6..9));
        assert_eq!(w[2].1, 10..15);
    }

    #[test]
    fn errors_are_explained() {
        let e = explain(401, "https://x/v1/audio/speech", br#"{"error": {"message": "bad key"}}"#);
        let s = e.to_string();
        assert!(s.contains("key was refused"), "{s}");
        assert!(s.contains("bad key"), "{s}");
        assert_eq!(ssml_rate(1.25), "+25%");
        assert_eq!(ssml_rate(0.8), "-20%");
        assert_eq!(xml_escape("a<b & 'c'"), "a&lt;b &amp; &apos;c&apos;");
    }

    /// Standard base64 vectors recorded with `base64 0.22.1` (0/1/2 padding bytes and WAV header)
    /// must decode identically after crate upgrades.
    #[test]
    fn base64_0_22_fixture_decodes_identically() {
        let cases: &[(&str, &[u8])] = &[
            ("", b""),
            ("Zg==", b"f"),
            ("Zm8=", b"fo"),
            ("Zm9v", b"foo"),
            ("UklGRiQAAABXQVZFZm10IA==", b"RIFF\x24\x00\x00\x00WAVEfmt "),
        ];
        for &(encoded, expected) in cases {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .expect("valid base64 fixture");
            assert_eq!(decoded.as_slice(), expected);
            assert_eq!(
                base64::engine::general_purpose::STANDARD.encode(expected),
                encoded
            );
        }
    }
}
