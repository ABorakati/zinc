//! Other AI apps and this program: what a first start decides about them, and how the command they
//! started ends when the person turns them off (`zn_engine_ctl::ai_apps`).

use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use zn_base::util::library_location::{default_library_path, legacy_library_path};
use zn_base::util::platform_dirs::DirInput;
use zn_engine_ctl::{ai_apps, local_auth};
use zn_ui_state::backend::platform_config_dir;

/// How soon a waiting command notices that other AI apps were turned off.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// Turns other AI apps off if this is the first start of Zinc on this computer. `library` is the
/// library this start opens, if any.
pub(crate) fn settle_first_start(library: Option<&str>) {
    let used_before = || {
        let dirs = DirInput::default();
        let mut settings_dirs: Vec<PathBuf> =
            ["zotero-next-gpui", "zotero-next-gpui-rs", "zotero-next"]
                .into_iter()
                .filter_map(platform_config_dir)
                .collect();
        settings_dirs.extend(ai_apps::settings_file_path().parent().map(Path::to_owned));
        ai_apps::has_traces(&settings_dirs)
            || local_auth::load_token().is_some()
            || library.is_some_and(|path| Path::new(path).exists())
            || [default_library_path(&dirs), legacy_library_path(&dirs)]
                .iter()
                .any(|path| Path::new(path).exists())
            || zn_ui_settings::zinc_is_set_up_in_another_app()
    };
    if let Err(err) = ai_apps::first_start(&ai_apps::settings_file_path(), used_before) {
        log::warn!("zinc-gpui: could not save the setting for other AI apps: {err:#}");
    }
}

/// Requests from an AI app, line by line, which end once `allowed` says no. The end comes between
/// two requests, so work on the library is never cut off.
pub(crate) struct WhileAllowed<F> {
    lines: Receiver<io::Result<Vec<u8>>>,
    line: Vec<u8>,
    read: usize,
    allowed: F,
}

impl<F: Fn() -> bool> WhileAllowed<F> {
    pub(crate) fn stdin(allowed: F) -> Self {
        Self::new(|| io::stdin().lock(), allowed)
    }

    /// `input` is opened on a thread of its own, because reading it can wait for ever.
    fn new<R: BufRead>(input: impl FnOnce() -> R + Send + 'static, allowed: F) -> Self {
        // At most one request waits here; the others stay in the pipe.
        let (send, lines) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut input = input();
            loop {
                let mut line = Vec::new();
                let read = input.read_until(b'\n', &mut line);
                let ended = !matches!(read, Ok(n) if n > 0);
                if matches!(read, Ok(0)) || send.send(read.map(|_| line)).is_err() || ended {
                    return;
                }
            }
        });
        Self { lines, line: Vec::new(), read: 0, allowed }
    }
}

impl<F: Fn() -> bool> BufRead for WhileAllowed<F> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.read == self.line.len() {
            let next = self.lines.recv_timeout(CHECK_EVERY);
            if matches!(next, Err(RecvTimeoutError::Disconnected)) || !(self.allowed)() {
                return Ok(&[]);
            }
            if let Ok(line) = next {
                self.line = line?;
                self.read = 0;
            }
        }
        Ok(&self.line[self.read..])
    }

    fn consume(&mut self, amount: usize) {
        self.read += amount;
    }
}

impl<F: Fn() -> bool> Read for WhileAllowed<F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(out)?;
        self.consume(read);
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn next(requests: &mut impl BufRead) -> String {
        let mut line = String::new();
        requests.read_line(&mut line).unwrap();
        line
    }

    #[test]
    fn requests_pass_until_the_input_ends() {
        let mut requests = WhileAllowed::new(|| io::Cursor::new(b"one\n\ntwo\nlast"), || true);
        assert_eq!(next(&mut requests), "one\n");
        assert_eq!(next(&mut requests), "\n");
        assert_eq!(next(&mut requests), "two\n");
        assert_eq!(next(&mut requests), "last");
        assert_eq!(next(&mut requests), "");
    }

    #[test]
    fn turning_other_ai_apps_off_ends_waiting_and_queued_requests() {
        let allowed = Arc::new(AtomicBool::new(true));
        let is_allowed = {
            let allowed = allowed.clone();
            move || allowed.load(Ordering::SeqCst)
        };
        let mut requests =
            WhileAllowed::new(|| io::Cursor::new(b"one\ntwo\n"), is_allowed.clone());
        assert_eq!(next(&mut requests), "one\n");
        allowed.store(false, Ordering::SeqCst);
        assert_eq!(next(&mut requests), "", "a request that already waits is not answered");

        // An input that never says anything: the app is connected but idle.
        let (silent, _open) = io::pipe().unwrap();
        let mut requests = WhileAllowed::new(move || io::BufReader::new(silent), is_allowed);
        let started = std::time::Instant::now();
        assert_eq!(next(&mut requests), "");
        assert!(started.elapsed() < CHECK_EVERY * 3);
    }
}
