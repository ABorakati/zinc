//! Try a voice from the command line and see the events Read Aloud gets:
//!
//! ```text
//! cargo run -p zn-tts --example say -- "Water, H₂O, boils at 100 °C, and E = mc²."
//! cargo run -p zn-tts --example say -- "Hello." kokoro:af_heart http://localhost:8880/v1
//! ```
//!
//! The text is read the way Read Aloud reads a paper: maths, chemical formulas and units are
//! turned into words first (`--raw` as the first argument skips that). With no voice, the
//! computer's default voice is used (macOS). A server voice takes the server's address as the
//! third argument.

use std::time::{Duration, Instant};

use zn_tts::{Providers, Speaker, SpeechEvent, split_voice_id};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let raw = args.next_if(|a| a == "--raw").is_some();
    let text = args.next().unwrap_or_else(|| "Read Aloud is working.".to_owned());
    let text = if raw {
        text
    } else {
        let spoken = zn_speech::speak_text(&text, &zn_speech::SpeechOptions::default());
        println!("text:   {text}\nspoken: {spoken}");
        spoken
    };
    let voice = match args.next() {
        Some(v) => v,
        None => Speaker::default_system_voice()
            .map(|v| v.id)
            .ok_or_else(|| anyhow::anyhow!("No system voice here; name a server voice."))?,
    };
    let mut providers = Providers::default();
    if let (Some(address), Some((kind, _))) = (args.next(), split_voice_id(&voice))
        && let Some(p) = providers.get_mut(kind)
    {
        p.enabled = true;
        p.address = address;
        p.api_key = std::env::var("ZN_TTS_KEY").unwrap_or_default();
    }
    println!("voice: {voice}");
    let mut speaker = Speaker::new();
    speaker.speak(1, &text, &voice, 1.0, &providers)?;
    let started = Instant::now();
    loop {
        pump(Duration::from_millis(20));
        for event in speaker.poll() {
            let at = started.elapsed().as_millis();
            match &event {
                SpeechEvent::Word { range, .. } => {
                    println!("{at:>6} ms  word {:?}", text.get(range.clone()).unwrap_or(""));
                }
                other => println!("{at:>6} ms  {other:?}"),
            }
            if matches!(event, SpeechEvent::Finished { .. } | SpeechEvent::Failed { .. }) {
                return Ok(());
            }
        }
        if started.elapsed() > Duration::from_secs(60) {
            anyhow::bail!("No end after a minute.");
        }
    }
}

/// Let the system deliver the voice's callbacks (macOS sends them to the main run loop).
#[cfg(target_os = "macos")]
fn pump(time: Duration) {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after: u8) -> i32;
    }
    // SAFETY: runs the current thread's run loop for a while in the default mode, which is
    // what any macOS app's main thread does between events.
    unsafe {
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, time.as_secs_f64(), 0);
    }
}

#[cfg(not(target_os = "macos"))]
fn pump(time: Duration) {
    std::thread::sleep(time);
}
