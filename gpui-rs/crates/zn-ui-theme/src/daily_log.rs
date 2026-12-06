//! Daily JSON log: one file per day, old files pruned, secrets removed before anything is written
//! (`core/src/log.ts`).
//!
//! - File: `<log dir>/zotero-next-YYYY-MM-DD.log` (the day is the UTC day). One JSON object per line:
//!   `{"time","level","area","message","version","build","os","ctx"}`.
//! - Keep: files dated 14 or more days before today are deleted (checked once per day).
//! - Size: a file that would pass 5 MB is renamed `zotero-next-YYYY-MM-DD.old.log` (replacing an older
//!   one) and a fresh file starts, so one day takes at most about 10 MB.
//! - Privacy: [`redact`] runs on every message before it is written and again when logs are read
//!   for a report. It removes API keys, tokens, passwords, cookies, long key-like strings, note and
//!   title fields and the person's user folder. It is safe to run twice on the same text.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::{Captures, Regex};
use serde_json::{json, Value};

/// Days of logs kept (today counts as the first day).
pub const KEEP_DAYS: i64 = 14;
/// A day's file is rolled to `.old.log` before it passes this size.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Longest message kept in one record.
pub const MAX_MESSAGE_CHARS: usize = 4000;

/// File name stem of every daily log file.
pub const FILE_PREFIX: &str = "zotero-next-";

/// The areas a record can belong to.
pub const LOG_AREAS: [&str; 10] = [
    "ui",
    "core",
    "reader",
    "sync",
    "websync",
    "translate",
    "bbt",
    "worker",
    "word",
    "update",
];

// ------------------------------------------------------------------------------------------ dates

/// Days since 1970-01-01 for a calendar date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Calendar date `(year, month, day)` for days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD` for days since 1970-01-01.
pub fn day_string(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 for a `YYYY-MM-DD` text (`None` when it is not a real date).
pub fn parse_day(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Reject 31 February and the like: the date must survive the round trip.
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

/// Whole days since 1970-01-01 now (UTC).
pub fn today_days() -> i64 {
    unix_secs_now().div_euclid(86_400)
}

fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ------------------------------------------------------------------------------------- redaction

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("log redaction pattern is valid")
}

static HOME_PATH_RE: LazyLock<Regex> = LazyLock::new(|| re(r#"(?i)\b[A-Za-z]:(?:\\\\|\\|/)+Users(?:\\\\|\\|/)+[^\\/\s"'<>|:*?]+"#));

static BEARER_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{8,}"));

static ASSIGNED_RE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?i)\b(authorization|zotero-api-key|x-api-key|api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|auth[_-]?token|token|secret|client[_-]?secret|password|passwd|pwd|cookie|set-cookie|session[_-]?id)(["']?\s*[:=]\s*)(["']?)([^"'\s,;&}\]]+)"#,
        )
    });

static QUERY_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?i)([?&](?:key|api_?key|apikey|token|access_token|auth|password|secret|sig|signature)=)[^&\s"']+"#,
        )
    });

static PREFIXED_RE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"\b(?:(?:sk|pk|rk)-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
        )
    });

static CONTENT_FIELDS_RE: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r#"(?i)("(?:title|shortTitle|note|abstractNote|abstract|extra|content|text|html|body|fulltext)"\s*:\s*)"(?:[^"\\]|\\.)*""#,
        )
    });

static KEYLIKE_RE: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z0-9_+=-]{24,}"));

/// Every spelling of a home folder: as given, with forward slashes, with doubled backslashes.
fn home_regex(home: &str) -> Option<Regex> {
    if home.len() <= 3 {
        return None;
    }
    let fwd = home.replace('\\', "/");
    let doubled = home.replace('\\', "\\\\");
    let mut variants = vec![home.to_owned(), fwd, doubled];
    variants.sort();
    variants.dedup();
    variants.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let alt = variants
        .iter()
        .map(|v| regex::escape(v))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!("(?i){alt}")).ok()
}

static ENV_HOME_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let mut all: Vec<String> = Vec::new();
    for key in ["USERPROFILE", "HOME"] {
        if let Ok(h) = std::env::var(key) {
            let h = h.trim().to_owned();
            if h.len() > 3 {
                all.push(h.replace('\\', "/"));
                all.push(h.replace('\\', "\\\\"));
                all.push(h);
            }
        }
    }
    all.sort();
    all.dedup();
    if all.is_empty() {
        return None;
    }
    // Longest first, so the longest spelling wins.
    all.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let alt = all
        .iter()
        .map(|v| regex::escape(v))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!("(?i){alt}")).ok()
});

/// Remove what must not be kept in a log: secrets, key-like strings, note and title fields and
/// the user's folder. Running it twice gives the same text as running it once.
pub fn redact(text: &str) -> String {
    redact_with_home(text, None)
}

/// [`redact`] that also replaces `home` (a folder other than the one the system reports).
pub fn redact_with_home(text: &str, home: Option<&str>) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut s = text.to_owned();
    if let Some(extra) = home.and_then(home_regex) {
        s = extra.replace_all(&s, "%USERPROFILE%").into_owned();
    }
    if let Some(r) = ENV_HOME_RE.as_ref() {
        s = r.replace_all(&s, "%USERPROFILE%").into_owned();
    }
    s = HOME_PATH_RE.replace_all(&s, "%USERPROFILE%").into_owned();
    s = BEARER_RE.replace_all(&s, "$1 [REDACTED]").into_owned();
    s = ASSIGNED_RE
        .replace_all(&s, |c: &Captures<'_>| {
            let value = &c[4];
            // Already removed, or the scheme word of an `Authorization: Bearer ...` header (the
            // token after it was removed above).
            if value.starts_with("[REDACTED")
                || value.eq_ignore_ascii_case("bearer")
                || value.eq_ignore_ascii_case("basic")
            {
                return c[0].to_owned();
            }
            format!("{}{}{}[REDACTED]", &c[1], &c[2], &c[3])
        })
        .into_owned();
    s = QUERY_SECRET_RE
        .replace_all(&s, "$1[REDACTED]")
        .into_owned();
    s = PREFIXED_RE.replace_all(&s, "[REDACTED-KEY]").into_owned();
    s = CONTENT_FIELDS_RE
        .replace_all(&s, "$1\"[REDACTED]\"")
        .into_owned();
    s = KEYLIKE_RE
        .replace_all(&s, |c: &Captures<'_>| {
            let m = &c[0];
            let digit = m.bytes().any(|b| b.is_ascii_digit());
            let letter = m.bytes().any(|b| b.is_ascii_alphabetic());
            if digit && letter {
                "[REDACTED-KEY]".to_owned()
            } else {
                m.to_owned()
            }
        })
        .into_owned();
    s
}

// -------------------------------------------------------------------------------------- records

/// Cut `s` to at most `max` characters, saying how many were dropped.
pub fn clip(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_owned();
    }
    let kept: String = s.chars().take(max).collect();
    format!("{kept}... [{} more characters]", count - max)
}

/// The area a `log` target belongs to (`zn_ui_*` is the interface, sync crates are `sync`, ...).
pub fn area_for_target(target: &str) -> &'static str {
    let t = target.to_ascii_lowercase();
    if t.contains("websync") || t.contains("web_sync") {
        "websync"
    } else if t.contains("sync") {
        "sync"
    } else if t.contains("reader") || t.contains("pdf") {
        "reader"
    } else if t.contains("translat") {
        "translate"
    } else if t.contains("bbt") {
        "bbt"
    } else if t.contains("update") {
        "update"
    } else if t.contains("word") {
        "word"
    } else if t.contains("plugin") || t.contains("worker") {
        "worker"
    } else if t.starts_with("zn_ui") || t.starts_with("zinc::ui") || t.starts_with("zn_gpui") {
        "ui"
    } else {
        "core"
    }
}

/// `trace`, `debug` and `info`/`warn`/`error` as the file's level words.
pub fn level_word(level: log::Level) -> &'static str {
    match level {
        log::Level::Error => "error",
        log::Level::Warn => "warn",
        log::Level::Info => "info",
        log::Level::Debug | log::Level::Trace => "debug",
    }
}

fn os_text() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// One record as a single JSON line. The message is redacted and cut to [`MAX_MESSAGE_CHARS`].
pub fn build_record(
    time_iso: &str,
    level: &str,
    area: &str,
    message: &str,
    ctx: Option<Value>,
) -> String {
    let safe = redact(message);
    build_record_pre_redacted(time_iso, level, area, &safe, ctx)
}

/// One record as a single JSON line whose `safe_message` has already passed through [`redact`].
/// The message is still cut to [`MAX_MESSAGE_CHARS`], and any `ctx` is redacted.
pub fn build_record_pre_redacted(
    time_iso: &str,
    level: &str,
    area: &str,
    safe_message: &str,
    ctx: Option<Value>,
) -> String {
    let mut rec = json!({
        "time": time_iso,
        "level": level,
        "area": area,
        "message": clip(safe_message, MAX_MESSAGE_CHARS),
        "version": env!("CARGO_PKG_VERSION"),
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "os": os_text(),
    });
    if let (Some(ctx), Some(obj)) = (ctx, rec.as_object_mut()) {
        // Redact the context as text, so a secret in any value is caught.
        let text = redact(&ctx.to_string());
        let safe = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
        obj.insert("ctx".to_owned(), safe);
    }
    rec.to_string()
}

// -------------------------------------------------------------------------------------- files

/// The file name of a day's log: `zotero-next-YYYY-MM-DD.log` (`.old.log` for the rolled one).
pub fn file_name(day: &str, old: bool) -> String {
    if old {
        format!("{FILE_PREFIX}{day}.old.log")
    } else {
        format!("{FILE_PREFIX}{day}.log")
    }
}

/// `(day, is_old)` for a daily log file name, `None` for any other file.
pub fn parse_file_name(name: &str) -> Option<(String, bool)> {
    let rest = name.strip_prefix(FILE_PREFIX)?;
    let day = rest.get(0..10)?;
    parse_day(day)?;
    match rest.get(10..)? {
        ".log" => Some((day.to_owned(), false)),
        ".old.log" => Some((day.to_owned(), true)),
        _ => None,
    }
}

/// Daily log files in `dir`, oldest first (a day's `.old.log` before its current file).
pub fn list_log_files(dir: &Path) -> Vec<(PathBuf, String, bool)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, String, bool)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (day, old) = parse_file_name(&name)?;
            Some((e.path(), day, old))
        })
        .collect();
    files.sort_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)));
    files
}

/// Delete daily log files dated `keep_days` or more days before `today` (days since 1970-01-01).
/// Returns the deleted file names. Never fails: a file that cannot be deleted stays.
pub fn prune_logs(dir: &Path, today: i64, keep_days: i64) -> Vec<String> {
    let mut deleted = Vec::new();
    for (path, day, _old) in list_log_files(dir) {
        let Some(days) = parse_day(&day) else {
            continue;
        };
        if today - days >= keep_days && fs::remove_file(&path).is_ok() {
            if let Some(name) = path.file_name() {
                deleted.push(name.to_string_lossy().into_owned());
            }
        }
    }
    deleted
}

/// Appends records to the current day's file, rolls it at the size cap and prunes once a day.
pub struct DailyLog {
    dir: PathBuf,
    max_bytes: u64,
    keep_days: i64,
    state: Mutex<WriterState>,
}

#[derive(Default)]
struct WriterState {
    /// The day `written` and `writer` belong to.
    day: String,
    /// Path to `day`'s active log file.
    path: PathBuf,
    /// Cached buffered writer for `path` (reopened on day rollover, rotation, or I/O error).
    writer: Option<BufWriter<File>>,
    /// Bytes written to that day's file (including buffered bytes).
    written: u64,
    pruned_day: String,
}

impl DailyLog {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_bytes: MAX_FILE_BYTES,
            keep_days: KEEP_DAYS,
            state: Mutex::new(WriterState::default()),
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn with_keep_days(mut self, keep_days: i64) -> Self {
        self.keep_days = keep_days;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Append one record line to the file of the day that contains `days` (days since 1970-01-01),
    /// flushing the underlying buffer so the record is immediately visible on disk.
    pub fn append_on_day(&self, days: i64, line: &str) -> std::io::Result<()> {
        self.append_on_day_with_flush(days, line, true)
    }

    /// Append one record line to today's file, flushing immediately.
    pub fn append(&self, line: &str) -> std::io::Result<()> {
        self.append_on_day_with_flush(today_days(), line, true)
    }

    /// Flush any buffered lines to disk.
    pub fn flush(&self) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(w) = st.writer.as_mut() {
                let _ = w.flush();
            }
        }
    }

    fn append_with_flush(&self, line: &str, flush_now: bool) -> std::io::Result<()> {
        self.append_on_day_with_flush(today_days(), line, flush_now)
    }

    fn append_on_day_with_flush(
        &self,
        days: i64,
        line: &str,
        flush_now: bool,
    ) -> std::io::Result<()> {
        let day = day_string(days);
        let Ok(mut st) = self.state.lock() else {
            return Ok(());
        };
        if st.day != day {
            if let Some(mut w) = st.writer.take() {
                let _ = w.flush();
            }
            fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(file_name(&day, false));
            st.written = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            st.day = day.clone();
            st.path = path;
        }
        if st.pruned_day != day {
            st.pruned_day = day.clone();
            let _ = prune_logs(&self.dir, days, self.keep_days);
        }
        let bytes = line.len() as u64 + 1;
        if st.written > 0 && st.written.saturating_add(bytes) > self.max_bytes {
            if let Some(mut w) = st.writer.take() {
                let _ = w.flush();
            }
            let old = self.dir.join(file_name(&day, true));
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&st.path, &old);
            st.written = 0;
        }
        if st.writer.is_none() {
            fs::create_dir_all(&self.dir)?;
            let f = OpenOptions::new().create(true).append(true).open(&st.path)?;
            st.written = f.metadata().map(|m| m.len()).unwrap_or(0);
            st.writer = Some(BufWriter::new(f));
        }
        let write_result = if let Some(w) = st.writer.as_mut() {
            w.write_all(line.as_bytes())
                .and_then(|()| w.write_all(b"\n"))
                .and_then(|()| if flush_now { w.flush() } else { Ok(()) })
        } else {
            Ok(())
        };
        if write_result.is_err() {
            // Reopen once in case the file or directory was removed externally.
            st.writer = None;
            fs::create_dir_all(&self.dir)?;
            let f = OpenOptions::new().create(true).append(true).open(&st.path)?;
            st.written = f.metadata().map(|m| m.len()).unwrap_or(0);
            let mut w = BufWriter::new(f);
            w.write_all(line.as_bytes())?;
            w.write_all(b"\n")?;
            if flush_now {
                w.flush()?;
            }
            st.writer = Some(w);
        }
        st.written = st.written.saturating_add(bytes);
        Ok(())
    }
}

// ----------------------------------------------------------------------------------- the app log

static GLOBAL: OnceLock<DailyLog> = OnceLock::new();

/// Start writing daily log files into `dir`. The first call wins; later calls do nothing.
pub fn init_global(dir: PathBuf) {
    let _ = GLOBAL.get_or_init(|| DailyLog::new(dir));
}

fn should_flush_level(level: &str) -> bool {
    matches!(level, "warn" | "error" | "fatal")
}

/// Write one record to the app's daily log (nothing happens before [`init_global`]).
pub fn log_message(level: &str, area: &str, message: &str) {
    let Some(log) = GLOBAL.get() else {
        return;
    };
    let line = build_record(
        &crate::telemetry::utc_timestamp_iso8601(),
        level,
        area,
        message,
        None,
    );
    let _ = log.append_with_flush(&line, should_flush_level(level));
}

/// Flush the app's daily log buffer to disk (no-op before [`init_global`]).
pub fn flush_global() {
    if let Some(log) = GLOBAL.get() {
        log.flush();
    }
}

/// Write whatever the logger has buffered to disk.
pub fn flush_logs() {
    log::logger().flush();
    flush_global();
}

/// Write a `log` crate record to the app's daily log.
pub fn log_record(level: log::Level, target: &str, message: &str) {
    log_message(level_word(level), area_for_target(target), message);
}

/// Write a `log` crate record whose `safe_message` has already been redacted, avoiding a second
/// regex pass when called from [`crate::telemetry`].
pub(crate) fn log_record_pre_redacted(level: log::Level, target: &str, safe_message: &str) {
    let Some(log) = GLOBAL.get() else {
        return;
    };
    let line = build_record_pre_redacted(
        &crate::telemetry::utc_timestamp_iso8601(),
        level_word(level),
        area_for_target(target),
        safe_message,
        None,
    );
    let _ = log.append_with_flush(&line, level <= log::Level::Warn);
}

// ---------------------------------------------------------------------------------------- reading

/// What [`read_recent_logs`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentLogs {
    /// The newest lines, oldest first, redacted again.
    pub lines: Vec<String>,
    /// How many lines the files of those days hold.
    pub total: usize,
    /// The files that were read.
    pub files: Vec<String>,
}

/// The last `days` days of log lines (today is day 1), oldest first and redacted again, at most
/// `max_lines` of the newest.
pub fn read_recent_logs(dir: &Path, days: i64, max_lines: usize, today: i64) -> RecentLogs {
    let mut out = RecentLogs::default();
    let oldest = today - (days.max(1) - 1);
    let mut all: Vec<String> = Vec::new();
    for (path, day, _old) in list_log_files(dir) {
        if parse_day(&day).is_none_or(|d| d < oldest) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(name) = path.file_name() {
            out.files.push(name.to_string_lossy().into_owned());
        }
        all.extend(
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_owned),
        );
    }
    out.total = all.len();
    let start = all.len().saturating_sub(max_lines);
    out.lines = all[start..].iter().map(|l| redact(l)).collect();
    out
}

// ---------------------------------------------------------------------------------------- report

/// Counts and the newest distinct error messages of JSON log lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrorSummary {
    pub errors: usize,
    pub warnings: usize,
    pub fatal: usize,
    /// Errors and fatal errors per area, by area name.
    pub by_area: std::collections::BTreeMap<String, usize>,
    /// `time [area] first line of the message`, newest first.
    pub recent: Vec<String>,
}

/// Count the levels in JSON log lines and list the `recent` newest distinct errors.
pub fn summarize_errors(lines: &[String], recent: usize) -> ErrorSummary {
    let mut sum = ErrorSummary::default();
    let parsed: Vec<Option<Value>> = lines
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    for rec in parsed.iter().flatten() {
        let area = rec.get("area").and_then(Value::as_str).unwrap_or("?");
        match rec.get("level").and_then(Value::as_str) {
            Some("warn") => sum.warnings += 1,
            Some(level @ ("error" | "fatal")) => {
                if level == "fatal" {
                    sum.fatal += 1;
                } else {
                    sum.errors += 1;
                }
                *sum.by_area.entry(area.to_owned()).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    let mut seen = std::collections::HashSet::new();
    for rec in parsed.iter().rev().flatten() {
        if sum.recent.len() >= recent {
            break;
        }
        let level = rec.get("level").and_then(Value::as_str);
        if !matches!(level, Some("error" | "fatal")) {
            continue;
        }
        let area = rec.get("area").and_then(Value::as_str).unwrap_or("?");
        let message = rec.get("message").and_then(Value::as_str).unwrap_or("");
        if seen.insert(format!("{area}|{message}")) {
            let time = rec.get("time").and_then(Value::as_str).unwrap_or("");
            let first: String = message.lines().next().unwrap_or("").chars().take(160).collect();
            sum.recent.push(format!("{time} [{area}] {first}"));
        }
    }
    sum
}

/// The text of a problem report: a header of facts, the error summary, then the log lines.
/// Everything is redacted here.
pub fn format_report(facts: &[(String, String)], lines: &[String], total: usize) -> String {
    let sum = summarize_errors(lines, 5);
    let mut out: Vec<String> = vec!["Zinc problem report".to_owned(), String::new()];
    for (k, v) in facts {
        out.push(format!("{k}: {}", if v.is_empty() { "unknown" } else { v.as_str() }));
    }
    out.push(String::new());
    out.push(format!(
        "Errors in this log: {} error, {} fatal, {} warning",
        sum.errors, sum.fatal, sum.warnings
    ));
    let areas = sum
        .by_area
        .iter()
        .map(|(a, n)| format!("{a} {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    if !areas.is_empty() {
        out.push(format!("By area: {areas}"));
    }
    if !sum.recent.is_empty() {
        out.push("Most recent errors:".to_owned());
        out.extend(sum.recent.iter().map(|r| format!("  {r}")));
    }
    out.push(String::new());
    out.push(if lines.len() < total {
        format!("Log lines (the last {} of {total}):", lines.len())
    } else {
        format!("Log lines ({}):", lines.len())
    });
    out.extend(lines.iter().cloned());
    redact(&out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zinc-daily-log-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn dates_round_trip() {
        let d = days_from_civil(2026, 12, 4);
        assert_eq!(civil_from_days(d), (2026, 12, 4));
        assert_eq!(day_string(d), "2026-12-04");
        assert_eq!(parse_day("2026-12-04"), Some(d));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(parse_day("2026-02-31"), None);
        assert_eq!(parse_day("2026-1-04"), None);
    }

    #[test]
    fn redaction_removes_secrets_and_keeps_plain_text() {
        let raw = concat!(
            "GET /api/items/ABCD1234/children Authorization: Bearer abcdef1234567890 ",
            "Zotero-API-Key: k9J2xQ8mZp7LwR4tYv6NbC3d ",
            "https://x.test/?key=hunter2&q=zebra ",
            "ghp_abcdefghij0123456789abcd ",
            "{\"title\":\"My private paper\",\"itemType\":\"book\"} ",
            "password=pw1 cookie: session=abc123 ",
            "C:\\Users\\alice\\Documents\\paper.pdf ",
            "token_like_value_AbC123dEf456GhI789jKl0 plain words only"
        );
        let red = redact(raw);
        for secret in [
            "abcdef1234567890",
            "k9J2xQ8mZp7LwR4tYv6NbC3d",
            "hunter2",
            "ghp_abcdefghij0123456789abcd",
            "My private paper",
            "pw1",
            "abc123",
            "alice",
            "AbC123dEf456GhI789jKl0",
        ] {
            assert!(!red.contains(secret), "{secret} survived in: {red}");
        }
        assert!(red.contains("Bearer [REDACTED]"), "{red}");
        assert!(red.contains("/api/items/ABCD1234/children"), "{red}");
        assert!(red.contains("q=zebra"), "{red}");
        assert!(red.contains("%USERPROFILE%"), "{red}");
        assert!(red.contains("\"itemType\":\"book\""), "{red}");
        assert!(red.contains("plain words only"), "{red}");
    }

    #[test]
    fn redaction_is_idempotent() {
        let raw = "Authorization: Bearer abcdef1234567890 api_key=abc999&password=pw1 ghp_abcdefghij0123456789abcd";
        let once = redact(raw);
        assert_eq!(redact(&once), once);
    }

    #[test]
    fn redaction_replaces_the_given_home_folder_in_every_spelling() {
        let red = redact_with_home(
            "opened D:\\Work\\bob\\lib.sqlite and D:/Work/bob/lib.sqlite",
            Some("D:\\Work\\bob"),
        );
        assert!(!red.contains("bob"), "{red}");
        assert_eq!(red.matches("%USERPROFILE%").count(), 2, "{red}");
    }

    #[test]
    fn record_is_one_json_line_with_redacted_message() {
        let line = build_record(
            "2026-12-04T10:00:00.000Z",
            "error",
            "sync",
            "failed with token=abcdefgh12345678\nsecond line",
            Some(json!({"path": "/api/items", "api_key": "sk-1234567890abcdefghij"})),
        );
        assert!(!line.contains('\n'));
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["level"], "error");
        assert_eq!(v["area"], "sync");
        assert!(!v["message"].as_str().unwrap().contains("abcdefgh12345678"));
        assert!(v["message"].as_str().unwrap().contains("second line"));
        assert!(!line.contains("sk-1234567890abcdefghij"));
        assert_eq!(v["ctx"]["path"], "/api/items");
    }

    #[test]
    fn writer_makes_one_file_per_day_and_prunes_old_ones() {
        let dir = temp_dir("prune");
        let today = days_from_civil(2026, 12, 4);
        for age in [0, 1, 13, 14, 20] {
            let day = day_string(today - age);
            fs::write(dir.join(file_name(&day, false)), "{}\n").unwrap();
        }
        let day_old = day_string(today - 15);
        fs::write(dir.join(file_name(&day_old, true)), "{}\n").unwrap();
        fs::write(dir.join("zinc.log"), "keep me\n").unwrap();

        let log = DailyLog::new(dir.clone());
        log.append_on_day(today, "{\"a\":1}").unwrap();

        let names: Vec<String> = list_log_files(&dir)
            .into_iter()
            .map(|(p, _, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(names.contains(&file_name(&day_string(today), false)));
        assert!(names.contains(&file_name(&day_string(today - 13), false)));
        assert!(!names.contains(&file_name(&day_string(today - 14), false)));
        assert!(dir.join("zinc.log").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writer_rolls_a_full_file_to_old_log() {
        let dir = temp_dir("roll");
        let today = days_from_civil(2026, 12, 4);
        let log = DailyLog::new(dir.clone()).with_max_bytes(40);
        log.append_on_day(today, "{\"n\":\"first line of the day\"}")
            .unwrap();
        log.append_on_day(today, "{\"n\":\"second line of the day\"}")
            .unwrap();
        let day = day_string(today);
        let old = fs::read_to_string(dir.join(file_name(&day, true))).unwrap();
        let cur = fs::read_to_string(dir.join(file_name(&day, false))).unwrap();
        assert!(old.contains("first line"));
        assert!(cur.contains("second line"));
        assert!(!cur.contains("first line"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_logs_cover_the_asked_days_and_are_redacted_again() {
        let dir = temp_dir("read");
        let today = days_from_civil(2026, 12, 4);
        fs::write(
            dir.join(file_name(&day_string(today - 5), false)),
            "{\"message\":\"too old\"}\n",
        )
        .unwrap();
        fs::write(
            dir.join(file_name(&day_string(today - 1), false)),
            "{\"message\":\"yesterday\"}\n",
        )
        .unwrap();
        fs::write(
            dir.join(file_name(&day_string(today), false)),
            "{\"message\":\"password=hunter2xx\"}\n{\"message\":\"later\"}\n",
        )
        .unwrap();
        let r = read_recent_logs(&dir, 2, 2, today);
        assert_eq!(r.total, 3);
        assert_eq!(r.lines.len(), 2);
        assert!(r.lines[0].contains("[REDACTED]"));
        assert!(!r.lines[0].contains("hunter2xx"));
        assert!(r.lines[1].contains("later"));
        assert_eq!(r.files.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_names_parse_only_for_daily_logs() {
        assert_eq!(
            parse_file_name("zotero-next-2026-12-04.log"),
            Some(("2026-12-04".to_owned(), false))
        );
        assert_eq!(
            parse_file_name("zotero-next-2026-12-04.old.log"),
            Some(("2026-12-04".to_owned(), true))
        );
        assert_eq!(parse_file_name("zinc.log"), None);
        assert_eq!(parse_file_name("zotero-next-2026-13-04.log"), None);
        assert_eq!(parse_file_name("zotero-next-2026-12-04.txt"), None);
    }

    #[test]
    fn report_counts_levels_and_lists_the_newest_distinct_errors() {
        let lines: Vec<String> = [
            r#"{"time":"t1","level":"error","area":"sync","message":"boom one"}"#,
            r#"{"time":"t2","level":"warn","area":"ui","message":"careful"}"#,
            r#"{"time":"t3","level":"error","area":"sync","message":"boom one"}"#,
            r#"{"time":"t4","level":"fatal","area":"core","message":"panic token=abcdefgh12345678\nmore"}"#,
            "not json",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let sum = summarize_errors(&lines, 5);
        assert_eq!((sum.errors, sum.fatal, sum.warnings), (2, 1, 1));
        assert_eq!(sum.by_area.get("sync"), Some(&2));
        assert_eq!(sum.recent.len(), 2, "{:?}", sum.recent);
        assert!(sum.recent[0].starts_with("t4 [core] panic"));

        let facts = vec![("Version".to_owned(), "1.2.3".to_owned()), ("OS".to_owned(), String::new())];
        let report = format_report(&facts, &lines, 9);
        assert!(report.contains("Version: 1.2.3"));
        assert!(report.contains("OS: unknown"));
        assert!(report.contains("Errors in this log: 2 error, 1 fatal, 1 warning"));
        assert!(report.contains("Log lines (the last 5 of 9):"));
        assert!(!report.contains("abcdefgh12345678"));
    }

    #[test]
    fn targets_map_to_areas() {
        assert_eq!(area_for_target("zn_ui_list::table"), "ui");
        assert_eq!(area_for_target("zn_sync::websync::pull"), "websync");
        assert_eq!(area_for_target("zn_services::sync_service"), "sync");
        assert_eq!(area_for_target("zinc::boot"), "core");
    }

    #[test]
    fn buffered_writes_flush_on_demand_and_pre_redacted_matches_build_record() {
        let dir = temp_dir("buffered");
        let today = days_from_civil(2026, 12, 6);
        let log = DailyLog::new(dir.clone());
        log.append_on_day_with_flush(today, "{\"n\":1}", false)
            .unwrap();
        log.append_on_day_with_flush(today, "{\"n\":2}", false)
            .unwrap();
        log.flush();
        let day = day_string(today);
        let text = fs::read_to_string(dir.join(file_name(&day, false))).unwrap();
        assert_eq!(text, "{\"n\":1}\n{\"n\":2}\n");

        let raw = "hello Bearer abcdef1234567890";
        let pre = build_record_pre_redacted(
            "2026-12-06T12:00:00.000Z",
            "info",
            "core",
            &redact(raw),
            None,
        );
        let full = build_record("2026-12-06T12:00:00.000Z", "info", "core", raw, None);
        assert_eq!(pre, full);

        drop(log);
        let _ = fs::remove_dir_all(&dir);
    }
}
