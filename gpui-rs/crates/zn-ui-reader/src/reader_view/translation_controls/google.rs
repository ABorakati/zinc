//! Desktop reader translation. Only the text and target language go to the
//! fixed Google endpoint. No library identifiers, plugin host, or sync account.
use serde_json::Value;
#[cfg(not(test))]
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(not(test))]
const ENDPOINT: &str = "https://translate.googleapis.com/translate_a/single";
const INVALID: &str = "Google Translate returned no usable text. Try again later.";
const LIMITED: &str = "Google Translate is rate limiting requests. Try again later.";
const NETWORK: &str = "Could not reach Google Translate. Check your connection.";

struct Translator {
    agent: ureq::Agent,
    paused_until: Mutex<Option<Instant>>,
}

impl Translator {
    fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(concat!("Zinc/", env!("CARGO_PKG_VERSION")))
            .timeout_global(Some(Duration::from_secs(8)))
            .max_redirects(0)
            .http_status_as_error(false);
        Self {
            agent: config.build().into(),
            paused_until: Mutex::new(None),
        }
    }

    fn send(&self, endpoint: &str, text: &str, target: &str) -> Result<String, &'static str> {
        if self
            .paused_until
            .lock()
            .is_ok_and(|t| t.is_some_and(|end| end > Instant::now()))
        {
            return Err(LIMITED);
        }
        let mut response = self
            .agent
            .post(endpoint)
            .query("client", "gtx")
            .query("sl", "auto")
            .query("dt", "t")
            .query("tl", target)
            .send_form([("q", text)])
            .map_err(|e| match e {
                ureq::Error::Timeout(_) => "Translation timed out. Try again.",
                _ => NETWORK,
            })?;
        // Google may signal throttling with a challenge redirect instead of
        // HTTP 429. Never follow it or forward a selection to another host.
        let throttled = response.status().is_redirection()
            && response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|url| url.starts_with("https://www.google.com/sorry/"));
        if response.status().as_u16() == 429 || throttled {
            let seconds = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                .unwrap_or(60)
                .clamp(60, 86400);
            if let Ok(mut until) = self.paused_until.lock() {
                let deadline = Instant::now() + Duration::from_secs(seconds);
                *until = Some(until.map_or(deadline, |old| old.max(deadline)));
            }
            return Err(LIMITED);
        }
        if !response.status().is_success() {
            return Err(INVALID);
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(262144)
            .read_to_vec()
            .map_err(|_| INVALID)?;
        decode(&bytes)
    }
}

fn decode(bytes: &[u8]) -> Result<String, &'static str> {
    let data: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let mut out = String::new();
    for part in data[0].as_array().ok_or(INVALID)? {
        out.push_str(part[0].as_str().ok_or(INVALID)?);
    }
    if out.trim().is_empty() {
        return Err(INVALID);
    }
    Ok(out)
}

pub(super) fn translate(source: &str, target: &str) -> Result<String, &'static str> {
    #[cfg(not(test))]
    static CLIENT: LazyLock<Translator> = LazyLock::new(Translator::new);
    if !super::LANGUAGES.iter().any(|l| l.code == target) {
        return Err("Choose a supported language.");
    }
    let text = source
        .replace('\u{ad}', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return Err("Select some text to translate.");
    }
    if text.chars().nth(4500).is_some() {
        return Err("Select up to 4,500 characters at a time.");
    }
    #[cfg(test)]
    {
        // The reader tests never send a selection or a paragraph off-device.
        return Ok(match target {
            "zh-CN" => "光学性质。",
            "fr" => "Propriétés optiques.",
            _ => "Optical properties.",
        }
        .to_owned());
    }
    #[cfg(not(test))]
    CLIENT.send(ENDPOINT, &text, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn validates_translation_data() {
        assert!(translate(" \n ", "fr").is_err());
        assert!(translate("test", "fr&q=x").is_err());
        assert!(translate(&"字".repeat(4501), "fr").is_err());
        assert!(decode(b"null").is_err());
        assert!(decode(b"[[[]]]").is_err());
        assert!(decode(b"[]").is_err());
        assert!(decode(b"<html>").is_err());
    }

    #[test]
    fn native_translation_post_and_cooldown() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/translate_a/single",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            for status in ["200 OK", "429 Too Many Requests", "302 Found"] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut buf = BufReader::new(&stream);
                let mut line = String::new();
                buf.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim(),
                    "POST /translate_a/single?client=gtx&sl=auto&dt=t&tl=zh-CN HTTP/1.1"
                );
                let mut len = 0;
                loop {
                    line.clear();
                    assert!(buf.read_line(&mut line).unwrap() > 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    let header = line.to_ascii_lowercase();
                    assert!(
                        !header.starts_with("cookie:") && !header.starts_with("authorization:")
                    );
                    if let Some(value) = header.strip_prefix("content-length:") {
                        len = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut bytes = vec![0; len];
                buf.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, b"q=A+%26+B+%2B+%CE%B2");
                let body = r#"[[["光学"],["性质"]]]"#;
                write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nLocation: https://www.google.com/sorry/index\r\nRetry-After: 90\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let mut client = Translator::new();
        client.agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(4)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        let send = || client.send(&url, "A & B + β", "zh-CN");
        assert_eq!(send().unwrap(), "光学性质");
        assert_eq!(send(), Err(LIMITED));
        assert_eq!(send(), Err(LIMITED));
        // Simulate expiry before the redirect test.
        *client.paused_until.lock().unwrap() = Some(Instant::now());
        assert_eq!(send(), Err(LIMITED));
        server.join().unwrap();
        assert_eq!(send(), Err(LIMITED));
    }

    #[test]
    fn fuzz_translation_response() {
        zn_test_fixtures::fuzz::run_fuzz_target(
            "-p zn-ui-reader --lib",
            "fuzz_translation_response",
            |rng, _| {
                let first = rng.gen_mixed_utf8(64);
                let second = rng.gen_mixed_utf8(64);
                let valid = serde_json::to_vec(&serde_json::json!([[[first], [second]]])).unwrap();
                let joined = format!("{first}{second}");
                if joined.trim().is_empty() {
                    assert!(decode(&valid).is_err());
                } else {
                    assert_eq!(decode(&valid).unwrap(), joined);
                }
                let mutated = rng.mutate_bytes(&valid, 2048);
                if let Ok(text) = decode(&mutated) {
                    assert!(!text.trim().is_empty());
                    assert!(text.len() <= mutated.len());
                }
            },
        );
    }
}
