//! A running Zinc that this program uses through its scripted mode (`zn-gpui-app/src/scripted.rs`).

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::library::Place;
use super::usage::{self, Usage};
use super::Zinc;

/// Longer than Zinc itself waits for anything.
const LONGEST_ANSWER: Duration = Duration::from_secs(60);
const PROTOCOL: u64 = 1;
/// Lines of the messages that Zinc prints, for an error.
const KEPT_MESSAGES: usize = 12;

pub struct Running {
    child: Child,
    input: Option<ChildStdin>,
    answers: Receiver<Value>,
    messages: Arc<Mutex<Messages>>,
    started: Instant,
    /// The processes that ran before.
    older: HashSet<u32>,
    /// What Zinc said about itself: its version, and whether it is an optimised build.
    pub about: Value,
}

#[derive(Default)]
struct Messages {
    last: VecDeque<String>,
    window_ready: bool,
    panicked: bool,
}

impl Running {
    pub fn start(program: &Path, place: &Place) -> Result<Self> {
        let older = usage::running()?;
        let mut command = Command::new(program);
        command
            .args(["--light", "--width", "1360", "--height", "820", "--db"])
            .arg(place.library())
            .env("ZN_SCRIPTED", "1")
            .env("ZN_AUTOMATION", "1")
            .env("ZN_CONFIG_DIR", place.config())
            .env("ZN_DATA_DIR", place.data())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A group of its own, so that all processes it starts can be found.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let started = Instant::now();
        let mut child = command.spawn().with_context(|| format!("cannot start {}", program.display()))?;
        let messages = Arc::new(Mutex::new(Messages::default()));
        let (send, answers) = channel();
        let (input, output, errors) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut running = Self { child, input, answers, messages, started, older, about: Value::Null };
        if let Some(output) = output {
            read_lines(output, move |line| {
                if let Ok(answer @ Value::Object(_)) = serde_json::from_str(&line) {
                    // Nobody waits any more when this program ends.
                    let _ = send.send(answer);
                }
            });
        }
        if let Some(errors) = errors {
            let messages = running.messages.clone();
            read_lines(errors, move |line| messages.lock().unwrap_or_else(PoisonError::into_inner).add(line));
        }
        running.about = running.introduction()?;
        Ok(running)
    }

    /// The first line, before the window opens. An older Zinc opens the window and says nothing.
    fn introduction(&mut self) -> Result<Value> {
        while self.started.elapsed() < LONGEST_ANSWER {
            let silent = self.messages().window_ready;
            match self.answers.recv_timeout(Duration::from_secs(1)) {
                Ok(about) if about["scripted"].as_u64() == Some(PROTOCOL) => return Ok(about),
                Ok(about) => bail!("this Zinc speaks another version of the scripted mode: {about}"),
                Err(RecvTimeoutError::Disconnected) => return Err(self.ended()),
                Err(RecvTimeoutError::Timeout) if silent => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        bail!(
            "this Zinc has no scripted mode (0.9.7 and earlier do not), so its memory can only be measured by hand"
        )
    }

    fn messages(&self) -> std::sync::MutexGuard<'_, Messages> {
        self.messages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ended(&mut self) -> anyhow::Error {
        // Its output is closed, so it has ended or is about to.
        thread::sleep(Duration::from_millis(500));
        let how = match self.child.try_wait() {
            Ok(Some(status)) => status.to_string(),
            _ => "it closed its output".to_owned(),
        };
        let last: Vec<_> = self.messages().last.iter().cloned().collect();
        anyhow!("Zinc ended unexpectedly ({how}). Its last messages:\n{}", last.join("\n"))
    }

    fn answer(&mut self, to: &str) -> Result<Value> {
        match self.answers.recv_timeout(LONGEST_ANSWER) {
            Ok(answer) => match answer["error"].as_str() {
                Some(error) => bail!("{error} (at `{to}`)"),
                None => Ok(answer),
            },
            Err(RecvTimeoutError::Disconnected) => Err(self.ended()),
            Err(RecvTimeoutError::Timeout) => bail!(
                "Zinc did not answer `{to}` for {} seconds. Its window must stay visible: do not minimise or cover it",
                LONGEST_ANSWER.as_secs()
            ),
        }
    }
}

impl Zinc for Running {
    fn ready(&mut self) -> Result<(Value, f64)> {
        let answer = self.answer("start")?;
        Ok((answer, self.started.elapsed().as_secs_f64() * 1000.0))
    }

    fn ask(&mut self, command: &str) -> Result<Value> {
        let sent = self.input.as_mut().is_some_and(|input| writeln!(input, "{command}").is_ok());
        if sent { self.answer(command) } else { Err(self.ended()) }
    }

    fn rest(&mut self, time: Duration) -> Result<()> {
        thread::sleep(time);
        if self.child.try_wait()?.is_some() {
            return Err(self.ended());
        }
        if self.messages().panicked {
            let last: Vec<_> = self.messages().last.iter().cloned().collect();
            bail!("a part of Zinc crashed:\n{}", last.join("\n"));
        }
        Ok(())
    }

    fn memory(&mut self) -> Result<Usage> {
        usage::of_program(self.child.id(), &self.older)
    }
}

impl Messages {
    fn add(&mut self, line: String) {
        self.window_ready |= line.contains("Window ready");
        self.panicked |= line.contains("panicked at");
        if self.last.len() == KEPT_MESSAGES {
            self.last.pop_front();
        }
        self.last.push_back(line);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Zinc closes when its input ends.
        self.input = None;
        for _ in 0..50 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        // It may have ended just now.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_lines(from: impl Read + Send + 'static, mut with: impl FnMut(String) + Send + 'static) {
    thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            with(line);
        }
    });
}
