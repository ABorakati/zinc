//! Persistent rotating file logging, panic/crash marker capture, and `ZN_TRACE=1` startup/span tracing.
//!
//! All logs stay strictly local under `<app_config_dir>/logs/` (or `ZN_LOG_DIR` in tests):
//! - `zinc.log` (+ rotated `zinc.log.1` .. `zinc.log.3`, 2 MiB per file)
//! - `last-crash.log` (written synchronously by the panic hook with captured backtrace)
//! - `.running` (crash marker written on start, removed on clean exit)

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::platform;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ROTATED_FILES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousCrash {
    pub marker_info: String,
    pub crash_log: Option<String>,
}

struct FileSink {
    dir: PathBuf,
    path: PathBuf,
    writer: BufWriter<File>,
    written: u64,
}

impl FileSink {
    fn open(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let path = dir.join("zinc.log");
        let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if existing_len >= MAX_LOG_BYTES {
            rotate_logs(&dir);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir,
            path,
            writer: BufWriter::new(file),
            written,
        })
    }

    fn write_line(&mut self, line: &str, flush_now: bool) {
        let bytes = line.as_bytes();
        if self.written.saturating_add(bytes.len() as u64 + 1) >= MAX_LOG_BYTES {
            let _ = self.writer.flush();
            rotate_logs(&self.dir);
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&self.path)
            {
                self.writer = BufWriter::new(file);
                self.written = 0;
            }
        }
        if self.writer.write_all(bytes).is_ok() && self.writer.write_all(b"\n").is_ok() {
            self.written = self.written.saturating_add(bytes.len() as u64 + 1);
            if flush_now {
                let _ = self.writer.flush();
            }
        }
    }

    fn flush(&mut self) {
        let _ = self.writer.flush();
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum LogCommand {
    Write {
        line: String,
        flush_now: bool,
        level: Level,
        target: String,
        safe_msg: String,
        write_daily: bool,
    },
    Flush(std::sync::mpsc::SyncSender<()>),
}

/// Dedicated background file-writer thread so `Info`/`Warn` writes and disk flushes
/// (including Windows Defender scans) never block the UI thread.
#[cfg(not(target_arch = "wasm32"))]
struct AsyncLogWriter {
    tx: Mutex<std::sync::mpsc::Sender<LogCommand>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl AsyncLogWriter {
    fn spawn(mut sink: Option<FileSink>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<LogCommand>();
        let _ = std::thread::Builder::new()
            .name("zinc-log-writer".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        LogCommand::Write {
                            line,
                            flush_now,
                            level,
                            target,
                            safe_msg,
                            write_daily,
                        } => {
                            if let Some(sink) = sink.as_mut() {
                                sink.write_line(&line, flush_now);
                            }
                            if write_daily {
                                crate::daily_log::log_record_pre_redacted(
                                    level, &target, &safe_msg,
                                );
                            }
                        }
                        LogCommand::Flush(ack) => {
                            if let Some(sink) = sink.as_mut() {
                                sink.flush();
                            }
                            crate::daily_log::flush_global();
                            let _ = ack.send(());
                        }
                    }
                }
                if let Some(sink) = sink.as_mut() {
                    sink.flush();
                }
                crate::daily_log::flush_global();
            });
        Self { tx: Mutex::new(tx) }
    }

    fn send(&self, cmd: LogCommand) -> bool {
        self.tx.lock().ok().is_some_and(|tx| tx.send(cmd).is_ok())
    }

    fn flush_sync(&self) {
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
        if self.send(LogCommand::Flush(ack_tx)) {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

struct ZincLogger {
    file_level: LevelFilter,
    stderr_level: LevelFilter,
    #[cfg(not(target_arch = "wasm32"))]
    writer: Option<AsyncLogWriter>,
    #[cfg(target_arch = "wasm32")]
    sink: Mutex<Option<FileSink>>,
}

impl Log for ZincLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // `salsa` (used by `citeproc-rs`) emits hundreds of `info!` lines per citation preview.
        let target = metadata.target();
        if (target == "salsa" || target.starts_with("salsa::")) && metadata.level() > Level::Warn {
            return false;
        }
        // At `trace` it writes every request to the local server and to websites byte by byte, in
        // hexadecimal, where `redact_sensitive` cannot find keys and passwords.
        if target == "ureq_proto::util" {
            return false;
        }
        metadata.level() <= self.file_level || metadata.level() <= self.stderr_level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = utc_timestamp_iso8601();
        let raw_msg = format!("{}", record.args());
        let safe_msg = redact_sensitive(&raw_msg);
        let flush_now = record.level() <= Level::Warn;
        let line = format!(
            "{ts} {:<5} [{}] {safe_msg}",
            record.level(),
            record.target()
        );
        if record.level() <= self.stderr_level {
            eprintln!("[{} {}] {safe_msg}", record.level(), record.target());
        }
        if record.level() <= self.file_level {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if let Some(writer) = self.writer.as_ref() {
                    let is_error = record.level() == Level::Error;
                    let _ = writer.send(LogCommand::Write {
                        line,
                        flush_now,
                        level: record.level(),
                        target: record.target().to_owned(),
                        safe_msg,
                        write_daily: true,
                    });
                    if is_error {
                        writer.flush_sync();
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                if let Ok(mut guard) = self.sink.lock() {
                    if let Some(sink) = guard.as_mut() {
                        sink.write_line(&line, flush_now);
                    }
                }
                crate::daily_log::log_record_pre_redacted(record.level(), record.target(), &safe_msg);
            }
        }
    }

    fn flush(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(writer) = self.writer.as_ref() {
                writer.flush_sync();
                return;
            }
            crate::daily_log::flush_global();
        }
        #[cfg(target_arch = "wasm32")]
        {
            if let Ok(mut guard) = self.sink.lock() {
                if let Some(sink) = guard.as_mut() {
                    sink.flush();
                }
            }
            crate::daily_log::flush_global();
        }
    }
}

static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static LOGGER: OnceLock<ZincLogger> = OnceLock::new();
static PREVIOUS_CRASH: OnceLock<Option<PreviousCrash>> = OnceLock::new();
static TRACE_FLAG: OnceLock<bool> = OnceLock::new();

/// Process-monotonic start instant initialized at startup (or on first trace call).
pub fn process_start() -> Instant {
    *PROCESS_START.get_or_init(Instant::now)
}

/// Directory storing rotating log files (`zinc.log`, `last-crash.log`, `.running`).
pub fn log_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("ZN_LOG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    platform::app_config_dir().join("logs")
}

/// Path to the active log file (`logs/zinc.log`).
pub fn log_file_path() -> PathBuf {
    log_dir().join("zinc.log")
}

/// Returns true when `ZN_TRACE` is set to a truthy value (`1`, `true`, etc.).
pub fn trace_enabled() -> bool {
    *TRACE_FLAG.get_or_init(|| {
        std::env::var_os("ZN_TRACE").is_some_and(|v| {
            let s = v.to_string_lossy();
            !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false")
        })
    })
}

/// Parses `ZN_LOG` / `RUST_LOG` into a `LevelFilter`.
pub fn parse_log_level(raw: Option<&str>, default: LevelFilter) -> LevelFilter {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match s.to_ascii_lowercase().as_str() {
        "off" | "none" => LevelFilter::Off,
        "error" | "err" => LevelFilter::Error,
        "warn" | "warning" => LevelFilter::Warn,
        "info" => LevelFilter::Info,
        "debug" => LevelFilter::Debug,
        "trace" => LevelFilter::Trace,
        _ => default,
    }
}

/// Initializes rotating file logging, crash marker detection, and the panic/crash hook.
/// Safe to call multiple times (only the first call registers the global logger and panic hook).
pub fn init_logging() -> Option<PreviousCrash> {
    let _ = process_start();
    let dir = log_dir();

    let prev = PREVIOUS_CRASH
        .get_or_init(|| detect_and_mark_running(&dir))
        .clone();

    let env_level = std::env::var("ZN_LOG")
        .ok()
        .or_else(|| std::env::var("RUST_LOG").ok());
    let file_level = parse_log_level(env_level.as_deref(), LevelFilter::Info);
    let stderr_level = parse_log_level(env_level.as_deref(), LevelFilter::Warn);
    let max_level = if file_level >= stderr_level {
        file_level
    } else {
        stderr_level
    };

    let logger = LOGGER.get_or_init(|| {
        let sink = FileSink::open(dir.clone()).ok();
        ZincLogger {
            file_level,
            stderr_level,
            #[cfg(not(target_arch = "wasm32"))]
            writer: Some(AsyncLogWriter::spawn(sink)),
            #[cfg(target_arch = "wasm32")]
            sink: Mutex::new(sink),
        }
    });

    if log::set_logger(logger).is_ok() {
        log::set_max_level(max_level);
        crate::daily_log::init_global(dir.clone());
        install_panic_hook(dir);
        log::info!(
            target: "zinc::boot",
            "Zinc starting (pid={}, os={}/{}, log_level={:?})",
            std::process::id(),
            std::env::consts::OS,
            std::env::consts::ARCH,
            file_level
        );
    }

    prev
}

/// Returns information about a crash from the previous session, if `.running` was left behind.
pub fn previous_crash() -> Option<PreviousCrash> {
    PREVIOUS_CRASH.get().cloned().flatten()
}

/// Flushes logs and removes the `.running` crash marker on clean shutdown.
pub fn mark_clean_exit() {
    log::info!(
        target: "zinc::boot",
        "Zinc exiting cleanly after {}ms",
        process_start().elapsed().as_millis()
    );
    if let Some(logger) = LOGGER.get() {
        logger.flush();
    } else {
        crate::daily_log::flush_global();
    }
    let _ = fs::remove_file(log_dir().join(".running"));
}

/// RAII guard that removes `.running` and flushes logs when `main()` exits normally.
pub struct CleanExitGuard;

impl Drop for CleanExitGuard {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            mark_clean_exit();
        }
    }
}

/// Records a startup or runtime milestone (`[zn-t] <phase> <elapsed_ms>ms [detail]`).
/// Always logs to `zinc.log` at `info`, and mirrors to `stderr` when `ZN_TRACE=1`.
pub fn trace_mark(phase: &str, detail: &str) {
    let ms = process_start().elapsed().as_millis();
    if detail.is_empty() {
        if trace_enabled() {
            eprintln!("[zn-t] {phase} {ms}ms");
        }
        log::info!(target: "zinc::trace", "{phase} {ms}ms");
    } else {
        let safe_detail = redact_sensitive(detail);
        if trace_enabled() {
            eprintln!("[zn-t] {phase} {ms}ms {safe_detail}");
        }
        log::info!(target: "zinc::trace", "{phase} {ms}ms {safe_detail}");
    }
}

/// Scoped duration span that logs elapsed time and warns if `warn_threshold` is exceeded.
pub struct TraceSpan {
    phase: &'static str,
    detail: String,
    started: Instant,
    warn_threshold: Option<Duration>,
}

impl TraceSpan {
    pub fn start(phase: &'static str, detail: impl Into<String>) -> Self {
        Self {
            phase,
            detail: detail.into(),
            started: Instant::now(),
            warn_threshold: None,
        }
    }

    pub fn with_slow_warn(mut self, threshold: Duration) -> Self {
        self.warn_threshold = Some(threshold);
        self
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for TraceSpan {
    fn drop(&mut self) {
        let dur = self.started.elapsed();
        let slow = self.warn_threshold.is_some_and(|t| dur >= t);
        let trace_on = trace_enabled();
        let debug_on = log::log_enabled!(target: "zinc::trace", log::Level::Debug);
        if !slow && !trace_on && !debug_on {
            return;
        }
        let dur_ms = dur.as_millis();
        let total_ms = process_start().elapsed().as_millis();
        let suffix = if self.detail.is_empty() {
            String::new()
        } else {
            let safe_detail = redact_sensitive(&self.detail);
            if safe_detail.is_empty() {
                String::new()
            } else {
                format!(" {safe_detail}")
            }
        };
        if trace_on {
            eprintln!(
                "[zn-t] span:{} {}ms (t+{}ms){}",
                self.phase, dur_ms, total_ms, suffix
            );
        }
        if slow {
            log::warn!(
                target: "zinc::trace",
                "slow span {} took {}ms (t+{}ms){}",
                self.phase,
                dur_ms,
                total_ms,
                suffix
            );
        } else if debug_on {
            log::debug!(
                target: "zinc::trace",
                "span {} {}ms (t+{}ms){}",
                self.phase,
                dur_ms,
                total_ms,
                suffix
            );
        }
    }
}

/// Reads the last `max_lines` from `logs/zinc.log` (redacted for safe sharing in Diagnostic Report).
pub fn read_recent_logs(max_lines: usize) -> String {
    if let Some(logger) = LOGGER.get() {
        logger.flush();
    }
    read_recent_logs_in(&log_dir(), max_lines)
}

pub fn read_recent_logs_in(dir: &Path, max_lines: usize) -> String {
    let path = dir.join("zinc.log");
    let Ok(raw) = fs::read_to_string(&path) else {
        return String::new();
    };
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .map(|l| redact_sensitive(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads `logs/last-crash.log` if present (truncated and redacted).
pub fn read_last_crash() -> Option<String> {
    read_last_crash_in(&log_dir())
}

pub fn read_last_crash_in(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("last-crash.log")).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lines: Vec<&str> = trimmed.lines().take(40).collect();
    Some(redact_sensitive(&lines.join("\n")))
}

/// Redacts credentials, bearer tokens, API keys, and home-directory usernames from log text.
pub fn redact_sensitive(input: &str) -> String {
    let mut out = input.to_owned();

    // Redact Bearer tokens and common key=value secrets
    for marker in [
        "Bearer ",
        "bearer ",
        "Zotero-API-Key: ",
        "zotero-api-key: ",
        "?key=",
        "&key=",
        "api_key=",
        "apikey=",
        "access_token=",
        "refresh_token=",
        "oauth_token=",
        "password=",
    ] {
        let mut start = 0;
        while let Some(pos) = out[start..].find(marker) {
            let val_start = start + pos + marker.len();
            let val_end = out[val_start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';'))
                .map(|rel| val_start + rel)
                .unwrap_or(out.len());
            if val_end > val_start {
                out.replace_range(val_start..val_end, "[REDACTED]");
                start = val_start + "[REDACTED]".len();
            } else {
                start = val_start;
            }
        }
    }

    // Redact home directory path if present
    for env_key in ["USERPROFILE", "HOME"] {
        if let Ok(home) = std::env::var(env_key) {
            if home.len() >= 4 && out.contains(&home) {
                out = out.replace(&home, "~");
            }
        }
    }

    // Then the wider pass the daily log uses (assigned secrets, key-like strings, note fields).
    crate::daily_log::redact(&out)
}

fn detect_and_mark_running(dir: &Path) -> Option<PreviousCrash> {
    let _ = fs::create_dir_all(dir);
    let marker = dir.join(".running");
    let prev = if marker.is_file() {
        let marker_info = fs::read_to_string(&marker)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let crash_log = read_last_crash_in(dir);
        Some(PreviousCrash {
            marker_info,
            crash_log,
        })
    } else {
        None
    };

    let content = format!(
        "pid={} started={}\n",
        std::process::id(),
        utc_timestamp_iso8601()
    );
    let _ = fs::write(&marker, content);
    prev
}

fn rotate_logs(dir: &Path) {
    for idx in (1..MAX_ROTATED_FILES).rev() {
        let from = dir.join(format!("zinc.log.{idx}"));
        let to = dir.join(format!("zinc.log.{}", idx + 1));
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    let current = dir.join("zinc.log");
    let first = dir.join("zinc.log.1");
    if current.exists() {
        let _ = fs::rename(&current, &first);
    }
}

fn install_panic_hook(dir: PathBuf) {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let ts = utc_timestamp_iso8601();
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".into()
        };
        let bt = std::backtrace::Backtrace::force_capture();
        let report = redact_sensitive(&format!(
            "timestamp: {ts}\nthread: {thread_name}\nlocation: {location}\nmessage: {payload}\n\nbacktrace:\n{bt}\n"
        ));
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join("last-crash.log"), &report);
        if let Some(logger) = LOGGER.get() {
            let panic_line = format!(
                "{ts} ERROR [zinc::panic] thread={thread_name} at {location}: {}",
                redact_sensitive(&payload)
            );
            #[cfg(not(target_arch = "wasm32"))]
            {
                if let Some(writer) = logger.writer.as_ref() {
                    let _ = writer.send(LogCommand::Write {
                        line: panic_line,
                        flush_now: true,
                        level: Level::Error,
                        target: "zinc::panic".to_owned(),
                        safe_msg: String::new(),
                        write_daily: false,
                    });
                    writer.flush_sync();
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                if let Ok(mut guard) = logger.sink.lock() {
                    if let Some(sink) = guard.as_mut() {
                        sink.write_line(&panic_line, true);
                        sink.flush();
                    }
                }
            }
        }
        crate::daily_log::log_message(
            "fatal",
            "core",
            &format!("panic on thread {thread_name} at {location}: {payload}"),
        );
        prev_hook(info);
    }));
}

/// Formats current UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ` without pulling extra datetime crates.
pub fn utc_timestamp_iso8601() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// Formats `Level` cleanly for diagnostic summaries.
pub fn level_label(level: Level) -> &'static str {
    match level {
        Level::Error => "ERROR",
        Level::Warn => "WARN",
        Level::Info => "INFO",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zinc-telemetry-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn parse_log_level_handles_aliases_and_defaults() {
        assert_eq!(parse_log_level(None, LevelFilter::Info), LevelFilter::Info);
        assert_eq!(
            parse_log_level(Some("DEBUG"), LevelFilter::Info),
            LevelFilter::Debug
        );
        assert_eq!(
            parse_log_level(Some("warning"), LevelFilter::Info),
            LevelFilter::Warn
        );
        assert_eq!(
            parse_log_level(Some("off"), LevelFilter::Info),
            LevelFilter::Off
        );
        assert_eq!(
            parse_log_level(Some("bogus"), LevelFilter::Warn),
            LevelFilter::Warn
        );
    }

    #[test]
    fn a_key_in_the_address_of_a_request_is_not_logged() {
        let key = "0123456789abcdef0123456789abcdef";
        for line in [
            format!("POST /api/users/0/items?key={key}&limit=1"),
            format!("POST /api/users/0/items?limit=1&key={key} HTTP/1.1"),
            format!("zotero-api-key: {key}"),
        ] {
            let safe = redact_sensitive(&line);
            assert!(!safe.contains(key) && safe.contains("[REDACTED]"), "{safe}");
        }
        let logger = ZincLogger {
            #[cfg(not(target_arch = "wasm32"))]
            writer: None,
            file_level: LevelFilter::Trace,
            stderr_level: LevelFilter::Trace,
        };
        let metadata = |target| Metadata::builder().target(target).level(Level::Trace).build();
        assert!(logger.enabled(&metadata("zn_services")));
        assert!(!logger.enabled(&metadata("ureq_proto::util")), "the bytes of requests");
    }

    #[test]
    fn redact_sensitive_strips_tokens_keys_and_passwords() {
        let raw = "Authorization: Bearer secret_tok_12345 url=https://x.test?api_key=abc999&password=pw1";
        let red = redact_sensitive(raw);
        assert!(!red.contains("secret_tok_12345"));
        assert!(!red.contains("abc999"));
        assert!(!red.contains("pw1"));
        assert!(red.contains("Bearer [REDACTED]"));
        assert!(red.contains("api_key=[REDACTED]"));
        assert!(red.contains("password=[REDACTED]"));
    }

    #[test]
    fn crash_marker_detects_unclean_previous_session() {
        let dir = temp_log_dir("crash");
        // First start: clean
        assert!(detect_and_mark_running(&dir).is_none());
        assert!(dir.join(".running").is_file());
        // Simulate crash log left behind without clean exit
        fs::write(dir.join("last-crash.log"), "message: test panic\n").unwrap();
        let prev = detect_and_mark_running(&dir).expect("should detect previous crash");
        assert!(prev.marker_info.contains("pid="));
        assert!(prev.crash_log.unwrap().contains("test panic"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_sink_writes_rotates_and_reads_recent_lines() {
        let dir = temp_log_dir("rotate");
        let mut sink = FileSink::open(dir.clone()).unwrap();
        sink.write_line("line 1 Bearer secret_abc", false);
        sink.write_line("line 2 ok", false);
        sink.flush();

        let tail = read_recent_logs_in(&dir, 5);
        assert!(tail.contains("line 1 Bearer [REDACTED]"));
        assert!(tail.contains("line 2 ok"));

        rotate_logs(&dir);
        assert!(dir.join("zinc.log.1").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logger_filters_noisy_salsa_logs_below_warn() {
        let logger = ZincLogger {
            file_level: LevelFilter::Trace,
            stderr_level: LevelFilter::Warn,
            #[cfg(not(target_arch = "wasm32"))]
            writer: None,
            #[cfg(target_arch = "wasm32")]
            sink: Mutex::new(None),
        };
        let meta = |level: Level, target: &'static str| {
            log::Metadata::builder().level(level).target(target).build()
        };

        assert!(!logger.enabled(&meta(Level::Trace, "salsa::derived::slot")));
        assert!(!logger.enabled(&meta(Level::Debug, "salsa::derived::slot")));
        assert!(!logger.enabled(&meta(Level::Info, "salsa::derived::slot")));
        assert!(!logger.enabled(&meta(Level::Info, "salsa")));

        assert!(logger.enabled(&meta(Level::Warn, "salsa::derived::slot")));
        assert!(logger.enabled(&meta(Level::Error, "salsa::derived::slot")));
        assert!(logger.enabled(&meta(Level::Warn, "salsa")));
        assert!(logger.enabled(&meta(Level::Error, "salsa")));

        assert!(logger.enabled(&meta(Level::Info, "zinc::boot")));
        assert!(logger.enabled(&meta(Level::Debug, "zn_cite_runtime")));
    }

    #[test]
    fn utc_timestamp_is_valid_iso8601() {
        let ts = utc_timestamp_iso8601();
        assert_eq!(ts.len(), 24);
        assert!(ts.ends_with('Z'));
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[10..11], "T");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn async_log_writer_writes_and_flushes_on_background_thread() {
        let dir = temp_log_dir("async-writer");
        let sink = FileSink::open(dir.clone()).unwrap();
        let writer = AsyncLogWriter::spawn(Some(sink));
        assert!(writer.send(LogCommand::Write {
            line: "2026-01-01T00:00:00.000Z INFO  [test] async info".to_owned(),
            flush_now: false,
            level: Level::Info,
            target: "test".to_owned(),
            safe_msg: "async info".to_owned(),
            write_daily: false,
        }));
        assert!(writer.send(LogCommand::Write {
            line: "2026-01-01T00:00:00.001Z WARN  [test] async warn".to_owned(),
            flush_now: true,
            level: Level::Warn,
            target: "test".to_owned(),
            safe_msg: "async warn".to_owned(),
            write_daily: false,
        }));
        writer.flush_sync();
        let tail = read_recent_logs_in(&dir, 10);
        assert!(tail.contains("async info"));
        assert!(tail.contains("async warn"));
        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trace_span_fast_path_drops_silently_with_sensitive_detail() {
        let span = TraceSpan::start(
            "test::fast_sensitive",
            "Authorization: Bearer secret_tok_12345 api_key=abc999",
        );
        drop(span);

        let span_under_threshold = TraceSpan::start(
            "test::fast_threshold",
            "password=should_not_be_redacted_on_fast_path",
        )
        .with_slow_warn(Duration::from_secs(3600));
        drop(span_under_threshold);
    }

    #[test]
    fn trace_span_slow_threshold_drops_without_panic() {
        let slow_with_detail = TraceSpan::start(
            "test::slow_detail",
            "Authorization: Bearer secret_tok_12345",
        )
        .with_slow_warn(Duration::ZERO);
        let _ = slow_with_detail.elapsed();
        drop(slow_with_detail);

        let slow_empty =
            TraceSpan::start("test::slow_empty", "").with_slow_warn(Duration::ZERO);
        drop(slow_empty);
    }
}
