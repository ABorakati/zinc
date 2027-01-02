//! Zotero-compatible binary-framed TCP Word Processor Integration Server (`127.0.0.1:23116`).
//!
//! Speaks the local socket wire protocol used by both the official **LibreOffice Zotero extension**
//! (`zotero-libreoffice-integration`) and **WordCraft** (`storytold/wordcraft` `crates/zotero`),
//! bridging it directly onto Zinc's shared [`zn_zport::integration::IntegrationState`] and dialog
//! queue (`crate::api_routes::integration::slot_for`).
//!
//! Wire framing:
//! - 4-byte big-endian `txid` (`u32`)
//! - 4-byte big-endian `len` (`u32`, max 32 MiB)
//! - `len` bytes of UTF-8 JSON (or `ERR:<message>` on client RPC failure)
//!
//! Client opens a TCP connection to `127.0.0.1:23116` and sends an initial command frame with
//! `txid == 0` (e.g. `{"command":"addEditCitation","templateVersion":1}`). The server then drives
//! the transaction by sending RPC calls `["Method_name", [args...]]` with monotonically increasing
//! `txid = 1, 2, 3, ...` until `Document_complete` finishes the session.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
mod accepting;

use anyhow::Result;
#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;

#[cfg(not(target_arch = "wasm32"))]
use self::accepting::Accepting;
use crate::connector_server::UiSelectionState;
use zn_engine_ctl::DEFAULT_WORD_PROCESSOR_PORT;

/// Maximum permitted binary frame payload size (32 MiB).
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Configuration for [`WordProcessorServerHandle::start_with_shared`].
#[derive(Debug, Clone)]
pub struct WordProcessorServerConfig {
    /// Preferred loopback port (default: `23116`; pass `0` for an OS-assigned ephemeral port).
    pub port: u16,
    /// When `port != 0` is occupied (for example, Zotero is already running), bind `127.0.0.1:0`
    /// instead of failing startup.
    pub fallback_ephemeral: bool,
    /// When `port != 0` was busy and the server fell back to an ephemeral port, retry binding
    /// `127.0.0.1:<port>` every 500 ms until acquired or stopped.
    pub retry_preferred: bool,
    /// Optional SQLite database path. When `None` or `":memory:"`, uses an in-memory Zinc DB.
    pub db_path: Option<String>,
}

impl Default for WordProcessorServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_WORD_PROCESSOR_PORT,
            fallback_ephemeral: true,
            retry_preferred: true,
            db_path: None,
        }
    }
}

/// Running handle to Zinc's binary-framed TCP Word Processor Integration Server.
///
/// Dropping the handle signals shutdown and cleanly joins the listener and retry threads.
#[cfg(not(target_arch = "wasm32"))]
pub struct WordProcessorServerHandle {
    preferred_port: u16,
    live_port: Arc<AtomicU16>,
    db_path: Option<String>,
    ui_selection: Arc<UiSelectionState>,
    stop: Arc<AtomicBool>,
    /// The thread's wait for clients; see [`Self::begin_drain`].
    accepting: Arc<Accepting>,
    /// The retry thread's wait for the preferred port, then for its clients.
    retry_accepting: Option<Arc<Accepting>>,
    /// Both return the socket, still open, when they end without `stop`.
    thread: Option<JoinHandle<Option<std::net::TcpListener>>>,
    retry_thread: Option<JoinHandle<Option<std::net::TcpListener>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WordProcessorServerHandle {
    /// Start the TCP word-processor server with a fresh [`UiSelectionState`].
    pub fn start(cfg: WordProcessorServerConfig) -> Result<Self> {
        Self::start_with_shared(cfg, Arc::new(UiSelectionState::new()))
    }

    /// Start the TCP word-processor server sharing `ui_selection` (and therefore the same
    /// integration transaction slot, dialog queue, and citation engine) with Zinc's HTTP servers.
    pub fn start_with_shared(
        cfg: WordProcessorServerConfig,
        ui_selection: Arc<UiSelectionState>,
    ) -> Result<Self> {
        let preferred_port = cfg.port;
        let listener = match zn_engine_ctl::listen_sockets::listen_on(cfg.port) {
            Ok(l) => l,
            Err(primary_err) => {
                if cfg.fallback_ephemeral && cfg.port != 0 {
                    log::warn!(
                        "zn-services(wp): port {} busy ({}); falling back to ephemeral loopback port",
                        cfg.port,
                        primary_err
                    );
                    std::net::TcpListener::bind(("127.0.0.1", 0)).context(
                        "failed to bind fallback word-processor TCP listener on 127.0.0.1:0",
                    )?
                } else {
                    return Err(anyhow::anyhow!(
                        "failed to bind word-processor TCP listener on 127.0.0.1:{}: {}",
                        cfg.port,
                        primary_err
                    ));
                }
            }
        };

        let bound_addr = listener
            .local_addr()
            .context("failed to read bound word-processor TCP address")?;
        let bound_port = bound_addr.port();

        let live_port = Arc::new(AtomicU16::new(bound_port));
        let stop = Arc::new(AtomicBool::new(false));
        let accepting = Arc::new(Accepting::new(bound_addr));

        let worker_stop = Arc::clone(&stop);
        let worker_accepting = Arc::clone(&accepting);
        let worker_ui = Arc::clone(&ui_selection);
        let worker_db_path = cfg.db_path.clone();

        let thread = thread::Builder::new()
            .name(format!("zn-wp-tcp-{bound_port}"))
            .spawn(move || {
                native_impl::run_accept_loop(
                    listener,
                    worker_stop,
                    worker_accepting,
                    worker_ui,
                    worker_db_path,
                )
            })
            .context("failed to spawn zn-services word-processor TCP listener thread")?;

        let retries =
            preferred_port != 0 && bound_port != preferred_port && cfg.retry_preferred;
        let (retry_accepting, retry_thread) = if retries {
            let retry_stop = Arc::clone(&stop);
            let accepting = Arc::new(Accepting::new(([127, 0, 0, 1], preferred_port).into()));
            let retry_accepting = Arc::clone(&accepting);
            let retry_live_port = Arc::clone(&live_port);
            let retry_ui = Arc::clone(&ui_selection);
            let retry_db_path = cfg.db_path.clone();
            let thread = thread::Builder::new()
                .name(format!("zn-wp-tcp-retry-{preferred_port}"))
                .spawn(move || {
                    native_impl::run_retry_preferred_loop(
                        preferred_port,
                        retry_live_port,
                        retry_stop,
                        retry_accepting,
                        retry_ui,
                        retry_db_path,
                    )
                })
                .context("failed to spawn zn-services word-processor port retry thread")?;
            (Some(accepting), Some(thread))
        } else {
            (None, None)
        };

        Ok(Self {
            preferred_port,
            live_port,
            db_path: cfg.db_path,
            ui_selection,
            stop,
            accepting,
            retry_accepting,
            thread: Some(thread),
            retry_thread,
        })
    }

    /// Current live bound TCP port on `127.0.0.1` (updates atomically if the preferred port is
    /// acquired later by the retry thread).
    pub fn port(&self) -> u16 {
        self.live_port.load(Ordering::Acquire)
    }

    /// Configured preferred port (`0` if an ephemeral port was requested).
    pub fn preferred_port(&self) -> u16 {
        self.preferred_port
    }

    /// True if currently bound to the preferred port (or if no fixed preferred port was requested).
    pub fn is_on_preferred_port(&self) -> bool {
        self.preferred_port == 0 || self.port() == self.preferred_port
    }

    /// Configured database path, if file-backed.
    pub fn db_path(&self) -> Option<&str> {
        self.db_path.as_deref()
    }

    /// Shared live UI selection state.
    pub fn ui_selection(&self) -> &Arc<UiSelectionState> {
        &self.ui_selection
    }

    /// True while the background listener has not been stopped.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Acquire)
            && (self.thread.is_some() || self.retry_thread.is_some())
    }

    /// Stops accepting connections; the open one is served to its end.
    ///
    /// Returns whether every listener thread was told to stop accepting.
    pub(crate) fn begin_drain(&self) -> bool {
        let (main_ending, retry_ending) = self.end_accepting();
        main_ending && retry_ending
    }

    /// Returns `(main_ending, retry_ending)` — whether each thread ends, or ends once its open
    /// connection does.
    fn end_accepting(&self) -> (bool, bool) {
        let main_ending = self.accepting.end();
        let retry_ending = self
            .retry_accepting
            .as_ref()
            .is_none_or(|retry| retry.end());
        (main_ending, retry_ending)
    }

    /// Waits up to `limit` for the open connection, then ends it. Returns the socket of the
    /// preferred port, still open, so that clients can wait in its queue; dropping it closes the
    /// port.
    pub(crate) fn finish_drain(&mut self, limit: Duration) -> Option<std::net::TcpListener> {
        let (main_ending, retry_ending) = self.end_accepting();
        let mut kept = None;
        for (label, handle, ending) in [
            ("listener", self.thread.take(), main_ending),
            ("retry", self.retry_thread.take(), retry_ending),
        ] {
            let Some(handle) = handle else { continue };
            if !ending && !handle.is_finished() {
                log::error!(
                    "zn-services(wp): detaching {label} thread during drain because it could not be woken"
                );
                continue;
            }
            if !zn_engine_ctl::listen_sockets::ends_within(&handle, limit) {
                log::warn!("zn-services(wp): ending a connection that takes too long");
                self.stop.store(true, Ordering::SeqCst);
                crate::api_routes::integration::slot_for(&self.ui_selection).notify_all();
                if !zn_engine_ctl::listen_sockets::ends_within(&handle, Duration::from_secs(35)) {
                    log::error!("zn-services(wp): detaching {label} thread after drain timeout");
                    continue;
                }
            }
            let socket = handle.join().ok().flatten();
            kept = kept.or(socket.filter(|socket| {
                socket
                    .local_addr()
                    .is_ok_and(|addr| addr.port() == self.preferred_port)
            }));
        }
        self.stop.store(true, Ordering::SeqCst);
        kept
    }

    /// Signal the listener and retry threads to exit and join them cleanly.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        crate::api_routes::integration::slot_for(&self.ui_selection).notify_all();
        let (main_ending, retry_ending) = self.end_accepting();
        for (label, handle, ending) in [
            ("listener", self.thread.take(), main_ending),
            ("retry", self.retry_thread.take(), retry_ending),
        ] {
            let Some(handle) = handle else { continue };
            // A thread that could not be told keeps waiting: closing Zinc must not hang on it.
            if ending || handle.is_finished() {
                let _ = handle.join();
            } else {
                log::error!(
                    "zn-services(wp): detaching {label} thread during stop because it could not be woken"
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WordProcessorServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stub handle on `wasm32` where loopback TCP listeners are unavailable.
#[cfg(target_arch = "wasm32")]
pub struct WordProcessorServerHandle {
    preferred_port: u16,
    db_path: Option<String>,
    ui_selection: Arc<UiSelectionState>,
}

#[cfg(target_arch = "wasm32")]
impl WordProcessorServerHandle {
    pub fn start(_cfg: WordProcessorServerConfig) -> Result<Self> {
        anyhow::bail!("local word-processor TCP server is not available on wasm32")
    }

    pub fn start_with_shared(
        _cfg: WordProcessorServerConfig,
        _ui_selection: Arc<UiSelectionState>,
    ) -> Result<Self> {
        anyhow::bail!("local word-processor TCP server is not available on wasm32")
    }

    pub fn port(&self) -> u16 {
        0
    }

    pub fn preferred_port(&self) -> u16 {
        self.preferred_port
    }

    pub fn is_on_preferred_port(&self) -> bool {
        false
    }

    pub fn db_path(&self) -> Option<&str> {
        self.db_path.as_deref()
    }

    pub fn ui_selection(&self) -> &Arc<UiSelectionState> {
        &self.ui_selection
    }

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn stop(&mut self) {}
}

#[cfg(target_arch = "wasm32")]
impl Drop for WordProcessorServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native_impl {
    use std::collections::HashMap;
    use std::io::{self, ErrorKind, Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
    use std::sync::{Arc, PoisonError};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use zn_connector::connector::handlers::DisabledHttpBackend;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_zport::integration::{
        ClientCommand, FIELD_PREFIX, GetFieldsTextMode, ParsedFieldCode, Run, StepOutput,
        parse_field_code, runs_to_rtf,
    };

    use super::MAX_FRAME_BYTES;
    use super::accepting::{Accepting, is_about_the_client};
    use crate::api_routes::RouteCtx;
    use crate::api_routes::integration::{
        AppFormatter, Held, SlotState, expire_dialog, hold_for_dialog, now_ms, slot_for, tick_dialog,
    };
    use crate::connector_server::UiSelectionState;

    /// Protocol version advertised to `Application_getActiveDocument`.
    const PROTOCOL_VERSION: i64 = 4;
    /// Interval between attempts to acquire the preferred port when busy.
    const PREFERRED_PORT_RETRY_MS: u64 = 500;
    /// Per-read socket timeout so blocked reads periodically re-check `stop`.
    const SOCKET_READ_SLICE_MS: u64 = 200;
    /// Timeout waiting for the initial `txid == 0` command frame after TCP connect.
    const INITIAL_COMMAND_TIMEOUT_MS: u64 = 15_000;
    /// Timeout waiting for the client's acknowledgement of `Document_complete`.
    const COMPLETE_ACK_TIMEOUT_MS: u64 = 5_000;
    /// Pause after the system could not accept, for example because too many files are open.
    const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

    /// Errors encountered while reading or writing binary-framed messages.
    #[derive(Debug)]
    pub(super) enum FrameError {
        TooLarge(u32),
        TruncatedHeader,
        TruncatedPayload,
        InvalidUtf8,
        Stopped,
        TimedOut,
        Io(io::Error),
    }

    impl std::fmt::Display for FrameError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::TooLarge(len) => {
                    write!(f, "frame length {len} exceeds maximum {MAX_FRAME_BYTES}")
                }
                Self::TruncatedHeader => write!(f, "truncated binary frame header"),
                Self::TruncatedPayload => write!(f, "truncated binary frame payload"),
                Self::InvalidUtf8 => write!(f, "binary frame payload is not valid UTF-8"),
                Self::Stopped => write!(f, "server stopped while reading frame"),
                Self::TimedOut => write!(f, "timed out waiting for frame"),
                Self::Io(e) => write!(f, "frame I/O error: {e}"),
            }
        }
    }

    impl std::error::Error for FrameError {}

    /// Encode one `(txid, payload)` frame into `[txid: u32 BE][len: u32 BE][payload]`.
    pub(super) fn encode_frame(txid: u32, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
        if payload.len() > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge(
                u32::try_from(payload.len()).unwrap_or(u32::MAX),
            ));
        }
        let len = payload.len() as u32;
        let mut buf = Vec::with_capacity(8 + payload.len());
        buf.extend_from_slice(&txid.to_be_bytes());
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(payload);
        Ok(buf)
    }

    /// Write one `(txid, payload)` frame to `writer` and flush.
    pub(super) fn write_frame<W: Write>(
        writer: &mut W,
        txid: u32,
        payload: &str,
    ) -> Result<(), FrameError> {
        let encoded = encode_frame(txid, payload.as_bytes())?;
        writer.write_all(&encoded).map_err(FrameError::Io)?;
        writer.flush().map_err(FrameError::Io)?;
        Ok(())
    }

    /// Read one binary frame from any `Read` stream (returns `Ok(None)` on clean EOF at frame
    /// boundary). Checks `stop` and `deadline` whenever the underlying stream yields
    /// `WouldBlock` or `TimedOut`.
    pub(super) fn read_frame<R: Read>(
        reader: &mut R,
        stop: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Result<Option<(u32, String)>, FrameError> {
        let mut header = [0u8; 8];
        let mut read_so_far = 0usize;
        while read_so_far < 8 {
            if stop.load(Ordering::Relaxed) {
                return Err(FrameError::Stopped);
            }
            match reader.read(&mut header[read_so_far..]) {
                Ok(0) => {
                    if read_so_far == 0 {
                        return Ok(None);
                    }
                    return Err(FrameError::TruncatedHeader);
                }
                Ok(n) => read_so_far += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if stop.load(Ordering::Relaxed) {
                        return Err(FrameError::Stopped);
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(FrameError::TimedOut);
                    }
                }
                Err(e) => return Err(FrameError::Io(e)),
            }
        }

        let txid = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        if (len as usize) > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge(len));
        }

        let mut payload = vec![0u8; len as usize];
        let mut payload_read = 0usize;
        while payload_read < payload.len() {
            if stop.load(Ordering::Relaxed) {
                return Err(FrameError::Stopped);
            }
            match reader.read(&mut payload[payload_read..]) {
                Ok(0) => return Err(FrameError::TruncatedPayload),
                Ok(n) => payload_read += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if stop.load(Ordering::Relaxed) {
                        return Err(FrameError::Stopped);
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(FrameError::TimedOut);
                    }
                }
                Err(e) => return Err(FrameError::Io(e)),
            }
        }

        let text = String::from_utf8(payload).map_err(|_| FrameError::InvalidUtf8)?;
        Ok(Some((txid, text)))
    }

    /// Parse and normalize the client's initial `txid == 0` command payload.
    ///
    /// Accepts:
    /// - Modern JSON object: `{"command": "addEditCitation", "templateVersion": 1}`
    /// - JSON string: `"addEditCitation"`
    /// - Legacy bare string: `addEditCitation`
    ///
    /// Normalizes `"setDocumentPreferences"` to `"setDocPrefs"` and validates against the
    /// supported word-processor command set.
    pub(super) fn parse_initial_command(payload: &str) -> Result<String, String> {
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return Err("empty initial command payload".to_owned());
        }

        let raw_cmd = match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(obj)) => obj
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "missing string \"command\" field in initial payload".to_owned())?,
            Ok(Value::String(s)) => {
                let s = s.trim();
                if s.is_empty() {
                    return Err("empty string command in initial payload".to_owned());
                }
                s.to_owned()
            }
            Ok(_) => {
                return Err("initial command payload must be a JSON object or string".to_owned());
            }
            Err(_) => trimmed.to_owned(),
        };

        let normalized = match raw_cmd.as_str() {
            "setDocumentPreferences" => "setDocPrefs",
            other => other,
        };

        match normalized {
            "addEditCitation"
            | "addEditBibliography"
            | "addNote"
            | "refresh"
            | "removeCodes"
            | "setDocPrefs"
            | "addCitation"
            | "editCitation"
            | "addBibliography"
            | "editBibliography" => Ok(normalized.to_owned()),
            other => Err(format!("unsupported word-processor command: {other}")),
        }
    }

    /// Convert a JSON ID (`Number` or `String`) to its canonical string key for `zn_zport`.
    pub(super) fn value_to_id_string(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }

    /// Convert a string ID into an integer JSON `Value` if numeric, otherwise keep as string.
    pub(super) fn id_value_from_str(s: &str) -> Value {
        if let Ok(n) = s.parse::<i64>() {
            Value::from(n)
        } else {
            Value::String(s.to_owned())
        }
    }

    fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
        if s.len() >= prefix.len()
            && s.is_char_boundary(prefix.len())
            && s[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            Some(&s[prefix.len()..])
        } else {
            None
        }
    }

    /// Strip optional `"ADDIN ZOTERO_"` or `"ZOTERO_"` prefix (ASCII case-insensitive) so
    /// `zn_zport::integration` accepts field codes from any client (Word, LibreOffice, WordCraft).
    pub(super) fn strip_zotero_field_prefix(code: &str) -> String {
        let trimmed = code.trim();
        if let Some(after_addin) = strip_ascii_prefix_ci(trimmed, "ADDIN") {
            let after_ws = after_addin.trim_start();
            if !after_ws.is_empty()
                && after_ws.len() < after_addin.len()
                && let Some(after_zotero) = strip_ascii_prefix_ci(after_ws, "ZOTERO_")
            {
                return after_zotero.trim_start().to_owned();
            }
        }
        if let Some(after_zotero) = strip_ascii_prefix_ci(trimmed, "ZOTERO_") {
            return after_zotero.trim_start().to_owned();
        }
        trimmed.to_owned()
    }

    /// Map `zn_zport`'s field type (`"Field"` default or empty) to LibreOffice/WordCraft's
    /// `"ReferenceMark"` while preserving `"Bookmark"` and explicit types.
    pub(super) fn wire_field_type(arg: Option<&Value>) -> String {
        match arg.and_then(Value::as_str).map(str::trim) {
            Some("Bookmark") => "Bookmark".to_owned(),
            Some("ReferenceMark") | Some("Field") | Some("") | None => "ReferenceMark".to_owned(),
            Some(other) => other.to_owned(),
        }
    }

    /// Decide whether a field in `Document_getFields` needs a live `Field_getText` RPC.
    fn should_fetch_field_text(mode: GetFieldsTextMode, normalized_code: &str) -> bool {
        match mode {
            GetFieldsTextMode::None => false,
            GetFieldsTextMode::BibliographyOnly => normalized_code.starts_with("BIBL"),
            GetFieldsTextMode::AllEditable => {
                if normalized_code.starts_with("BIBL") {
                    return true;
                }
                let full = format!("{FIELD_PREFIX}{normalized_code}");
                match parse_field_code(&full) {
                    Some(ParsedFieldCode::Item(cite)) => cite.properties.dont_update != Some(true),
                    Some(ParsedFieldCode::Bibl(_)) => true,
                    None => true,
                }
            }
        }
    }

    /// Best-effort fallback text derived from a field's code when a client does not implement
    /// `Field_getText` or the current step does not inspect visible field text.
    fn fallback_text_from_code(normalized_code: &str) -> String {
        let full = format!("{FIELD_PREFIX}{normalized_code}");
        match parse_field_code(&full) {
            Some(ParsedFieldCode::Item(cite)) => cite.properties.plain_citation.unwrap_or_default(),
            Some(ParsedFieldCode::Bibl(_)) => "{Bibliography}".to_owned(),
            None => String::new(),
        }
    }

    /// Convert a `Field.setText` text payload (RTF/plain string or `Vec<Run>` array) into `(text, is_rich)`.
    fn encode_field_text_payload(val: Option<&Value>, is_rich_hint: Option<bool>) -> (String, bool) {
        match val {
            Some(Value::String(s)) => (s.clone(), is_rich_hint.unwrap_or(true)),
            Some(arr @ Value::Array(_)) => {
                if let Ok(runs) = serde_json::from_value::<Vec<Run>>(arr.clone()) {
                    (format!("{{\\rtf {}}}", runs_to_rtf(&runs)), true)
                } else {
                    (arr.to_string(), is_rich_hint.unwrap_or(false))
                }
            }
            Some(Value::Null) | None => (String::new(), is_rich_hint.unwrap_or(false)),
            Some(other) => (other.to_string(), is_rich_hint.unwrap_or(false)),
        }
    }

    /// Per-connection translation state between `zn_zport::integration` (HTTP connector shape) and
    /// Zotero's Port 23116 socket protocol (LibreOffice / WordCraft shape).
    #[derive(Debug)]
    pub(super) struct SessionWireState {
        doc_id: Option<Value>,
        field_ids: HashMap<String, Value>,
        client_supports_get_text: bool,
    }

    impl Default for SessionWireState {
        fn default() -> Self {
            Self {
                doc_id: None,
                field_ids: HashMap::new(),
                client_supports_get_text: true,
            }
        }
    }

    impl SessionWireState {
        fn doc_id_value(&self, fallback_arg: Option<&Value>) -> Value {
            if let Some(ref id) = self.doc_id {
                return id.clone();
            }
            match fallback_arg {
                Some(Value::Number(n)) => Value::Number(n.clone()),
                Some(Value::String(s)) if !s.is_empty() => id_value_from_str(s),
                Some(other) if !other.is_null() => other.clone(),
                _ => Value::from(0),
            }
        }

        fn field_id_value(&self, arg: Option<&Value>) -> Value {
            match arg {
                Some(Value::Number(n)) => Value::Number(n.clone()),
                Some(Value::String(s)) => self
                    .field_ids
                    .get(s)
                    .cloned()
                    .unwrap_or_else(|| id_value_from_str(s)),
                Some(other) => other.clone(),
                None => Value::from(0),
            }
        }

        fn remember_field_id(&mut self, raw: Value) -> String {
            let key = value_to_id_string(&raw);
            self.field_ids.insert(key.clone(), raw);
            key
        }

        /// Translate a `zn_zport::integration::ClientCommand` into the Port 23116 RPC tuple
        /// `["Method_Name", [args...]]`.
        pub(super) fn encode_command(&self, cmd: &ClientCommand) -> (String, Vec<Value>) {
            let method = cmd.command.replace('.', "_");
            let args = &cmd.arguments;
            let wire_args = match cmd.command.as_str() {
                "Application.getActiveDocument" => vec![Value::from(PROTOCOL_VERSION)],
                "Document.getDocumentData"
                | "Document.activate"
                | "Document.cleanup"
                | "Document.complete" => {
                    vec![self.doc_id_value(args.first())]
                }
                "Document.setDocumentData" => {
                    let data_str = args
                        .get(1)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    vec![self.doc_id_value(args.first()), Value::String(data_str)]
                }
                "Document.canInsertField"
                | "Document.getFields"
                | "Document.cursorInField" => {
                    vec![
                        self.doc_id_value(args.first()),
                        Value::String(wire_field_type(args.get(1))),
                    ]
                }
                "Document.insertField" => {
                    let note_type = args.get(2).and_then(Value::as_i64).unwrap_or(0);
                    vec![
                        self.doc_id_value(args.first()),
                        Value::String(wire_field_type(args.get(1))),
                        Value::from(note_type),
                    ]
                }
                "Document.insertText" => {
                    let text = args
                        .get(1)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    vec![self.doc_id_value(args.first()), Value::String(text)]
                }
                "Document.setBibliographyStyle" => {
                    let first_line_indent = args.get(1).and_then(Value::as_i64).unwrap_or(0);
                    let body_indent = args.get(2).and_then(Value::as_i64).unwrap_or(0);
                    let line_spacing = args.get(3).and_then(Value::as_i64).unwrap_or(240);
                    let entry_spacing = args.get(4).and_then(Value::as_i64).unwrap_or(240);
                    let tab_stops = args
                        .get(5)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let tab_stops_count = args
                        .get(6)
                        .and_then(Value::as_i64)
                        .unwrap_or(tab_stops.len() as i64);
                    vec![
                        self.doc_id_value(args.first()),
                        Value::from(first_line_indent),
                        Value::from(body_indent),
                        Value::from(line_spacing),
                        Value::from(entry_spacing),
                        Value::Array(tab_stops),
                        Value::from(tab_stops_count),
                    ]
                }
                "Document.displayAlert" => {
                    let text = args
                        .get(1)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let icon = args.get(2).and_then(Value::as_i64).unwrap_or(0);
                    let buttons = args.get(3).and_then(Value::as_i64).unwrap_or(0);
                    vec![
                        self.doc_id_value(args.first()),
                        Value::String(text),
                        Value::from(icon),
                        Value::from(buttons),
                    ]
                }
                "Field.setCode" => {
                    if args.len() >= 3 {
                        let code = args[2].as_str().unwrap_or("").to_owned();
                        vec![
                            self.doc_id_value(args.first()),
                            self.field_id_value(args.get(1)),
                            Value::String(code),
                        ]
                    } else {
                        let code = args
                            .get(1)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        vec![
                            self.doc_id_value(None),
                            self.field_id_value(args.first()),
                            Value::String(code),
                        ]
                    }
                }
                "Field.setText" => {
                    let (doc_id, field_id, text_val, is_rich_hint) = if args.len() >= 4 {
                        (
                            self.doc_id_value(args.first()),
                            self.field_id_value(args.get(1)),
                            args.get(2),
                            args.get(3).and_then(Value::as_bool),
                        )
                    } else if args.len() == 3 && args[2].is_boolean() {
                        (
                            self.doc_id_value(None),
                            self.field_id_value(args.first()),
                            args.get(1),
                            args[2].as_bool(),
                        )
                    } else if args.len() == 3 {
                        (
                            self.doc_id_value(args.first()),
                            self.field_id_value(args.get(1)),
                            args.get(2),
                            None,
                        )
                    } else {
                        (
                            self.doc_id_value(None),
                            self.field_id_value(args.first()),
                            args.get(1),
                            None,
                        )
                    };
                    let (text, is_rich) = encode_field_text_payload(text_val, is_rich_hint);
                    vec![doc_id, field_id, Value::String(text), Value::Bool(is_rich)]
                }
                "Field.getText" | "Field.delete" | "Field.removeCode" | "Field.select" => {
                    if args.len() >= 2 {
                        vec![
                            self.doc_id_value(args.first()),
                            self.field_id_value(args.get(1)),
                        ]
                    } else {
                        vec![self.doc_id_value(None), self.field_id_value(args.first())]
                    }
                }
                "Field.convert" => {
                    if args.len() >= 4 {
                        vec![
                            self.doc_id_value(args.first()),
                            self.field_id_value(args.get(1)),
                            Value::String(wire_field_type(args.get(2))),
                            args[3].clone(),
                        ]
                    } else if args.len() == 3 {
                        vec![
                            self.doc_id_value(None),
                            self.field_id_value(args.first()),
                            Value::String(wire_field_type(args.get(1))),
                            args[2].clone(),
                        ]
                    } else {
                        let mut out = vec![self.doc_id_value(args.first())];
                        if let Some(fid) = args.get(1) {
                            out.push(self.field_id_value(Some(fid)));
                        }
                        out
                    }
                }
                other if other.starts_with("Field.") => {
                    let mut out = Vec::with_capacity(args.len().max(2));
                    if args.len() >= 2 {
                        out.push(self.doc_id_value(args.first()));
                        out.push(self.field_id_value(args.get(1)));
                        out.extend_from_slice(&args[2..]);
                    } else {
                        out.push(self.doc_id_value(None));
                        if let Some(fid) = args.first() {
                            out.push(self.field_id_value(Some(fid)));
                        }
                    }
                    out
                }
                other if other.starts_with("Document.") => {
                    let mut out = Vec::with_capacity(args.len().max(1));
                    out.push(self.doc_id_value(args.first()));
                    if args.len() > 1 {
                        out.extend_from_slice(&args[1..]);
                    }
                    out
                }
                _ => args.clone(),
            };
            (method, wire_args)
        }

        /// The calls that carry out one state-machine command, in order.
        ///
        /// Zotero answers two of its own commands without the matching call, and the clients
        /// know only what Zotero sends:
        /// - `Document.cleanup` sends nothing (WordCraft reports it to the user as an error);
        /// - `Document.convert` is one `Field_convert` per field (the LibreOffice extension has
        ///   no `Document_convert`).
        pub(super) fn wire_calls(&self, cmd: &ClientCommand) -> Vec<(String, Vec<Value>)> {
            match cmd.command.as_str() {
                "Document.cleanup" => Vec::new(),
                "Document.convert" => {
                    let args = &cmd.arguments;
                    let notes = args.get(3).and_then(Value::as_array);
                    args.get(1)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(i, id)| {
                            let note = notes.and_then(|n| n.get(i)).and_then(Value::as_i64);
                            (
                                "Field_convert".to_owned(),
                                vec![
                                    self.doc_id_value(args.first()),
                                    self.field_id_value(Some(id)),
                                    Value::String(wire_field_type(args.get(2))),
                                    Value::from(note.unwrap_or(0)),
                                ],
                            )
                        })
                        .collect()
                }
                _ => vec![self.encode_command(cmd)],
            }
        }

        /// Query `Field_getText` on the client for a single field, falling back cleanly if the
        /// client does not support `Field_getText`.
        fn fetch_field_text(
            &mut self,
            raw_field_id: &Value,
            normalized_code: &str,
            stream: &mut TcpStream,
            next_txid: &mut u32,
            stop: &AtomicBool,
            rpc_timeout: Duration,
        ) -> Result<String, FrameError> {
            if !self.client_supports_get_text {
                return Ok(fallback_text_from_code(normalized_code));
            }
            let args = [self.doc_id_value(None), raw_field_id.clone()];
            let payload = call_client(stream, next_txid, "Field_getText", &args, stop, rpc_timeout)?;
            if payload.starts_with("ERR:") {
                self.client_supports_get_text = false;
                return Ok(fallback_text_from_code(normalized_code));
            }
            match parse_reply_json(&payload) {
                Value::String(s) => Ok(s),
                Value::Null => {
                    self.client_supports_get_text = false;
                    Ok(fallback_text_from_code(normalized_code))
                }
                other => Ok(other.to_string()),
            }
        }

        /// Translate a client RPC reply from Port 23116 shape into the JSON value expected by
        /// `IntegrationState::respond`.
        #[allow(clippy::too_many_arguments)]
        fn decode_reply(
            &mut self,
            cmd: &ClientCommand,
            reply: Value,
            get_fields_text_mode: GetFieldsTextMode,
            stream: &mut TcpStream,
            next_txid: &mut u32,
            stop: &AtomicBool,
            rpc_timeout: Duration,
        ) -> Result<Value, FrameError> {
            match cmd.command.as_str() {
                "Application.getActiveDocument" => {
                    let doc_id_val = match &reply {
                        Value::Array(arr) if arr.len() >= 2 => arr[1].clone(),
                        Value::Array(arr) if arr.len() == 1 => arr[0].clone(),
                        Value::Object(obj) => obj
                            .get("documentID")
                            .cloned()
                            .unwrap_or_else(|| Value::from(0)),
                        other if !other.is_null() => other.clone(),
                        _ => Value::from(0),
                    };
                    let doc_id_str = value_to_id_string(&doc_id_val);
                    self.doc_id = Some(doc_id_val);
                    Ok(json!({
                        "documentID": doc_id_str,
                        "outputFormat": "rtf",
                        "supportedNotes": ["footnotes", "endnotes"],
                        "supportsTextInsertion": true,
                        "supportsCitationMerging": false,
                        "processorName": "LibreOffice / WordCraft"
                    }))
                }
                "Document.getDocumentData" => Ok(match reply {
                    Value::String(s) => Value::String(s),
                    Value::Null => Value::String(String::new()),
                    other => Value::String(other.to_string()),
                }),
                "Document.getFields" => {
                    let Some(arr) = reply.as_array() else {
                        return Ok(Value::Array(Vec::new()));
                    };
                    if arr.is_empty() {
                        return Ok(Value::Array(Vec::new()));
                    }
                    // Standard Port 23116 format: [ids_array, codes_array, notes_array]
                    if let Some(ids) = arr[0].as_array() {
                        let codes = arr.get(1).and_then(Value::as_array);
                        let notes = arr.get(2).and_then(Value::as_array);
                        let texts = arr.get(3).and_then(Value::as_array);
                        let mut out = Vec::with_capacity(ids.len());
                        for (i, raw_id) in ids.iter().enumerate() {
                            let id_str = self.remember_field_id(raw_id.clone());
                            let raw_code = codes
                                .and_then(|c| c.get(i))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let code = strip_zotero_field_prefix(raw_code);
                            let note_index = notes
                                .and_then(|n| n.get(i))
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let text = if let Some(t) =
                                texts.and_then(|ts| ts.get(i)).and_then(Value::as_str)
                            {
                                t.to_owned()
                            } else if should_fetch_field_text(get_fields_text_mode, &code) {
                                self.fetch_field_text(
                                    raw_id,
                                    &code,
                                    stream,
                                    next_txid,
                                    stop,
                                    rpc_timeout,
                                )?
                            } else {
                                fallback_text_from_code(&code)
                            };
                            out.push(json!({
                                "id": id_str,
                                "code": code,
                                "text": text,
                                "noteIndex": note_index,
                                "adjacent": false
                            }));
                        }
                        return Ok(Value::Array(out));
                    }
                    // Defensive fallback: array of field objects
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        if let Some(obj) = item.as_object() {
                            let raw_id = obj.get("id").cloned().unwrap_or_else(|| Value::from(0));
                            let id_str = self.remember_field_id(raw_id.clone());
                            let raw_code = obj.get("code").and_then(Value::as_str).unwrap_or("");
                            let code = strip_zotero_field_prefix(raw_code);
                            let note_index =
                                obj.get("noteIndex").and_then(Value::as_u64).unwrap_or(0);
                            let text = if let Some(t) = obj.get("text").and_then(Value::as_str) {
                                t.to_owned()
                            } else if should_fetch_field_text(get_fields_text_mode, &code) {
                                self.fetch_field_text(
                                    &raw_id,
                                    &code,
                                    stream,
                                    next_txid,
                                    stop,
                                    rpc_timeout,
                                )?
                            } else {
                                fallback_text_from_code(&code)
                            };
                            out.push(json!({
                                "id": id_str,
                                "code": code,
                                "text": text,
                                "noteIndex": note_index,
                                "adjacent": obj.get("adjacent").cloned().unwrap_or(Value::Bool(false))
                            }));
                        }
                    }
                    Ok(Value::Array(out))
                }
                "Document.cursorInField" => {
                    if reply.is_null() {
                        log::debug!("zn-services(wp): Document_cursorInField returned null");
                        return Ok(Value::Null);
                    }
                    if let Some(arr) = reply.as_array() {
                        if arr.is_empty() {
                            log::debug!("zn-services(wp): Document_cursorInField returned []");
                            return Ok(Value::Null);
                        }
                        let raw_id = arr[0].clone();
                        let id_str = self.remember_field_id(raw_id.clone());
                        let raw_code = arr.get(1).and_then(Value::as_str).unwrap_or("");
                        let code = strip_zotero_field_prefix(raw_code);
                        let note_index = arr.get(2).and_then(Value::as_u64).unwrap_or(0);
                        let text = if let Some(t) = arr.get(3).and_then(Value::as_str) {
                            t.to_owned()
                        } else {
                            self.fetch_field_text(
                                &raw_id,
                                &code,
                                stream,
                                next_txid,
                                stop,
                                rpc_timeout,
                            )?
                        };
                        log::debug!(
                            "zn-services(wp): Document_cursorInField hit id={id_str} note_index={note_index} code_len={} text_len={}",
                            code.len(),
                            text.len()
                        );
                        return Ok(json!({
                            "id": id_str,
                            "code": code,
                            "text": text,
                            "noteIndex": note_index,
                            "adjacent": false
                        }));
                    }
                    if let Some(obj) = reply.as_object() {
                        let raw_id = obj.get("id").cloned().unwrap_or_else(|| Value::from(0));
                        let id_str = self.remember_field_id(raw_id.clone());
                        let raw_code = obj.get("code").and_then(Value::as_str).unwrap_or("");
                        let code = strip_zotero_field_prefix(raw_code);
                        let note_index =
                            obj.get("noteIndex").and_then(Value::as_u64).unwrap_or(0);
                        let text = if let Some(t) = obj.get("text").and_then(Value::as_str) {
                            t.to_owned()
                        } else {
                            self.fetch_field_text(
                                &raw_id,
                                &code,
                                stream,
                                next_txid,
                                stop,
                                rpc_timeout,
                            )?
                        };
                        return Ok(json!({
                            "id": id_str,
                            "code": code,
                            "text": text,
                            "noteIndex": note_index,
                            "adjacent": obj.get("adjacent").cloned().unwrap_or(Value::Bool(false))
                        }));
                    }
                    Ok(Value::Null)
                }
                "Document.insertField" => {
                    let note_type = cmd.arguments.get(2).and_then(Value::as_i64).unwrap_or(0);
                    if let Some(arr) = reply.as_array() {
                        let raw_id = arr.first().cloned().unwrap_or_else(|| Value::from(0));
                        let id_str = self.remember_field_id(raw_id);
                        let raw_code = arr.get(1).and_then(Value::as_str).unwrap_or("");
                        let code = strip_zotero_field_prefix(raw_code);
                        let note_index = arr.get(2).and_then(Value::as_u64).unwrap_or(0);
                        return Ok(json!({
                            "id": id_str,
                            "code": code,
                            "text": "",
                            "noteIndex": note_index,
                            "noteType": note_type,
                            "adjacent": false
                        }));
                    }
                    if let Some(obj) = reply.as_object() {
                        let raw_id = obj.get("id").cloned().unwrap_or_else(|| Value::from(0));
                        let id_str = self.remember_field_id(raw_id);
                        let raw_code = obj.get("code").and_then(Value::as_str).unwrap_or("");
                        let code = strip_zotero_field_prefix(raw_code);
                        let note_index =
                            obj.get("noteIndex").and_then(Value::as_u64).unwrap_or(0);
                        let text = obj
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        return Ok(json!({
                            "id": id_str,
                            "code": code,
                            "text": text,
                            "noteIndex": note_index,
                            "noteType": note_type,
                            "adjacent": false
                        }));
                    }
                    let id_str = self.remember_field_id(reply);
                    Ok(json!({
                        "id": id_str,
                        "code": "",
                        "text": "",
                        "noteIndex": 0,
                        "noteType": note_type,
                        "adjacent": false
                    }))
                }
                _ => Ok(reply),
            }
        }
    }

    /// Make one call on the client and return its raw answer (`ERR:…` when it refused).
    fn call_client(
        stream: &mut TcpStream,
        next_txid: &mut u32,
        method: &str,
        args: &[Value],
        stop: &AtomicBool,
        rpc_timeout: Duration,
    ) -> Result<String, FrameError> {
        let txid = alloc_txid(next_txid);
        write_frame(stream, txid, &json!([method, args]).to_string())?;
        let deadline = Some(Instant::now() + rpc_timeout);
        let Some((reply_txid, payload)) = read_frame(stream, stop, deadline)? else {
            return Err(FrameError::TruncatedPayload);
        };
        if reply_txid != txid {
            return Err(FrameError::Io(io::Error::new(
                ErrorKind::InvalidData,
                format!("{method} txid mismatch: expected {txid}, got {reply_txid}"),
            )));
        }
        Ok(payload)
    }

    fn alloc_txid(counter: &mut u32) -> u32 {
        let txid = *counter;
        *counter = counter.checked_add(1).unwrap_or(1);
        txid
    }

    fn parse_reply_json(payload: &str) -> Value {
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return Value::Null;
        }
        serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| Value::String(payload.to_owned()))
    }

    fn open_server_db(db_path: Option<&str>) -> Option<RusqliteBackend> {
        match db_path {
            Some(path) if !path.trim().is_empty() && path != ":memory:" => {
                match RusqliteBackend::open_library(path) {
                    Ok(db) => Some(db),
                    Err(e) => {
                        log::error!(
                            "zn-services(wp): failed to open SQLite library at {path}: {e}"
                        );
                        RusqliteBackend::open_library(":memory:").ok()
                    }
                }
            }
            _ => RusqliteBackend::open_library(":memory:").ok(),
        }
    }

    /// Expire an abandoned transaction cleanly without altering `last_poll_ms`, so a broken TCP
    /// client never leaves the shared integration slot stuck in progress.
    fn abort_active_transaction(slot: &SlotState) {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = &mut *guard;
        if shared.state.in_progress() || shared.state.pending_dialog.is_some() {
            let max_window = shared
                .state
                .options
                .client_answer_timeout_ms
                .max(shared.state.options.dialog_timeout_ms);
            let far_future = now_ms().saturating_add(max_window).saturating_add(1);
            shared.state.tick_timeouts(far_future);
        }
        shared.parked = None;
        slot.notify_all();
    }

    /// Drive one client TCP connection from its initial `txid == 0` command through
    /// `Document_complete`.
    fn handle_connection(
        mut stream: TcpStream,
        db: &RusqliteBackend,
        db_path: Option<&str>,
        ui_selection: &Arc<UiSelectionState>,
        stop: &AtomicBool,
    ) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(SOCKET_READ_SLICE_MS)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

        let init_deadline = Some(Instant::now() + Duration::from_millis(INITIAL_COMMAND_TIMEOUT_MS));
        let (init_txid, init_payload) = match read_frame(&mut stream, stop, init_deadline) {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(e) => {
                log::debug!("zn-services(wp): failed reading initial command frame: {e}");
                return;
            }
        };
        if init_txid != 0 {
            log::warn!(
                "zn-services(wp): expected initial command frame with txid 0, got {init_txid}"
            );
            return;
        }
        let command = match parse_initial_command(&init_payload) {
            Ok(cmd) => cmd,
            Err(err) => {
                log::warn!("zn-services(wp): invalid initial command: {err}");
                return;
            }
        };

        let http = DisabledHttpBackend;
        let route_ctx = RouteCtx {
            db,
            db_path,
            ui_selection,
            http: &http,
        };
        let fmt = AppFormatter::for_request(&route_ctx);
        let slot = slot_for(ui_selection);

        let (mut current_cmd, rpc_timeout) = {
            let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
            let shared = &mut *guard;
            let now = now_ms();
            expire_dialog(shared, db, &fmt, now);
            shared.state.tick_timeouts(now);
            let timeout_ms = shared
                .state
                .options
                .client_answer_timeout_ms
                .max(1_000) as u64;
            match shared.state.exec_command(&command, now) {
                Ok(cmd) => {
                    shared.parked = None;
                    (cmd, Duration::from_millis(timeout_ms))
                }
                Err((status, msg)) => {
                    log::warn!(
                        "zn-services(wp): exec_command({command}) rejected ({status}): {msg}"
                    );
                    return;
                }
            }
        };

        let mut wire = SessionWireState::default();
        let mut next_txid: u32 = 1;
        let mut completed_cleanly = false;

        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }

            if current_cmd.command == "Document.complete" {
                let (method, args) = wire.encode_command(&current_cmd);
                let txid = alloc_txid(&mut next_txid);
                let payload = json!([method, args]).to_string();
                if let Err(e) = write_frame(&mut stream, txid, &payload) {
                    log::debug!("zn-services(wp): write_frame({method}) failed: {e}");
                    break;
                }
                // Wait briefly for the client's reply to Document_complete, tolerating immediate
                // EOF if the client closes its socket right after receiving Document_complete.
                let ack_deadline =
                    Some(Instant::now() + Duration::from_millis(COMPLETE_ACK_TIMEOUT_MS));
                let _ = read_frame(&mut stream, stop, ack_deadline);
                completed_cleanly = true;
                break;
            }

            // The answer to the command: its last call's, or the first error.
            let mut reply_payload = "null".to_owned();
            let mut lost = false;
            for (method, args) in wire.wire_calls(&current_cmd) {
                match call_client(&mut stream, &mut next_txid, &method, &args, stop, rpc_timeout) {
                    Ok(reply) => reply_payload = reply,
                    Err(e) => {
                        log::debug!("zn-services(wp): {method} failed: {e}");
                        lost = true;
                        break;
                    }
                }
                if reply_payload.starts_with("ERR:") {
                    break;
                }
            }
            if lost {
                break;
            }

            let translated_answer = if let Some(err_msg) = reply_payload.strip_prefix("ERR:") {
                let err_msg = err_msg.trim();
                if current_cmd.command == "Document.activate" {
                    log::debug!(
                        "zn-services(wp): ignoring non-fatal client error on Document.activate: {err_msg}"
                    );
                    Value::Null
                } else {
                    json!({
                        "error": "WordProcessorError",
                        "message": err_msg
                    })
                }
            } else {
                let get_fields_text_mode = if current_cmd.command == "Document.getFields" {
                    let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.state.get_fields_text_mode()
                } else {
                    GetFieldsTextMode::AllEditable
                };
                let parsed = parse_reply_json(&reply_payload);
                match wire.decode_reply(
                    &current_cmd,
                    parsed,
                    get_fields_text_mode,
                    &mut stream,
                    &mut next_txid,
                    stop,
                    rpc_timeout,
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        log::debug!(
                            "zn-services(wp): decode_reply({}) failed: {e}",
                            current_cmd.command
                        );
                        break;
                    }
                }
            };

            let step = {
                let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                let shared = &mut *guard;
                let now = now_ms();
                expire_dialog(shared, db, &fmt, now);
                shared.state.tick_timeouts(now);
                shared.state.respond(db, &fmt, None, translated_answer, now)
            };

            match step {
                Ok(StepOutput::ClientCommand(next)) => {
                    current_cmd = next;
                }
                Ok(StepOutput::WaitingForDialog(_)) => {
                    // The window looked when this connection began, before the dialog was there.
                    ui_selection.activity().tell();
                    let held = hold_for_dialog(&slot, u64::MAX, stop, |shared, now| {
                        tick_dialog(shared, db, &fmt, now);
                    });
                    match held {
                        Held::Command(next) => current_cmd = next,
                        Held::Waiting(_) | Held::Gone => break,
                    }
                }
                Ok(StepOutput::Completed) => {
                    completed_cleanly = true;
                    break;
                }
                Err((status, msg)) => {
                    log::warn!("zn-services(wp): IntegrationState::respond failed ({status}): {msg}");
                    break;
                }
            }
        }

        if !completed_cleanly {
            abort_active_transaction(&slot);
        }
        let _ = stream.shutdown(Shutdown::Both);
    }

    /// Whether an `accept` error means the listening socket itself can no longer be used.
    fn is_unrecoverable_accept_error(e: &io::Error) -> bool {
        if e.kind() == ErrorKind::InvalidInput {
            return true;
        }
        #[cfg(unix)]
        if e.raw_os_error() == Some(9) {
            // EBADF
            return true;
        }
        #[cfg(windows)]
        if matches!(e.raw_os_error(), Some(10009 | 10022 | 10038)) {
            // WSAEBADF | WSAEINVAL | WSAENOTSOCK
            return true;
        }
        false
    }

    /// Serves one connection after another until `accepting` ends. Returns the socket unless it
    /// ends because of `stop`: clients that connected meanwhile are still waiting in its queue.
    pub(super) fn run_accept_loop(
        listener: TcpListener,
        stop: Arc<AtomicBool>,
        accepting: Arc<Accepting>,
        ui_selection: Arc<UiSelectionState>,
        db_path: Option<String>,
    ) -> Option<TcpListener> {
        if accepting.ending() || stop.load(Ordering::SeqCst) {
            return (!stop.load(Ordering::SeqCst)).then_some(listener);
        }
        let Some(db) = open_server_db(db_path.as_deref()) else {
            log::error!(
                "zn-services(wp): unable to initialize SQLite backend for word-processor TCP server"
            );
            return None;
        };

        let mut failing = false;
        while let Some(client) = accepting.next(&listener) {
            if stop.load(Ordering::SeqCst) {
                accepting.drain_wake(&listener);
                return None;
            }
            match client {
                Ok(stream) => {
                    failing = false;
                    let _busy = ui_selection.activity().hold();
                    handle_connection(
                        stream,
                        &db,
                        db_path.as_deref(),
                        &ui_selection,
                        &stop,
                    );
                }
                Err(e) if is_about_the_client(&e) => continue,
                Err(e) if is_unrecoverable_accept_error(&e) => {
                    log::debug!("zn-services(wp): TCP accept loop ended: {e}");
                    accepting.drain_wake(&listener);
                    return None;
                }
                Err(e) => {
                    if !std::mem::replace(&mut failing, true) {
                        log::warn!("zn-services(wp): could not accept a connection: {e}");
                    }
                    if stop.load(Ordering::SeqCst) {
                        accepting.drain_wake(&listener);
                        return None;
                    }
                    if accepting.ending() {
                        accepting.drain_wake(&listener);
                        return Some(listener);
                    }
                    accepting.pause(ACCEPT_PAUSE);
                }
            }
        }
        (!stop.load(Ordering::SeqCst)).then_some(listener)
    }

    pub(super) fn run_retry_preferred_loop(
        preferred_port: u16,
        live_port: Arc<AtomicU16>,
        stop: Arc<AtomicBool>,
        accepting: Arc<Accepting>,
        ui_selection: Arc<UiSelectionState>,
        db_path: Option<String>,
    ) -> Option<TcpListener> {
        while !accepting.ending() {
            if let Ok(listener) = zn_engine_ctl::listen_sockets::listen_on(preferred_port) {
                if accepting.ending() || stop.load(Ordering::SeqCst) {
                    return (!stop.load(Ordering::SeqCst)).then_some(listener);
                }
                match listener.local_addr() {
                    Ok(addr) => accepting.set_addr(addr),
                    Err(e) => log::warn!(
                        "zn-services(wp): failed to read acquired preferred port address: {e}"
                    ),
                }
                live_port.store(preferred_port, Ordering::Release);
                log::info!(
                    "zn-services(wp): acquired preferred word-processor port {preferred_port}"
                );
                return run_accept_loop(listener, stop, accepting, ui_selection, db_path);
            }
            accepting.pause(Duration::from_millis(PREFERRED_PORT_RETRY_MS));
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use std::io::Cursor;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, AtomicUsize};
        use std::thread;

        use super::*;
        use super::super::{
            DEFAULT_WORD_PROCESSOR_PORT, WordProcessorServerConfig, WordProcessorServerHandle,
        };
        use crate::api_routes::integration::set_dialog_wake;
        use zn_db::db::items::{CreateItemOptions, create_item};
        use zn_zport::integration::{
            DialogKind, build_prefs_xml, default_prefs, html_to_runs, runs_to_plain,
        };

        static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

        struct TempLibrary {
            dir: PathBuf,
            db_path: String,
        }

        impl TempLibrary {
            fn new(tag: &str) -> Self {
                let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!(
                    "zn-wp-srv-{tag}-{}-{n}",
                    std::process::id()
                ));
                std::fs::create_dir_all(&dir).expect("create temp dir");
                let db_file = dir.join("library.sqlite");
                let db_path = db_file.to_string_lossy().into_owned();
                let db = RusqliteBackend::open_library(&db_path).expect("open temp library");
                create_item(
                    &db,
                    json!({
                        "itemType": "journalArticle",
                        "title": "Deep learning for radiology",
                        "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                        "date": "2020"
                    })
                    .as_object()
                    .unwrap(),
                    None,
                    CreateItemOptions {
                        key: Some("AAAAAAA1".to_owned()),
                        ..Default::default()
                    },
                )
                .expect("create item AAAAAAA1");
                create_item(
                    &db,
                    json!({
                        "itemType": "book",
                        "title": "Surgical anatomy",
                        "creators": [{ "creatorType": "author", "firstName": "John", "lastName": "Doe" }],
                        "date": "2021"
                    })
                    .as_object()
                    .unwrap(),
                    None,
                    CreateItemOptions {
                        key: Some("BBBBBBB2".to_owned()),
                        ..Default::default()
                    },
                )
                .expect("create item BBBBBBB2");
                drop(db);
                Self { dir, db_path }
            }
        }

        impl Drop for TempLibrary {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        fn ui_with_vancouver() -> Arc<UiSelectionState> {
            let ui = Arc::new(UiSelectionState::new());
            ui.bbt_hints
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .quick_copy_style = "vancouver".to_owned();
            ui
        }

        fn vancouver_refmark_doc(has_bib: bool) -> String {
            refmark_doc("vancouver", has_bib)
        }

        fn refmark_doc(style: &str, has_bib: bool) -> String {
            let mut prefs = default_prefs(style, "en-US");
            prefs.field_type = "ReferenceMark".to_owned();
            prefs.has_bibliography = has_bib;
            prefs.bibliography_style_has_been_set = false;
            build_prefs_xml(&prefs, None)
        }

        // ---------------------------------------------------------------------
        // Unit tests: framing, command parsing, wire translation
        // ---------------------------------------------------------------------

        #[test]
        fn frame_encode_decode_roundtrip() {
            let stop = AtomicBool::new(false);
            let mut wire = Vec::new();
            wire.extend_from_slice(
                &encode_frame(0, br#"{"command":"addEditCitation","templateVersion":1}"#).unwrap(),
            );
            wire.extend_from_slice(
                &encode_frame(1, "[\"Field_setText\",[1,2,\"Müller — naïve\",true]]".as_bytes())
                    .unwrap(),
            );
            wire.extend_from_slice(&encode_frame(2, b"").unwrap());

            let mut cur = Cursor::new(wire);
            assert_eq!(
                read_frame(&mut cur, &stop, None).unwrap(),
                Some((
                    0,
                    r#"{"command":"addEditCitation","templateVersion":1}"#.to_owned()
                ))
            );
            assert_eq!(
                read_frame(&mut cur, &stop, None).unwrap(),
                Some((
                    1,
                    "[\"Field_setText\",[1,2,\"Müller — naïve\",true]]".to_owned()
                ))
            );
            assert_eq!(
                read_frame(&mut cur, &stop, None).unwrap(),
                Some((2, String::new()))
            );
            // Clean EOF at frame boundary
            assert_eq!(read_frame(&mut cur, &stop, None).unwrap(), None);
        }

        #[test]
        fn frame_rejects_oversized_and_truncated_frames() {
            let stop = AtomicBool::new(false);

            // Oversized frame declared in header (> 32 MiB)
            let mut huge_hdr = Vec::new();
            huge_hdr.extend_from_slice(&1u32.to_be_bytes());
            huge_hdr.extend_from_slice(&((MAX_FRAME_BYTES as u32) + 1).to_be_bytes());
            let mut cur = Cursor::new(huge_hdr);
            assert!(matches!(
                read_frame(&mut cur, &stop, None),
                Err(FrameError::TooLarge(n)) if n == (MAX_FRAME_BYTES as u32) + 1
            ));

            // Truncated header (3 bytes)
            let mut cur = Cursor::new(vec![0u8, 0, 1]);
            assert!(matches!(
                read_frame(&mut cur, &stop, None),
                Err(FrameError::TruncatedHeader)
            ));

            // Truncated payload (declares 10 bytes, only 4 available)
            let mut trunc_body = Vec::new();
            trunc_body.extend_from_slice(&7u32.to_be_bytes());
            trunc_body.extend_from_slice(&10u32.to_be_bytes());
            trunc_body.extend_from_slice(b"abcd");
            let mut cur = Cursor::new(trunc_body);
            assert!(matches!(
                read_frame(&mut cur, &stop, None),
                Err(FrameError::TruncatedPayload)
            ));

            // Invalid UTF-8 payload
            let mut bad_utf8 = Vec::new();
            bad_utf8.extend_from_slice(&2u32.to_be_bytes());
            bad_utf8.extend_from_slice(&2u32.to_be_bytes());
            bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
            let mut cur = Cursor::new(bad_utf8);
            assert!(matches!(
                read_frame(&mut cur, &stop, None),
                Err(FrameError::InvalidUtf8)
            ));
        }

        #[test]
        fn initial_command_parsing_modern_alias_and_legacy() {
            assert_eq!(
                parse_initial_command(r#"{"command": "addEditCitation", "templateVersion": 1}"#)
                    .unwrap(),
                "addEditCitation"
            );
            assert_eq!(
                parse_initial_command(
                    r#"{"command": "setDocumentPreferences", "templateVersion": 1}"#
                )
                .unwrap(),
                "setDocPrefs"
            );
            assert_eq!(
                parse_initial_command(r#""addEditBibliography""#).unwrap(),
                "addEditBibliography"
            );
            assert_eq!(
                parse_initial_command("  refresh  ").unwrap(),
                "refresh"
            );
            assert_eq!(
                parse_initial_command("setDocumentPreferences").unwrap(),
                "setDocPrefs"
            );
            for cmd in [
                "addEditCitation",
                "addEditBibliography",
                "addNote",
                "refresh",
                "removeCodes",
                "setDocPrefs",
                "addCitation",
                "editCitation",
                "addBibliography",
                "editBibliography",
            ] {
                assert_eq!(parse_initial_command(cmd).unwrap(), cmd);
            }
            assert!(parse_initial_command(r#"{"command":"unknownCommand"}"#).is_err());
            assert!(parse_initial_command("   ").is_err());
        }

        #[test]
        fn wire_translation_shapes_and_prefixes() {
            assert_eq!(
                strip_zotero_field_prefix("ADDIN ZOTERO_ITEM CSL_CITATION {}"),
                "ITEM CSL_CITATION {}"
            );
            assert_eq!(
                strip_zotero_field_prefix("ZOTERO_ITEM CSL_CITATION {}"),
                "ITEM CSL_CITATION {}"
            );
            assert_eq!(
                strip_zotero_field_prefix("ITEM CSL_CITATION {}"),
                "ITEM CSL_CITATION {}"
            );
            assert_eq!(
                strip_zotero_field_prefix("ZOTERO_BIBL {} CSL_BIBLIOGRAPHY"),
                "BIBL {} CSL_BIBLIOGRAPHY"
            );

            let mut wire = SessionWireState::default();
            wire.doc_id = Some(Value::from(1));
            wire.remember_field_id(Value::from(42));
            wire.remember_field_id(Value::from(43));

            let (m, a) = wire.encode_command(&ClientCommand {
                command: "Application.getActiveDocument".to_owned(),
                arguments: Vec::new(),
            });
            assert_eq!(m, "Application_getActiveDocument");
            assert_eq!(a, vec![json!(4)]);

            // Field.setText with a Run array -> converts to HTML string + is_rich = true
            let runs_val = serde_json::to_value(vec![
                Run {
                    t: "italic".to_owned(),
                    i: Some(1),
                    ..Default::default()
                },
                Run {
                    t: " plain".to_owned(),
                    ..Default::default()
                },
            ])
            .unwrap();
            let (m, a) = wire.encode_command(&ClientCommand {
                command: "Field.setText".to_owned(),
                arguments: vec![json!("1"), json!("42"), runs_val, json!(false)],
            });
            assert_eq!(m, "Field_setText");
            assert_eq!(
                a,
                vec![json!(1), json!(42), json!("{\\rtf {\\i{}italic} plain}"), json!(true)]
            );

            // The LibreOffice extension has no Document_convert: one Field_convert per field.
            let calls = wire.wire_calls(&ClientCommand {
                command: "Document.convert".to_owned(),
                arguments: vec![
                    json!("1"),
                    json!(["42", "43"]),
                    json!("Field"),
                    json!([1, 2]),
                ],
            });
            let field_convert = |id: i64, note: i64| {
                (
                    "Field_convert".to_owned(),
                    vec![json!(1), json!(id), json!("ReferenceMark"), json!(note)],
                )
            };
            assert_eq!(calls, vec![field_convert(42, 1), field_convert(43, 2)]);

            // Document.setBibliographyStyle preserves all 7 args
            let (m, a) = wire.encode_command(&ClientCommand {
                command: "Document.setBibliographyStyle".to_owned(),
                arguments: vec![
                    json!("1"),
                    json!(-720),
                    json!(720),
                    json!(240),
                    json!(240),
                    json!([]),
                    json!(0),
                ],
            });
            assert_eq!(m, "Document_setBibliographyStyle");
            assert_eq!(
                a,
                vec![json!(1), json!(-720), json!(720), json!(240), json!(240), json!([]), json!(0)]
            );
        }

        #[test]
        fn default_port_and_preferred_port_retry() {
            assert_eq!(DEFAULT_WORD_PROCESSOR_PORT, 23116);

            // Hold an OS-assigned port busy, start server targeting that port with retry_preferred
            let blocker = TcpListener::bind(("127.0.0.1", 0)).expect("bind blocker");
            let busy_port = blocker.local_addr().unwrap().port();

            let mut handle = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: busy_port,
                    fallback_ephemeral: true,
                    retry_preferred: true,
                    db_path: None,
                },
                ui_with_vancouver(),
            )
            .expect("start with fallback");

            assert!(handle.is_running());
            assert_eq!(handle.preferred_port(), busy_port);
            assert_ne!(handle.port(), busy_port);
            assert!(!handle.is_on_preferred_port());

            // Release the blocker: the retry thread should acquire busy_port within ~1-2s
            drop(blocker);
            let deadline = Instant::now() + Duration::from_secs(4);
            while !handle.is_on_preferred_port() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            assert!(
                handle.is_on_preferred_port(),
                "expected server to acquire preferred port {busy_port}, still on {}",
                handle.port()
            );
            assert_eq!(handle.port(), busy_port);

            handle.stop();
            assert!(!handle.is_running());
        }

        // ---------------------------------------------------------------------
        // Mock WordCraft / LibreOffice TCP client for full loopback E2E tests
        // ---------------------------------------------------------------------

        #[derive(Debug, Clone)]
        struct MockField {
            id: i64,
            code: String,
            text: String,
            note_index: i64,
        }

        struct MockWordProcessorClient {
            doc_id: i64,
            doc_data: String,
            fields: Vec<MockField>,
            next_field_id: i64,
            cursor: Option<i64>,
            alert_answer: i64,
            alerts: Vec<String>,
            bib_styles: Vec<Vec<Value>>,
            unlinked_ids: Vec<i64>,
            rpc_log: Vec<String>,
            get_text_ids: Vec<i64>,
            set_text_calls: Vec<(i64, String, bool)>,
            completed: bool,
            support_get_text: bool,
            support_activate: bool,
        }

        impl MockWordProcessorClient {
            fn new(doc_data: String) -> Self {
                Self {
                    doc_id: 1,
                    doc_data,
                    fields: Vec::new(),
                    next_field_id: 10,
                    cursor: None,
                    alert_answer: 1,
                    alerts: Vec::new(),
                    bib_styles: Vec::new(),
                    unlinked_ids: Vec::new(),
                    rpc_log: Vec::new(),
                    get_text_ids: Vec::new(),
                    set_text_calls: Vec::new(),
                    completed: false,
                    support_get_text: true,
                    support_activate: true,
                }
            }

            fn handle_rpc(&mut self, method: &str, args: &[Value]) -> Result<Value, String> {
                self.rpc_log.push(method.to_owned());
                match method {
                    "Application_getActiveDocument" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(4));
                        Ok(json!([4, self.doc_id]))
                    }
                    "Document_getDocumentData" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        Ok(Value::String(self.doc_data.clone()))
                    }
                    "Document_setDocumentData" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        self.doc_data = args
                            .get(1)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        Ok(Value::Null)
                    }
                    "Document_canInsertField" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        Ok(Value::Bool(true))
                    }
                    "Document_getFields" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let ids: Vec<Value> =
                            self.fields.iter().map(|f| Value::from(f.id)).collect();
                        let codes: Vec<Value> = self
                            .fields
                            .iter()
                            .map(|f| Value::String(f.code.clone()))
                            .collect();
                        let notes: Vec<Value> = self
                            .fields
                            .iter()
                            .map(|f| Value::from(f.note_index))
                            .collect();
                        Ok(json!([ids, codes, notes]))
                    }
                    "Document_cursorInField" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        if let Some(cid) = self.cursor
                            && let Some(f) = self.fields.iter().find(|f| f.id == cid)
                        {
                            return Ok(json!([f.id, f.code, f.note_index]));
                        }
                        Ok(Value::Null)
                    }
                    "Document_insertField" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let id = self.next_field_id;
                        self.next_field_id += 1;
                        let note_type = args.get(2).and_then(Value::as_i64).unwrap_or(0);
                        let field = MockField {
                            id,
                            code: String::new(),
                            text: String::new(),
                            note_index: if note_type > 0 { 1 } else { 0 },
                        };
                        self.cursor = Some(id);
                        self.fields.push(field.clone());
                        Ok(json!([field.id, field.code, field.note_index]))
                    }
                    "Field_getText" => {
                        if !self.support_get_text {
                            return Err("unknown method Field_getText".to_owned());
                        }
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let fid = args
                            .get(1)
                            .and_then(Value::as_i64)
                            .expect("integer field_id");
                        self.get_text_ids.push(fid);
                        let text = self
                            .fields
                            .iter()
                            .find(|f| f.id == fid)
                            .map(|f| f.text.clone())
                            .unwrap_or_default();
                        Ok(Value::String(text))
                    }
                    "Field_setCode" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let fid = args
                            .get(1)
                            .and_then(Value::as_i64)
                            .expect("integer field_id");
                        let code = args
                            .get(2)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        self.fields
                            .iter_mut()
                            .find(|f| f.id == fid)
                            .expect("field exists for Field_setCode")
                            .code = code;
                        Ok(Value::Null)
                    }
                    "Field_setText" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let fid = args
                            .get(1)
                            .and_then(Value::as_i64)
                            .expect("integer field_id");
                        let raw = args.get(2).and_then(Value::as_str).unwrap_or("");
                        let is_rich = args.get(3).and_then(Value::as_bool).unwrap_or(false);
                        self.set_text_calls.push((fid, raw.to_owned(), is_rich));
                        let visible = if is_rich {
                            let inner = raw
                                .strip_prefix("{\\rtf ")
                                .and_then(|s| s.strip_suffix('}'))
                                .unwrap_or(raw);
                            runs_to_plain(&html_to_runs(inner))
                        } else {
                            raw.to_owned()
                        };
                        self.fields
                            .iter_mut()
                            .find(|f| f.id == fid)
                            .expect("field exists for Field_setText")
                            .text = visible;
                        Ok(Value::Null)
                    }
                    "Field_removeCode" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let fid = args
                            .get(1)
                            .and_then(Value::as_i64)
                            .expect("integer field_id");
                        self.unlinked_ids.push(fid);
                        self.fields.retain(|f| f.id != fid);
                        if self.cursor == Some(fid) {
                            self.cursor = None;
                        }
                        Ok(Value::Null)
                    }
                    "Field_delete" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        let fid = args
                            .get(1)
                            .and_then(Value::as_i64)
                            .expect("integer field_id");
                        self.fields.retain(|f| f.id != fid);
                        if self.cursor == Some(fid) {
                            self.cursor = None;
                        }
                        Ok(Value::Null)
                    }
                    "Field_select" => Ok(Value::Null),
                    "Document_setBibliographyStyle" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        assert_eq!(args.len(), 7);
                        self.bib_styles.push(args.to_vec());
                        Ok(Value::Null)
                    }
                    "Document_displayAlert" => {
                        assert_eq!(args.first().and_then(Value::as_i64), Some(self.doc_id));
                        self.alerts.push(
                            args.get(1)
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                        );
                        Ok(Value::from(self.alert_answer))
                    }
                    "Document_activate" => {
                        if !self.support_activate {
                            return Err(format!("unknown method {method}"));
                        }
                        Ok(Value::Null)
                    }
                    "Document_complete" => {
                        self.completed = true;
                        Ok(Value::Null)
                    }
                    other => Err(format!("unexpected RPC method: {other}")),
                }
            }

            fn run(&mut self, port: u16, initial_payload: &str) {
                let mut stream =
                    TcpStream::connect(("127.0.0.1", port)).expect("connect to wp server");
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .expect("set client read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(10)))
                    .expect("set client write timeout");
                write_frame(&mut stream, 0, initial_payload).expect("send initial command");

                let never_stop = AtomicBool::new(false);
                let mut expected_txid = 1u32;
                for _ in 0..200 {
                    let Some((txid, payload)) =
                        read_frame(&mut stream, &never_stop, None).expect("read server RPC")
                    else {
                        break;
                    };
                    assert_eq!(txid, expected_txid, "server txid should be monotonic");
                    expected_txid += 1;

                    let arr: Vec<Value> =
                        serde_json::from_str(&payload).expect("server RPC JSON array");
                    let method = arr[0].as_str().expect("method name").to_owned();
                    let args = arr[1].as_array().cloned().unwrap_or_default();

                    let reply_str = match self.handle_rpc(&method, &args) {
                        Ok(v) => v.to_string(),
                        Err(msg) => format!("ERR:{msg}"),
                    };
                    write_frame(&mut stream, txid, &reply_str).expect("write client reply");
                    if method == "Document_complete" {
                        break;
                    }
                }
            }
        }

        fn citation_field(id: i64, item_key: &str, stale_text: &str) -> MockField {
            let code = format!(
                "ITEM CSL_CITATION {}",
                json!({
                    "citationID": format!("cit{id:05}"),
                    "properties": {
                        "formattedCitation": stale_text,
                        "plainCitation": stale_text,
                        "noteIndex": 0
                    },
                    "citationItems": [{
                        "id": id,
                        "uris": [format!("http://zotero.org/users/local/znlocal0/items/{item_key}")]
                    }],
                    "schema": zn_zport::integration::CITATION_SCHEMA
                })
            );
            MockField {
                id,
                code,
                text: stale_text.to_owned(),
                note_index: 0,
            }
        }

        // ---------------------------------------------------------------------
        // Full loopback TCP E2E tests
        // ---------------------------------------------------------------------

        #[test]
        fn e2e_refresh_updates_citation_and_bibliography() {
            let lib = TempLibrary::new("refresh");
            let ui = ui_with_vancouver();
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(true));
            client.fields.push(citation_field(101, "AAAAAAA1", "(stale)"));
            client.fields.push(MockField {
                id: 102,
                code: r#"BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY"#.to_owned(),
                text: "{Bibliography}".to_owned(),
                note_index: 0,
            });

            client.run(srv.port(), r#"{"command":"refresh","templateVersion":1}"#);

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            // Zotero never sends it; WordCraft shows its refusal instead of "done".
            assert!(!client.rpc_log.iter().any(|m| m == "Document_cleanup"));
            assert!(
                client.alerts.is_empty(),
                "unexpected alerts: {:?}",
                client.alerts
            );
            assert!(
                client.fields[0].text.contains('1') && client.fields[0].text != "(stale)",
                "citation text should be refreshed: {:?}",
                client.fields[0].text
            );
            assert_eq!(
                client.bib_styles.len(),
                1,
                "expected Document_setBibliographyStyle to be called once"
            );
            assert!(
                client.fields[1].text.contains("Deep learning for radiology"),
                "bibliography should contain cited title: {:?}",
                client.fields[1].text
            );
            assert!(client.doc_data.contains("bibliographyStyleHasBeenSet=\"1\""));

            srv.stop();
        }

        #[test]
        fn e2e_list_has_the_titles_and_the_spacing_of_its_style() {
            let lib = TempLibrary::new("spacing");
            let db = RusqliteBackend::open_library(&lib.db_path).expect("open temp library");
            create_item(
                &db,
                json!({
                    "itemType": "journalArticle",
                    "title": "Sleep and memory: a five-year study",
                    "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                    "date": "2020"
                })
                .as_object()
                .unwrap(),
                None,
                CreateItemOptions {
                    key: Some("SSSSSSS1".to_owned()),
                    ..Default::default()
                },
            )
            .expect("create item SSSSSSS1");
            drop(db);
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                ui_with_vancouver(),
            )
            .expect("start wp server");

            // First line, indent, line spacing, space after an entry, tab stops, number of tab stops.
            for (style, title, format) in [
                ("apa", "Sleep and memory: A five-year study", json!([-720, 720, 480, 0, [], 0])),
                ("vancouver", "Sleep and memory: a five-year study", json!([-264, 264, 240, 240, [264], 1])),
            ] {
                let mut client = MockWordProcessorClient::new(refmark_doc(style, true));
                client.fields.push(citation_field(101, "SSSSSSS1", "(stale)"));
                client.fields.push(MockField {
                    id: 102,
                    code: r#"BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY"#.to_owned(),
                    text: "{Bibliography}".to_owned(),
                    note_index: 0,
                });
                client.run(srv.port(), r#"{"command":"refresh","templateVersion":1}"#);

                assert!(client.fields[1].text.contains(title), "{style}: {}", client.fields[1].text);
                assert_eq!(client.bib_styles.len(), 1, "{style}");
                assert_eq!(json!(client.bib_styles[0][1..]), format, "{style}");
            }
            srv.stop();
        }

        #[test]
        fn e2e_remove_codes_unlinks_citations() {
            let lib = TempLibrary::new("remove");
            let ui = ui_with_vancouver();
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            client.fields.push(citation_field(201, "AAAAAAA1", "(1)"));
            client.fields.push(citation_field(202, "BBBBBBB2", "(2)"));
            client.alert_answer = 1; // Confirm unlink

            client.run(srv.port(), r#"{"command":"removeCodes","templateVersion":1}"#);

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            assert!(
                client
                    .alerts
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains("unlink")),
                "expected unlink confirmation alert, got {:?}",
                client.alerts
            );
            assert!(client.fields.is_empty(), "all fields should be unlinked");
            assert_eq!(client.unlinked_ids, vec![202, 201]);

            srv.stop();
        }

        #[test]
        fn e2e_add_edit_citation_answers_dialog_and_inserts_field() {
            let lib = TempLibrary::new("add-cite");
            let ui = ui_with_vancouver();
            // Only the engine runs: no window has ever polled for dialogs.
            let wake_count = Arc::new(AtomicUsize::new(0));
            let wake_counter = Arc::clone(&wake_count);
            set_dialog_wake(
                &ui,
                Box::new(move || {
                    wake_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            );

            let news = Arc::<zn_base::wake_signal::WakeSignal>::default();
            ui.activity().tell_with(Arc::clone(&news));

            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            // Background thread acting as the window the wake opens.
            let answer_ui = Arc::clone(&ui);
            let answer_wakes = Arc::clone(&wake_count);
            let answer_db_path = lib.db_path.clone();
            let answerer = thread::spawn(move || {
                let slot = slot_for(&answer_ui);
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    let pending = {
                        let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.state.pending_dialog.clone()
                    };
                    if let Some(dlg) = pending
                        && answer_wakes.load(Ordering::SeqCst) > 0
                    {
                        assert_eq!(dlg.kind, DialogKind::Citation);
                        assert!(news.seen() >= 2, "the window hears of the connection, and of the dialog");
                        let db = RusqliteBackend::open_library(&answer_db_path)
                            .expect("open temp db in answerer");
                        let http = DisabledHttpBackend;
                        let ctx = RouteCtx {
                            db: &db,
                            db_path: Some(&answer_db_path),
                            ui_selection: &answer_ui,
                            http: &http,
                        };
                        let fmt = AppFormatter::for_request(&ctx);
                        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                        let next = guard
                            .state
                            .answer_dialog(
                                &db,
                                &fmt,
                                &dlg.id,
                                &dlg.secret,
                                Some(json!({ "items": [{ "key": "AAAAAAA1" }] })),
                                now_ms(),
                            )
                            .expect("answer citation dialog");
                        guard.parked = next;
                        slot.notify_all();
                        return;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                panic!("timed out waiting for pending Citation dialog");
            });

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            client.run(
                srv.port(),
                r#"{"command":"addEditCitation","templateVersion":1}"#,
            );

            answerer.join().expect("dialog answerer thread");

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            assert_eq!(
                wake_count.load(Ordering::SeqCst),
                1,
                "one window should be opened for the citation dialog"
            );
            assert!(
                client.alerts.is_empty(),
                "unexpected alerts: {:?}",
                client.alerts
            );
            assert_eq!(client.fields.len(), 1, "should have inserted one citation field");
            assert!(
                client.fields[0].code.starts_with("ITEM CSL_CITATION {"),
                "unexpected field code: {}",
                client.fields[0].code
            );
            assert!(
                client.fields[0].code.contains("AAAAAAA1"),
                "field code should reference AAAAAAA1: {}",
                client.fields[0].code
            );
            assert!(
                client.fields[0].text.contains('1') && client.fields[0].text.len() <= 6,
                "unexpected formatted citation text: {:?}",
                client.fields[0].text
            );
            assert!(client.rpc_log.iter().any(|m| m == "Document_insertField"));
            assert!(client.rpc_log.iter().any(|m| m == "Field_setCode"));
            assert!(client.rpc_log.iter().any(|m| m == "Field_setText"));
            assert!(client.rpc_log.iter().any(|m| m == "Document_complete"));

            srv.stop();
        }

        #[test]
        fn e2e_a_dialog_no_window_can_show_alerts_and_the_next_command_works() {
            let lib = TempLibrary::new("no-window");
            let ui = ui_with_vancouver();
            set_dialog_wake(&ui, Box::new(|| Err(anyhow::anyhow!("no display"))));
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            client.run(srv.port(), "addEditCitation");
            assert!(client.completed, "log={:?}", client.rpc_log);
            assert_eq!(client.alerts.len(), 1, "{:?}", client.alerts);
            assert!(client.alerts[0].contains("not showing its citation dialog"));
            assert!(client.fields.is_empty(), "the empty field is removed again");

            // Document preferences say so too, and leave the document as it was.
            let before = client.doc_data.clone();
            client.run(srv.port(), "setDocPrefs");
            assert_eq!(client.alerts.len(), 2, "{:?}", client.alerts);
            assert_eq!(client.doc_data, before);

            client.fields.push(citation_field(501, "AAAAAAA1", "(stale)"));
            client.completed = false;
            client.run(srv.port(), "refresh");
            assert!(client.completed, "log={:?}", client.rpc_log);
            assert_ne!(client.fields[0].text, "(stale)");

            srv.stop();
        }

        #[test]
        fn e2e_minimal_client_without_get_text_or_activate_completes_refresh() {
            let lib = TempLibrary::new("minimal");
            let ui = ui_with_vancouver();
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            client.support_get_text = false;
            client.support_activate = false;
            client.fields.push(citation_field(301, "BBBBBBB2", "(old)"));

            client.run(srv.port(), "refresh");

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            assert!(
                client.alerts.is_empty(),
                "unexpected alerts: {:?}",
                client.alerts
            );
            assert!(
                client.fields[0].text.contains('1') && client.fields[0].text != "(old)",
                "citation text should be updated even without Field_getText: {:?}",
                client.fields[0].text
            );

            srv.stop();
        }

        #[test]
        fn e2e_set_doc_prefs_minimizes_rpcs_and_uses_plain_set_text() {
            let lib = TempLibrary::new("set-doc-prefs-opt");
            let ui = ui_with_vancouver();
            {
                let slot = slot_for(&ui);
                let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = guard.state.poll_dialogs(now_ms());
            }

            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let answer_ui = Arc::clone(&ui);
            let answer_db_path = lib.db_path.clone();
            let answerer = thread::spawn(move || {
                let slot = slot_for(&answer_ui);
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    let pending = {
                        let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.state.pending_dialog.clone()
                    };
                    if let Some(dlg) = pending {
                        assert_eq!(dlg.kind, DialogKind::DocPrefs);
                        let db = RusqliteBackend::open_library(&answer_db_path)
                            .expect("open temp db in answerer");
                        let http = DisabledHttpBackend;
                        let ctx = RouteCtx {
                            db: &db,
                            db_path: Some(&answer_db_path),
                            ui_selection: &answer_ui,
                            http: &http,
                        };
                        let fmt = AppFormatter::for_request(&ctx);
                        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                        let next = guard
                            .state
                            .answer_dialog(
                                &db,
                                &fmt,
                                &dlg.id,
                                &dlg.secret,
                                Some(json!({
                                    "style": "apa",
                                    "locale": "en-US",
                                    "fieldType": "ReferenceMark"
                                })),
                                now_ms(),
                            )
                            .expect("answer DocPrefs dialog");
                        guard.parked = next;
                        slot.notify_all();
                        return;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                panic!("timed out waiting for pending DocPrefs dialog");
            });

            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(true));
            client.fields.push(citation_field(101, "AAAAAAA1", "(1)"));
            client.fields.push(citation_field(102, "BBBBBBB2", "(2)"));
            client.fields.push(MockField {
                id: 103,
                code: "BIBL {} CSL_BIBLIOGRAPHY".to_owned(),
                text: "1. Existing bib".to_owned(),
                note_index: 0,
            });

            client.run(
                srv.port(),
                r#"{"command":"setDocPrefs","templateVersion":1}"#,
            );

            answerer.join().expect("doc prefs answerer");

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            assert!(client.alerts.is_empty(), "unexpected alerts: {:?}", client.alerts);

            // In-text -> in-text style switch should only call Document_getFields once (not 3x)
            let get_fields_count = client
                .rpc_log
                .iter()
                .filter(|m| m.as_str() == "Document_getFields")
                .count();
            assert_eq!(
                get_fields_count, 1,
                "expected 1 Document_getFields call, got {get_fields_count}; log={:?}",
                client.rpc_log
            );

            // Field_getText should ONLY be queried for the bibliography field (103), never citations
            assert_eq!(
                client.get_text_ids,
                vec![103],
                "expected Field_getText only for bibliography field 103, got {:?}",
                client.get_text_ids
            );

            // Plain APA citations should be written with is_rich = false (no RTF wrapper)
            for cite_id in [101i64, 102i64] {
                let (_, raw, is_rich) = client
                    .set_text_calls
                    .iter()
                    .find(|(id, _, _)| *id == cite_id)
                    .expect("citation Field_setText call");
                assert!(
                    !is_rich,
                    "expected plain APA citation {cite_id} to send isRich=false, got raw={raw:?}"
                );
                assert!(
                    !raw.starts_with("{\\rtf"),
                    "plain citation {cite_id} should not be wrapped in RTF: {raw:?}"
                );
            }
            // Bibliography still uses rich text
            let (_, bib_raw, bib_rich) = client
                .set_text_calls
                .iter()
                .find(|(id, _, _)| *id == 103)
                .expect("bib Field_setText call");
            assert!(*bib_rich, "bibliography should use isRich=true; raw={bib_raw:?}");

            srv.stop();
        }

        #[test]
        fn e2e_refresh_and_remove_codes_call_get_fields_once() {
            let lib = TempLibrary::new("single-get-fields");
            let ui = ui_with_vancouver();
            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            // 1. Refresh: 1 Document_getFields total, Field_getText called for editable citations
            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            client.fields.push(citation_field(201, "AAAAAAA1", "(old)"));
            client.fields.push(citation_field(202, "BBBBBBB2", "(old2)"));
            client.run(srv.port(), "refresh");

            assert!(client.completed, "refresh should complete; log={:?}", client.rpc_log);
            assert_eq!(
                client
                    .rpc_log
                    .iter()
                    .filter(|m| m.as_str() == "Document_getFields")
                    .count(),
                1,
                "refresh should call Document_getFields once; log={:?}",
                client.rpc_log
            );
            assert_eq!(
                client.get_text_ids,
                vec![201, 202],
                "refresh should still query Field_getText for editable citations"
            );

            // 2. removeCodes: 1 Document_getFields total and 0 Field_getText calls
            let mut unlink_client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            unlink_client.fields.push(citation_field(301, "AAAAAAA1", "(1)"));
            unlink_client.fields.push(citation_field(302, "BBBBBBB2", "(2)"));
            unlink_client.run(srv.port(), "removeCodes");

            assert!(
                unlink_client.completed,
                "removeCodes should complete; log={:?}",
                unlink_client.rpc_log
            );
            assert_eq!(
                unlink_client
                    .rpc_log
                    .iter()
                    .filter(|m| m.as_str() == "Document_getFields")
                    .count(),
                1,
                "removeCodes should call Document_getFields once; log={:?}",
                unlink_client.rpc_log
            );
            assert!(
                unlink_client.get_text_ids.is_empty(),
                "removeCodes should not call Field_getText; got {:?}",
                unlink_client.get_text_ids
            );
            assert_eq!(unlink_client.unlinked_ids.len(), 2);

            srv.stop();
        }

        #[test]
        fn e2e_edit_existing_citation_shows_items_and_updates_in_place() {
            let lib = TempLibrary::new("edit-existing-cite");
            let ui = ui_with_vancouver();

            // Mark UI present BEFORE starting the client so `IntegrationState::ui_available`
            // reliably queues the interactive citation dialog instead of racing with the answerer.
            {
                let slot = slot_for(&ui);
                let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = guard.state.poll_dialogs(now_ms());
            }

            let mut srv = WordProcessorServerHandle::start_with_shared(
                WordProcessorServerConfig {
                    port: 0,
                    fallback_ephemeral: true,
                    retry_preferred: false,
                    db_path: Some(lib.db_path.clone()),
                },
                Arc::clone(&ui),
            )
            .expect("start wp server");

            let ui_answer = Arc::clone(&ui);
            let db_path_answer = lib.db_path.clone();
            let seen_items = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
            let seen_items_bg = Arc::clone(&seen_items);
            let answerer = thread::spawn(move || {
                let db = RusqliteBackend::open_library(&db_path_answer).expect("open db");
                let http = DisabledHttpBackend;
                let route_ctx = RouteCtx {
                    db: &db,
                    db_path: Some(&db_path_answer),
                    ui_selection: &ui_answer,
                    http: &http,
                };
                let fmt = AppFormatter::for_request(&route_ctx);
                let slot = slot_for(&ui_answer);

                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    {
                        let mut shared = slot.lock().unwrap();
                        let _ = shared.state.poll_dialogs(now_ms());
                        if let Some(dlg) = shared.state.pending_dialog.clone() {
                            assert_eq!(dlg.kind, DialogKind::Citation);
                            let items = dlg.payload["items"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            *seen_items_bg.lock().unwrap() = items;
                            let next = shared
                                .state
                                .answer_dialog(
                                    &db,
                                    &fmt,
                                    &dlg.id,
                                    &dlg.secret,
                                    Some(json!({
                                        "items": [
                                            { "key": "AAAAAAA1", "existing": 0, "locator": "77", "label": "page" },
                                            { "key": "BBBBBBB2" }
                                        ]
                                    })),
                                    now_ms(),
                                )
                                .expect("answer citation dialog");
                            shared.parked = next;
                            drop(shared);
                            slot.notify_all();
                            break;
                        }
                    }
                    assert!(Instant::now() < deadline, "timed out waiting for edit citation dialog");
                    thread::sleep(Duration::from_millis(10));
                }
            });

            // Existing citation with upstream Zotero quirks (CITATION keyword, numeric locator,
            // string date-parts year, synced user URI, embedded-only coauthor ref, LibreOffice RND suffix).
            let mut client = MockWordProcessorClient::new(vancouver_refmark_doc(false));
            let existing_code = concat!(
                r#"CITATION CSL_CITATION {"#,
                r#""citationID":"editme01","#,
                r#""properties":{"formattedCitation":"(1,2)","plainCitation":"(1,2)","noteIndex":0},"#,
                r#""citationItems":["#,
                r#"{"id":101,"uris":["http://zotero.org/users/55555/items/AAAAAAA1"],"locator":12,"label":0,"itemData":{"id":101,"title":"Alpha Paper","author":[{"family":"Alpha","given":"Ann"}],"issued":{"date-parts":[["2020"]]}}},"#,
                r#"{"id":102,"uris":["http://zotero.org/users/55555/items/EMBEDDED"],"itemData":{"id":102,"title":"Coauthor Embedded Ref","editor":[{"family":"Turing","given":"Alan"}],"issued":{"date-parts":[["2021"]]}}}"#,
                r#"]}"#,
                r#" RNDxyz987654"#
            );
            client.fields.push(MockField {
                id: 501,
                code: existing_code.to_owned(),
                text: "(1,2)".to_owned(),
                note_index: 0,
            });
            client.cursor = Some(501);
            client.run(
                srv.port(),
                r#"{"command":"addEditCitation","templateVersion":1}"#,
            );

            answerer.join().expect("dialog answerer thread");

            assert!(client.completed, "expected Document_complete; log={:?}", client.rpc_log);
            assert!(
                !client.rpc_log.iter().any(|m| m == "Document_insertField"),
                "editing existing citation must NOT insert a new field; log={:?}",
                client.rpc_log
            );
            assert_eq!(client.fields.len(), 1, "field count must stay 1");
            assert!(
                client.fields[0].code.contains("AAAAAAA1") && client.fields[0].code.contains("BBBBBBB2"),
                "updated field code should contain both items: {}",
                client.fields[0].code
            );
            assert!(
                client.fields[0].code.contains("\"locator\":\"77\""),
                "updated locator should be written: {}",
                client.fields[0].code
            );
            assert!(
                client.fields[0]
                    .code
                    .contains("http://zotero.org/users/55555/items/AAAAAAA1"),
                "synced Zotero URI should be preserved: {}",
                client.fields[0].code
            );

            let shown = seen_items.lock().unwrap();
            assert_eq!(shown.len(), 2, "dialog must show both existing cited items");
            assert_eq!(shown[0]["key"], json!("AAAAAAA1"));
            assert_eq!(shown[0]["locator"], json!("12"));
            assert_eq!(shown[0]["label"], json!("page"));
            assert_eq!(shown[0]["year"], json!("2020"));
            assert_eq!(shown[1]["key"], Value::Null);
            assert_eq!(shown[1]["title"], json!("Coauthor Embedded Ref"));
            assert_eq!(shown[1]["creators"], json!("Turing"));
            assert_eq!(shown[1]["year"], json!("2021"));

            srv.stop();
        }
    }
}
