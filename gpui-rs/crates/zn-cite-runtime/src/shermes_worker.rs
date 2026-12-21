//! Persistent Static Hermes (`zinc-citeproc-worker`) NDJSON v1 sidecar worker on desktop.
//!
//! Spawns one child process communicating via newline-delimited JSON on stdin/stdout, owned by a
//! dedicated worker thread that enforces per-request timeouts through [`WorkerHealth`]. On timeout,
//! the watchdog kills the child immediately (via a kill handle independent of the I/O streams so
//! it can never deadlock); `read_line` unblocks with EOF, the worker reports
//! [`FailureKind::TimedOut`] and marks itself dead, and `CiteRuntime` falls back to citeproc-rs and
//! lazily respawns a fresh binary on the next request.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use serde_json::{Map, Value, json};

use crate::citeproc_js::JsFormatOutput;
use crate::worker_health::{self, EngineFailure, FailureKind, ThreadAlive, WorkerHealth};

/// Protocol version spoken by this host (`zinc-citeproc-worker` NDJSON v1).
const PROTOCOL_VERSION: u64 = 1;
/// Windows process creation flag preventing a console window from flashing when spawning the sidecar.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Heap budget for document sessions: above it (after GC) least-recently-used sessions are dropped.
const SESSION_MEMORY_BUDGET_BYTES: u64 = 320 * 1024 * 1024;
/// After this long with no requests following work, run one idle `gc`.
const IDLE_COLLECT_AFTER: Duration = Duration::from_secs(2);
/// Grace period for the child process to exit after sending `shutdown` and closing stdin.
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
/// One small item formatted to warm a `CSL.Engine`.
const PREWARM_ITEMS_JSON: &str = r#"[{"id":"zn-prewarm","type":"article-journal","title":"Warm-up","author":[{"family":"Zinc","given":"A"}],"container-title":"Journal","issued":{"date-parts":[[2024]]}}]"#;

type KillFn = Arc<dyn Fn() + Send + Sync>;
type WaitFn = Arc<dyn Fn() + Send + Sync>;

struct Transport {
    writer: Box<dyn Write + Send>,
    reader: BufReader<Box<dyn Read + Send>>,
    next_id: u64,
}

enum RequestError {
    /// Worker replied `{"ok": false, "error": "..."}`; the process is still alive.
    Remote(String),
    /// Pipe/EOF/malformed-response failure; the process must be considered dead.
    Transport(String),
}

enum Request {
    FormatItems {
        args: [String; 5],
        reply: Sender<Result<JsFormatOutput>>,
    },
    FormatDocument {
        args: [String; 5],
        reply: Sender<Result<JsFormatOutput>>,
    },
    Session {
        op: String,
        args_json: String,
        reply: Sender<Result<String>>,
    },
    #[cfg(test)]
    EngineBuilds {
        reply: Sender<Result<u64>>,
    },
    LocaleCompare {
        a: String,
        b: String,
        locales: Option<Value>,
        options: Option<Value>,
        reply: Sender<Result<i32>>,
    },
    Shutdown,
}

/// Handle to a persistent `zinc-citeproc-worker` sidecar process.
pub(crate) struct ShermesWorker {
    tx: Mutex<Sender<Request>>,
    health: Arc<WorkerHealth>,
    kill_fn: KillFn,
}

impl ShermesWorker {
    /// Spawn `zinc-citeproc-worker` at `worker_path` (supporting `wsl:<linux-path>` on Windows)
    /// and verify the NDJSON v1 `ping` handshake within `timeout`.
    pub fn spawn(worker_path: &Path, timeout: Duration) -> Result<Self> {
        let mut cmd = build_command(worker_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn zinc-citeproc-worker at {}",
                worker_path.display()
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("zinc-citeproc-worker stdin pipe unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("zinc-citeproc-worker stdout pipe unavailable"))?;

        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
        let kill_slot = Arc::clone(&child_slot);
        let kill_fn: KillFn = Arc::new(move || {
            if let Ok(mut guard) = kill_slot.lock()
                && let Some(c) = guard.as_mut()
            {
                let _ = c.kill();
            }
        });
        let wait_fn: WaitFn = Arc::new(move || {
            wait_for_child_exit(&child_slot);
        });

        Self::spawn_inner(
            Box::new(stdout),
            Box::new(stdin),
            kill_fn,
            wait_fn,
            timeout,
        )
    }

    /// Construct a worker over caller-supplied reader/writer streams and kill callback (tests).
    #[cfg(test)]
    pub(crate) fn spawn_with_transport<R, W, K>(
        reader: R,
        writer: W,
        kill_fn: K,
        timeout: Duration,
    ) -> Result<Self>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
        K: Fn() + Send + Sync + 'static,
    {
        Self::spawn_inner(
            Box::new(reader),
            Box::new(writer),
            Arc::new(kill_fn),
            Arc::new(|| {}),
            timeout,
        )
    }

    fn spawn_inner(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        kill_fn: KillFn,
        wait_fn: WaitFn,
        timeout: Duration,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Request>();
        let (init_tx, init_rx) = mpsc::channel::<Result<()>>();
        let health = WorkerHealth::new(timeout);
        let thread_health = Arc::clone(&health);
        let thread_kill = Arc::clone(&kill_fn);
        let thread_wait = Arc::clone(&wait_fn);

        let spawned = thread::Builder::new()
            .name("zn-citeproc-shermes".to_owned())
            .spawn(move || {
                // Dropped last: marks the worker dead (and stops the watchdog) however it exits.
                let _alive = ThreadAlive(Arc::clone(&thread_health));
                let mut transport = Transport {
                    writer,
                    reader: BufReader::new(reader),
                    next_id: 1,
                };

                let watchdog_kill = Arc::clone(&thread_kill);
                if let Err(e) =
                    thread_health.spawn_watchdog("zn-citeproc-shermes-watchdog", move || {
                        watchdog_kill();
                    })
                {
                    thread_kill();
                    drop(transport);
                    thread_wait();
                    let _ = init_tx.send(Err(anyhow!(
                        "failed to start Static Hermes watchdog: {e}"
                    )));
                    return;
                }

                // Handshake: verify NDJSON v1 `ping` within `timeout`.
                if let Err(err) = verify_ping(&mut transport, &thread_health) {
                    thread_kill();
                    drop(transport);
                    thread_wait();
                    let _ = init_tx.send(Err(err));
                    return;
                }

                let _ = init_tx.send(Ok(()));

                let mut dirty = false;
                loop {
                    let req = match rx.recv_timeout(IDLE_COLLECT_AFTER) {
                        Ok(req) => req,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if dirty {
                                dirty = false;
                                if let Err(err) = run_idle_gc(&mut transport, &thread_health) {
                                    log::debug!(
                                        "zinc-citeproc-worker idle gc failed: {err:#}; shutting down"
                                    );
                                    thread_kill();
                                    drop(transport);
                                    thread_wait();
                                    return;
                                }
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };

                    if matches!(req, Request::Shutdown) {
                        send_shutdown(&mut transport);
                        drop(transport);
                        thread_wait();
                        return;
                    }

                    dirty = true;
                    let keep_going = serve(req, &mut transport, &thread_health);
                    if !keep_going {
                        thread_health.mark_dead();
                        thread_kill();
                        drop(transport);
                        thread_wait();
                        return;
                    }
                }

                send_shutdown(&mut transport);
                drop(transport);
                thread_wait();
            });

        if let Err(e) = spawned {
            kill_fn();
            wait_fn();
            return Err(anyhow!("failed to spawn zn-citeproc-shermes thread: {e}"));
        }

        match health.await_reply(&init_rx) {
            Ok(Ok(())) => Ok(Self {
                tx: Mutex::new(tx),
                health,
                kill_fn,
            }),
            Ok(Err(err)) => {
                kill_fn();
                Err(err)
            }
            Err(err) => {
                kill_fn();
                Err(err)
            }
        }
    }

    /// Whether the worker is still alive and serving requests.
    pub fn is_alive(&self) -> bool {
        self.health.is_alive()
    }

    /// Stop the worker cleanly and wait until its thread exits (tests).
    #[cfg(test)]
    pub fn shut_down_for_test(&self) {
        let _ = self.send(Request::Shutdown);
        if !self.health.wait_stopped(SHUTDOWN_WAIT_TIMEOUT) {
            (self.kill_fn)();
            let _ = self.health.wait_stopped(Duration::from_secs(2));
        }
    }

    fn send(&self, req: Request) -> Result<()> {
        self.tx
            .lock()
            .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?
            .send(req)
            .map_err(|_| {
                self.health.mark_dead();
                EngineFailure::stopped()
            })
    }

    pub fn format_items(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply, rx) = mpsc::channel();
        let args = [style_xml, locale_xml, items_json, mode, output_format].map(str::to_owned);
        self.send(Request::FormatItems { args, reply })?;
        self.health.await_reply(&rx)?
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply, rx) = mpsc::channel();
        let args =
            [style_xml, locale_xml, items_json, clusters_json, output_format].map(str::to_owned);
        self.send(Request::FormatDocument { args, reply })?;
        self.health.await_reply(&rx)?
    }

    /// Queue a warm-up `format_items` call with [`PREWARM_ITEMS_JSON`] and return immediately.
    pub fn prewarm(&self, style_xml: &str, locale_xml: &str) -> Result<()> {
        let (reply, _rx) = mpsc::channel();
        let args = [style_xml, locale_xml, PREWARM_ITEMS_JSON, "both", "text"].map(str::to_owned);
        self.send(Request::FormatItems { args, reply })
    }

    /// Run a persistent document-session operation (`__znSession`).
    pub fn session_call(&self, op: &str, args_json: String) -> Result<String> {
        let (reply, rx) = mpsc::channel();
        self.send(Request::Session {
            op: op.to_owned(),
            args_json,
            reply,
        })?;
        self.health.await_reply(&rx)?
    }

    /// Cumulative number of `CSL.Engine` instances built since worker startup.
    #[cfg(test)]
    pub fn engine_builds(&self) -> u64 {
        let (reply, rx) = mpsc::channel();
        if self.send(Request::EngineBuilds { reply }).is_err() {
            return 0;
        }
        self.health
            .await_reply(&rx)
            .ok()
            .and_then(Result::ok)
            .unwrap_or(0)
    }

    /// Compare two strings using the worker's statically linked ICU4X collator.
    pub fn locale_compare(
        &self,
        a: &str,
        b: &str,
        locales: Option<Value>,
        options: Option<Value>,
    ) -> Result<i32> {
        let (reply, rx) = mpsc::channel();
        self.send(Request::LocaleCompare {
            a: a.to_owned(),
            b: b.to_owned(),
            locales,
            options,
            reply,
        })?;
        self.health.await_reply(&rx)?
    }
}

impl Drop for ShermesWorker {
    fn drop(&mut self) {
        let _ = self.send(Request::Shutdown);
        if !self.health.wait_stopped(SHUTDOWN_WAIT_TIMEOUT) {
            (self.kill_fn)();
        }
    }
}

fn build_command(worker_path: &Path) -> Command {
    #[cfg(windows)]
    if let Some(linux_path) = worker_path.to_str().and_then(|s| s.strip_prefix("wsl:")) {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("wsl");
        cmd.arg("-e").arg(linux_path);
        cmd.creation_flags(CREATE_NO_WINDOW);
        return cmd;
    }

    #[allow(unused_mut)]
    let mut cmd = Command::new(worker_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn wait_for_child_exit(child_slot: &Arc<Mutex<Option<Child>>>) {
    let deadline = Instant::now() + SHUTDOWN_WAIT_TIMEOUT;
    loop {
        let exited = {
            let Ok(mut guard) = child_slot.lock() else {
                return;
            };
            let Some(child) = guard.as_mut() else {
                return;
            };
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    guard.take();
                    true
                }
                Ok(None) => false,
            }
        };
        if exited {
            return;
        }
        if Instant::now() >= deadline {
            if let Ok(mut guard) = child_slot.lock()
                && let Some(mut child) = guard.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn verify_ping(transport: &mut Transport, health: &WorkerHealth) -> Result<()> {
    health.begin();
    let res = send_and_recv(transport, "ping", Map::new());
    let timed_out = health.end();
    if timed_out {
        return Err(EngineFailure::timed_out(health.timeout()));
    }
    match res {
        Ok(val) => {
            let version = val.get("version").and_then(Value::as_u64);
            if version != Some(PROTOCOL_VERSION) {
                return Err(anyhow!(
                    "unsupported zinc-citeproc-worker protocol version: {val}"
                ));
            }
            let citeproc_ver = val
                .get("citeproc_version")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let engine = val
                .get("engine")
                .and_then(Value::as_str)
                .unwrap_or("static-hermes");
            let lean = val.get("lean").and_then(Value::as_bool).unwrap_or(false);
            log::info!(
                "zinc-citeproc-worker ready (protocol v{PROTOCOL_VERSION}, citeproc-js {citeproc_ver}, engine={engine}, lean={lean})"
            );
            Ok(())
        }
        Err(RequestError::Remote(msg)) => Err(anyhow!("zinc-citeproc-worker ping failed: {msg}")),
        Err(RequestError::Transport(msg)) => {
            Err(anyhow!("zinc-citeproc-worker ping failed: {msg}"))
        }
    }
}

fn run_idle_gc(transport: &mut Transport, health: &WorkerHealth) -> Result<()> {
    health.begin();
    let res = send_and_recv(transport, "gc", Map::new());
    let timed_out = health.end();
    if timed_out {
        return Err(EngineFailure::timed_out(health.timeout()));
    }
    match res {
        Ok(_) | Err(RequestError::Remote(_)) => Ok(()),
        Err(RequestError::Transport(msg)) => Err(anyhow!(msg)),
    }
}

fn send_shutdown(transport: &mut Transport) {
    let id = transport.next_id;
    transport.next_id = transport.next_id.wrapping_add(1);
    let msg = json!({ "id": id, "op": "shutdown" });
    if let Ok(mut buf) = serde_json::to_vec(&msg) {
        buf.push(b'\n');
        let _ = transport.writer.write_all(&buf);
        let _ = transport.writer.flush();
    }
}

fn send_and_recv(
    transport: &mut Transport,
    op: &str,
    mut fields: Map<String, Value>,
) -> std::result::Result<Value, RequestError> {
    let id = transport.next_id;
    transport.next_id = transport.next_id.wrapping_add(1);
    fields.insert("id".to_owned(), Value::from(id));
    fields.insert("op".to_owned(), Value::from(op));

    let mut line = serde_json::to_vec(&Value::Object(fields))
        .map_err(|e| RequestError::Transport(format!("failed to serialize request: {e}")))?;
    line.push(b'\n');
    transport
        .writer
        .write_all(&line)
        .map_err(|e| RequestError::Transport(format!("failed to write to worker stdin: {e}")))?;
    transport
        .writer
        .flush()
        .map_err(|e| RequestError::Transport(format!("failed to flush worker stdin: {e}")))?;

    let mut resp_line = String::new();
    loop {
        resp_line.clear();
        let n = transport.reader.read_line(&mut resp_line).map_err(|e| {
            RequestError::Transport(format!("failed to read from worker stdout: {e}"))
        })?;
        if n == 0 {
            return Err(RequestError::Transport(
                "worker closed stdout unexpectedly".to_owned(),
            ));
        }
        if !resp_line.trim().is_empty() {
            break;
        }
    }

    let resp: Value = serde_json::from_str(&resp_line)
        .map_err(|e| RequestError::Transport(format!("invalid JSON from worker: {e}")))?;
    let Some(obj) = resp.as_object() else {
        return Err(RequestError::Transport(
            "worker response was not a JSON object".to_owned(),
        ));
    };
    if obj.get("id").and_then(Value::as_u64) != Some(id) {
        return Err(RequestError::Transport(format!(
            "worker response id mismatch (expected {id}): {}",
            resp_line.trim()
        )));
    }
    match obj.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
        Some(false) => {
            let err = obj
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown worker error")
                .to_owned();
            Err(RequestError::Remote(err))
        }
        None => Err(RequestError::Transport(
            "worker response missing boolean 'ok' field".to_owned(),
        )),
    }
}

/// Convert a transport failure into the right [`EngineFailure`] depending on whether the watchdog
/// fired.
fn transport_failure(health: &WorkerHealth, timed_out: bool, msg: String) -> anyhow::Error {
    if timed_out {
        EngineFailure::timed_out(health.timeout())
    } else {
        EngineFailure::new(
            FailureKind::Stopped,
            format!("citeproc worker stopped unexpectedly: {msg}"),
        )
    }
}

/// Handle one request on the worker thread. Returns `false` if the worker transport died or timed
/// out and the worker thread should tear down and exit.
///
/// Marks `health` dead *before* sending a fatal error reply so callers observing the error always
/// see `!worker.is_alive()` without racing the worker loop's teardown.
fn serve(req: Request, transport: &mut Transport, health: &WorkerHealth) -> bool {
    health.begin();
    match req {
        Request::FormatItems { args, reply } => {
            let (out, ok) = handle_format(transport, health, "format_items", &args);
            if !ok {
                health.mark_dead();
            }
            let _ = reply.send(out);
            ok
        }
        Request::FormatDocument { args, reply } => {
            let (out, ok) = handle_format(transport, health, "format_document", &args);
            if !ok {
                health.mark_dead();
            }
            let _ = reply.send(out);
            ok
        }
        Request::Session {
            op,
            args_json,
            reply,
        } => {
            let (out, ok) = handle_session(transport, health, &op, &args_json);
            if !ok {
                health.mark_dead();
            }
            let _ = reply.send(out);
            ok
        }
        #[cfg(test)]
        Request::EngineBuilds { reply } => {
            let res = send_and_recv(transport, "engine_builds", Map::new());
            let timed_out = health.end();
            match res {
                Ok(v) if !timed_out => {
                    let n = v.as_u64().unwrap_or(0);
                    let _ = reply.send(Ok(n));
                    true
                }
                Ok(_) => {
                    health.mark_dead();
                    let _ = reply.send(Err(EngineFailure::timed_out(health.timeout())));
                    false
                }
                Err(RequestError::Remote(msg)) if !timed_out => {
                    let _ = reply.send(Err(anyhow!("{msg}")));
                    true
                }
                Err(RequestError::Remote(_)) => {
                    health.mark_dead();
                    let _ = reply.send(Err(EngineFailure::timed_out(health.timeout())));
                    false
                }
                Err(RequestError::Transport(msg)) => {
                    health.mark_dead();
                    let _ = reply.send(Err(transport_failure(health, timed_out, msg)));
                    false
                }
            }
        }
        Request::LocaleCompare {
            a,
            b,
            locales,
            options,
            reply,
        } => {
            let mut fields = Map::new();
            fields.insert("a".to_owned(), Value::from(a));
            fields.insert("b".to_owned(), Value::from(b));
            if let Some(l) = locales {
                fields.insert("locales".to_owned(), l);
            }
            if let Some(o) = options {
                fields.insert("options".to_owned(), o);
            }
            let res = send_and_recv(transport, "locale_compare", fields);
            let timed_out = health.end();
            match res {
                Ok(v) if !timed_out => {
                    let parsed = v
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| anyhow!("locale_compare returned invalid value: {v}"));
                    let _ = reply.send(parsed);
                    true
                }
                Ok(_) => {
                    health.mark_dead();
                    let _ = reply.send(Err(EngineFailure::timed_out(health.timeout())));
                    false
                }
                Err(RequestError::Remote(msg)) if !timed_out => {
                    let _ = reply.send(Err(anyhow!("{msg}")));
                    true
                }
                Err(RequestError::Remote(_)) => {
                    health.mark_dead();
                    let _ = reply.send(Err(EngineFailure::timed_out(health.timeout())));
                    false
                }
                Err(RequestError::Transport(msg)) => {
                    health.mark_dead();
                    let _ = reply.send(Err(transport_failure(health, timed_out, msg)));
                    false
                }
            }
        }
        Request::Shutdown => {
            let _ = health.end();
            health.mark_dead();
            false
        }
    }
}

fn format_fields(op: &str, args: &[String; 5]) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("style_xml".to_owned(), Value::from(args[0].as_str()));
    fields.insert("locale_xml".to_owned(), Value::from(args[1].as_str()));
    fields.insert("items_json".to_owned(), Value::from(args[2].as_str()));
    if op == "format_items" {
        fields.insert("mode".to_owned(), Value::from(args[3].as_str()));
    } else {
        fields.insert("clusters_json".to_owned(), Value::from(args[3].as_str()));
    }
    fields.insert("output_format".to_owned(), Value::from(args[4].as_str()));
    fields
}

fn parse_format_output(op: &str, val: Value) -> Result<JsFormatOutput> {
    serde_json::from_value(val).with_context(|| format!("failed to parse {op} result"))
}

fn handle_format(
    transport: &mut Transport,
    health: &WorkerHealth,
    op: &str,
    args: &[String; 5],
) -> (Result<JsFormatOutput>, bool) {
    let first = send_and_recv(transport, op, format_fields(op, args));
    match first {
        Ok(val) => {
            let timed_out = health.end();
            if timed_out {
                return (Err(EngineFailure::timed_out(health.timeout())), false);
            }
            (parse_format_output(op, val), true)
        }
        Err(RequestError::Transport(msg)) => {
            let timed_out = health.end();
            (Err(transport_failure(health, timed_out, msg)), false)
        }
        Err(RequestError::Remote(msg)) => {
            if health.take_timeout() {
                let _ = health.end();
                return (Err(EngineFailure::timed_out(health.timeout())), false);
            }
            let err = anyhow!("{msg}");
            if !worker_health::is_out_of_memory(&err) {
                let timed_out = health.end();
                if timed_out {
                    return (Err(EngineFailure::timed_out(health.timeout())), false);
                }
                return (Err(err), true);
            }

            // OOM: clear cached engines, run GC, and retry once.
            if !matches!(
                send_and_recv(transport, "clear_engines", Map::new()),
                Ok(_) | Err(RequestError::Remote(_))
            ) {
                let timed_out = health.end();
                return (
                    Err(transport_failure(
                        health,
                        timed_out,
                        "failed to clear engines after OOM".to_owned(),
                    )),
                    false,
                );
            }
            if !matches!(
                send_and_recv(transport, "gc", Map::new()),
                Ok(_) | Err(RequestError::Remote(_))
            ) {
                let timed_out = health.end();
                return (
                    Err(transport_failure(
                        health,
                        timed_out,
                        "failed to collect garbage after OOM".to_owned(),
                    )),
                    false,
                );
            }

            let retry = send_and_recv(transport, op, format_fields(op, args));
            let timed_out = health.end();
            if timed_out {
                return (Err(EngineFailure::timed_out(health.timeout())), false);
            }
            match retry {
                Ok(val) => (parse_format_output(op, val), true),
                Err(RequestError::Remote(retry_msg)) => (Err(anyhow!("{retry_msg}")), true),
                Err(RequestError::Transport(retry_msg)) => {
                    (Err(transport_failure(health, false, retry_msg)), false)
                }
            }
        }
    }
}

fn session_fields(session_op: &str, args_json: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("session_op".to_owned(), Value::from(session_op));
    fields.insert("args_json".to_owned(), Value::from(args_json));
    fields
}

fn session_result_string(val: Value) -> String {
    match val {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

fn query_allocated_bytes(
    transport: &mut Transport,
    op: &str,
) -> std::result::Result<u64, RequestError> {
    let val = send_and_recv(transport, op, Map::new())?;
    Ok(val
        .get("allocated_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0))
}

fn query_session_count(transport: &mut Transport) -> std::result::Result<u64, RequestError> {
    let val = send_and_recv(transport, "session", session_fields("stats", "{}"))?;
    let raw = session_result_string(val);
    let parsed = serde_json::from_str::<Value>(&raw).ok();
    Ok(parsed
        .as_ref()
        .and_then(|v| v.get("sessions"))
        .and_then(Value::as_u64)
        .unwrap_or(0))
}

fn evict_sessions(transport: &mut Transport, keep: u64) -> std::result::Result<(), RequestError> {
    let args = format!("{{\"keep\":{keep}}}");
    match send_and_recv(transport, "session", session_fields("evict", &args)) {
        Ok(_) | Err(RequestError::Remote(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

fn relieve_session_memory(transport: &mut Transport) -> std::result::Result<(), RequestError> {
    let mut allocated = query_allocated_bytes(transport, "heap_stats")?;
    if allocated <= SESSION_MEMORY_BUDGET_BYTES {
        return Ok(());
    }
    allocated = query_allocated_bytes(transport, "gc")?;
    while allocated > SESSION_MEMORY_BUDGET_BYTES {
        let count = query_session_count(transport)?;
        if count <= 1 {
            break;
        }
        log::debug!(
            "citeproc Static Hermes heap {allocated} bytes over session budget: dropping oldest of {count} sessions"
        );
        evict_sessions(transport, count - 1)?;
        allocated = query_allocated_bytes(transport, "gc")?;
    }
    Ok(())
}

fn handle_session(
    transport: &mut Transport,
    health: &WorkerHealth,
    op: &str,
    args_json: &str,
) -> (Result<String>, bool) {
    let mut result: Result<String> =
        match send_and_recv(transport, "session", session_fields(op, args_json)) {
            Ok(val) => Ok(session_result_string(val)),
            Err(RequestError::Transport(msg)) => {
                let timed_out = health.end();
                return (Err(transport_failure(health, timed_out, msg)), false);
            }
            Err(RequestError::Remote(msg)) => {
                if health.take_timeout() {
                    let _ = health.end();
                    return (Err(EngineFailure::timed_out(health.timeout())), false);
                }
                let err = anyhow!("{msg}");
                if !worker_health::is_out_of_memory(&err) {
                    let timed_out = health.end();
                    if timed_out {
                        return (Err(EngineFailure::timed_out(health.timeout())), false);
                    }
                    return (Err(err), true);
                }

                // Heap exhausted: drop all sessions and cached engines, collect, and retry `open`.
                if let Err(RequestError::Transport(e)) = evict_sessions(transport, 0) {
                    let timed_out = health.end();
                    return (Err(transport_failure(health, timed_out, e)), false);
                }
                if let Err(RequestError::Transport(e)) =
                    send_and_recv(transport, "clear_engines", Map::new())
                {
                    let timed_out = health.end();
                    return (Err(transport_failure(health, timed_out, e)), false);
                }
                if let Err(RequestError::Transport(e)) = query_allocated_bytes(transport, "gc") {
                    let timed_out = health.end();
                    return (Err(transport_failure(health, timed_out, e)), false);
                }

                if op == "open" {
                    match send_and_recv(transport, "session", session_fields(op, args_json)) {
                        Ok(val) => Ok(session_result_string(val)),
                        Err(RequestError::Remote(retry_msg)) => Err(anyhow!("{retry_msg}")),
                        Err(RequestError::Transport(retry_msg)) => {
                            let timed_out = health.end();
                            return (Err(transport_failure(health, timed_out, retry_msg)), false);
                        }
                    }
                } else {
                    Err(anyhow!(
                        "ZN_SESSION_MISSING: sessions were dropped to free memory"
                    ))
                }
            }
        };

    if op == "open"
        && result.is_ok()
        && let Err(RequestError::Transport(msg)) = relieve_session_memory(transport)
    {
        let timed_out = health.end();
        return (Err(transport_failure(health, timed_out, msg)), false);
    }

    let timed_out = health.end();
    if timed_out {
        result = Err(EngineFailure::timed_out(health.timeout()));
        return (result, false);
    }
    (result, true)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Condvar;

    struct PipeInner {
        buf: VecDeque<u8>,
        closed: bool,
    }

    #[derive(Clone)]
    pub(crate) struct Pipe(Arc<(Mutex<PipeInner>, Condvar)>);

    impl Pipe {
        pub fn new() -> Self {
            Self(Arc::new((
                Mutex::new(PipeInner {
                    buf: VecDeque::new(),
                    closed: false,
                }),
                Condvar::new(),
            )))
        }

        pub fn close(&self) {
            let (lock, cvar) = &*self.0;
            let mut inner = lock.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            cvar.notify_all();
        }
    }

    impl Read for Pipe {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let (lock, cvar) = &*self.0;
            let mut inner = lock.lock().unwrap_or_else(|e| e.into_inner());
            while inner.buf.is_empty() && !inner.closed {
                inner = cvar.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
            if inner.buf.is_empty() {
                return Ok(0);
            }
            let n = out.len().min(inner.buf.len());
            for slot in out.iter_mut().take(n) {
                *slot = inner.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for Pipe {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            let (lock, cvar) = &*self.0;
            let mut inner = lock.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "pipe closed",
                ));
            }
            inner.buf.extend(data);
            cvar.notify_all();
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Spawn a mock NDJSON v1 worker using in-process pipes and a user-supplied request handler.
    /// `handler` receives `(op, request_json)` and returns either `Ok(result_json)` or
    /// `Err(error_message)`. Returning `None` simulates stalling / EOF without sending a reply.
    pub(crate) fn spawn_mock_worker<F>(
        timeout: Duration,
        mut handler: F,
    ) -> (ShermesWorker, Arc<std::sync::atomic::AtomicBool>)
    where
        F: FnMut(&str, &Value) -> Option<std::result::Result<Value, String>> + Send + 'static,
    {
        let req_pipe = Pipe::new();
        let resp_pipe = Pipe::new();
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shutdown_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let req_r = req_pipe.clone();
        let mut resp_w = resp_pipe.clone();
        let shutdown_flag = Arc::clone(&shutdown_seen);
        let req_close_on_kill = req_pipe.clone();
        let resp_close_on_kill = resp_pipe.clone();
        let killed_flag = Arc::clone(&killed);

        thread::spawn(move || {
            let mut reader = BufReader::new(req_r);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    break;
                };
                let id = val.get("id").cloned().unwrap_or(Value::Null);
                let op = val
                    .get("op")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if op == "shutdown" {
                    shutdown_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    let reply = json!({ "id": id, "ok": true, "result": true });
                    let _ = writeln!(resp_w, "{reply}");
                    let _ = resp_w.flush();
                    break;
                }
                let Some(outcome) = handler(&op, &val) else {
                    // Simulate hang or abrupt exit.
                    continue;
                };
                let reply = match outcome {
                    Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                    Err(error) => json!({ "id": id, "ok": false, "error": error }),
                };
                if writeln!(resp_w, "{reply}").is_err() || resp_w.flush().is_err() {
                    break;
                }
            }
            resp_w.close();
        });

        let kill_fn = move || {
            killed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            req_close_on_kill.close();
            resp_close_on_kill.close();
        };

        let worker = ShermesWorker::spawn_with_transport(resp_pipe, req_pipe, kill_fn, timeout)
            .expect("mock worker handshake should succeed");
        (worker, shutdown_seen)
    }

    pub(crate) fn ping_ok() -> Value {
        json!({
            "version": 1,
            "citeproc_version": "2.4.63",
            "engine": "static-hermes",
            "lean": true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[test]
    fn ping_format_engine_builds_locale_compare_and_shutdown() {
        let builds = Arc::new(AtomicU64::new(0));
        let b = Arc::clone(&builds);
        let (worker, shutdown_seen) = spawn_mock_worker(Duration::from_secs(5), move |op, req| {
            Some(match op {
                "ping" => Ok(ping_ok()),
                "format_items" => {
                    b.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(req["mode"], "both");
                    Ok(json!({
                        "citations": ["(Smith, 2024)"],
                        "bibliography": "Smith, A. (2024)."
                    }))
                }
                "format_document" => Ok(json!({
                    "citations": ["(Smith, 2024)", "(Ibid.)"],
                    "bibliography": "Smith, A. (2024)."
                })),
                "engine_builds" => Ok(json!(b.load(Ordering::SeqCst))),
                "locale_compare" => {
                    let a = req["a"].as_str().unwrap_or("");
                    let b = req["b"].as_str().unwrap_or("");
                    Ok(json!(a.cmp(b) as i32))
                }
                "gc" => Ok(json!({ "allocated_bytes": 1024 })),
                other => Err(format!("unexpected op: {other}")),
            })
        });

        assert!(worker.is_alive());
        let out = worker
            .format_items("<style/>", "<locale/>", "[]", "both", "text")
            .unwrap();
        assert_eq!(out.citations, vec!["(Smith, 2024)"]);
        assert_eq!(out.bibliography, "Smith, A. (2024).");
        let doc = worker
            .format_document("<style/>", "<locale/>", "[]", "[]", "text")
            .unwrap();
        assert_eq!(doc.citations.len(), 2);
        assert_eq!(worker.engine_builds(), 1);
        assert_eq!(worker.locale_compare("a", "b", None, None).unwrap(), -1);
        assert_eq!(worker.locale_compare("z", "a", None, None).unwrap(), 1);

        drop(worker);
        // The mock child thread runs independently of the host worker thread (mock `wait_fn` is a
        // no-op), so allow it a brief window to read the queued `shutdown` line from the pipe.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !shutdown_seen.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(shutdown_seen.load(Ordering::SeqCst));
    }

    #[test]
    fn bad_ping_version_fails_spawn() {
        let req_pipe = Pipe::new();
        let resp_pipe = Pipe::new();
        let req_r = req_pipe.clone();
        let mut resp_w = resp_pipe.clone();
        thread::spawn(move || {
            let mut r = BufReader::new(req_r);
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            let _ = writeln!(
                resp_w,
                "{}",
                json!({"id": 1, "ok": true, "result": {"version": 99}})
            );
            let _ = resp_w.flush();
        });
        let req_k = req_pipe.clone();
        let resp_k = resp_pipe.clone();
        let err = ShermesWorker::spawn_with_transport(
            resp_pipe,
            req_pipe,
            move || {
                req_k.close();
                resp_k.close();
            },
            Duration::from_secs(5),
        )
        .err()
        .expect("wrong protocol version must fail");
        assert!(err.to_string().contains("protocol version"), "{err:#}");
    }

    #[test]
    fn remote_error_preserves_session_prefixes_and_keeps_worker_alive() {
        let (worker, _) = spawn_mock_worker(Duration::from_secs(5), |op, req| {
            Some(match op {
                "ping" => Ok(ping_ok()),
                "session" => match req["session_op"].as_str() {
                    Some("missing") => Err("ZN_SESSION_MISSING: no session".to_owned()),
                    Some("stale") => Err("ZN_SESSION_STALE: unknown cluster".to_owned()),
                    Some("bad") => Err("ZN_SESSION_BAD: invalid args".to_owned()),
                    _ => Ok(json!(r#"{"ok":true}"#)),
                },
                _ => Ok(json!(true)),
            })
        });

        for (sop, prefix) in [
            ("missing", "ZN_SESSION_MISSING:"),
            ("stale", "ZN_SESSION_STALE:"),
            ("bad", "ZN_SESSION_BAD:"),
        ] {
            let err = worker.session_call(sop, "{}".to_owned()).unwrap_err();
            assert!(
                err.to_string().starts_with(prefix),
                "expected prefix {prefix}, got {err:#}"
            );
            assert!(worker.is_alive());
        }
    }

    #[test]
    fn timeout_kills_child_reports_timed_out_and_marks_dead() {
        let (worker, _) = spawn_mock_worker(Duration::from_millis(200), |op, _| {
            if op == "ping" {
                Some(Ok(ping_ok()))
            } else {
                // Stall indefinitely; watchdog must kill the pipe and unblock read_line.
                None
            }
        });

        let err = worker
            .format_items("<style/>", "<locale/>", "[]", "both", "text")
            .unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(FailureKind::TimedOut),
            "{err:#}"
        );
        assert!(!worker.is_alive());
    }

    #[test]
    fn unexpected_eof_reports_stopped_and_marks_dead() {
        let req_pipe = Pipe::new();
        let resp_pipe = Pipe::new();
        let req_r = req_pipe.clone();
        let mut resp_w = resp_pipe.clone();
        thread::spawn(move || {
            let mut r = BufReader::new(req_r);
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            let _ = writeln!(resp_w, "{}", json!({"id": 1, "ok": true, "result": ping_ok()}));
            let _ = resp_w.flush();
            line.clear();
            let _ = r.read_line(&mut line);
            // Crash without replying.
            resp_w.close();
        });
        let req_k = req_pipe.clone();
        let resp_k = resp_pipe.clone();
        let worker = ShermesWorker::spawn_with_transport(
            resp_pipe,
            req_pipe,
            move || {
                req_k.close();
                resp_k.close();
            },
            Duration::from_secs(5),
        )
        .unwrap();

        let err = worker
            .format_items("<style/>", "<locale/>", "[]", "both", "text")
            .unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(FailureKind::Stopped),
            "{err:#}"
        );
        assert!(!worker.is_alive());
    }

    #[test]
    fn session_oom_evicts_clears_gcs_and_retries_open() {
        let oom_once = Arc::new(AtomicBool::new(true));
        let ops_log = Arc::new(Mutex::new(Vec::<String>::new()));
        let oom_flag = Arc::clone(&oom_once);
        let log_ref = Arc::clone(&ops_log);
        let heap = Arc::new(AtomicU64::new(500 * 1024 * 1024));
        let heap_ref = Arc::clone(&heap);
        let sessions = Arc::new(AtomicU64::new(3));
        let sessions_ref = Arc::clone(&sessions);

        let (worker, _) = spawn_mock_worker(Duration::from_secs(5), move |op, req| {
            if op != "ping" {
                let label = if op == "session" {
                    format!("session:{}", req["session_op"].as_str().unwrap_or(""))
                } else {
                    op.to_owned()
                };
                log_ref.lock().unwrap().push(label);
            }
            Some(match op {
                "ping" => Ok(ping_ok()),
                "session" => match req["session_op"].as_str() {
                    Some("open") => {
                        if oom_flag.swap(false, Ordering::SeqCst) {
                            Err("JS heap allocation failed".to_owned())
                        } else {
                            Ok(json!(r#"{"citationCount":1}"#))
                        }
                    }
                    Some("evict") => {
                        let args: Value =
                            serde_json::from_str(req["args_json"].as_str().unwrap_or("{}")).unwrap();
                        let keep = args["keep"].as_u64().unwrap_or(0);
                        sessions_ref.store(keep, Ordering::SeqCst);
                        heap_ref.store(100 * 1024 * 1024 + keep * 50 * 1024 * 1024, Ordering::SeqCst);
                        Ok(json!(r#"{"evicted":true}"#))
                    }
                    Some("stats") => {
                        Ok(json!(format!(r#"{{"sessions":{}}}"#, sessions_ref.load(Ordering::SeqCst))))
                    }
                    _ => Ok(json!(r#"{}"#)),
                },
                "clear_engines" => Ok(json!(true)),
                "heap_stats" => Ok(json!({ "allocated_bytes": 450 * 1024 * 1024 })),
                "gc" => Ok(json!({ "allocated_bytes": heap_ref.load(Ordering::SeqCst) })),
                other => Err(format!("unexpected op: {other}")),
            })
        });

        let raw = worker
            .session_call("open", r#"{"key":"doc"}"#.to_owned())
            .expect("open should retry after OOM recovery");
        assert_eq!(raw, r#"{"citationCount":1}"#);

        let log = ops_log.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![
                "session:open",
                "session:evict",
                "clear_engines",
                "gc",
                "session:open",
                "heap_stats",
                "gc",
            ]
        );
    }

    #[test]
    fn session_open_evicts_oldest_until_under_budget() {
        let sessions = Arc::new(AtomicU64::new(3));
        let sessions_ref = Arc::clone(&sessions);
        let (worker, _) = spawn_mock_worker(Duration::from_secs(5), move |op, req| {
            Some(match op {
                "ping" => Ok(ping_ok()),
                "session" => match req["session_op"].as_str() {
                    Some("open") => Ok(json!(r#"{"ok":true}"#)),
                    Some("stats") => {
                        Ok(json!(format!(r#"{{"sessions":{}}}"#, sessions_ref.load(Ordering::SeqCst))))
                    }
                    Some("evict") => {
                        let args: Value =
                            serde_json::from_str(req["args_json"].as_str().unwrap_or("{}")).unwrap();
                        sessions_ref.store(args["keep"].as_u64().unwrap_or(0), Ordering::SeqCst);
                        Ok(json!(r#"{}"#))
                    }
                    _ => Ok(json!(r#"{}"#)),
                },
                "heap_stats" => Ok(json!({ "allocated_bytes": 400 * 1024 * 1024 })),
                "gc" => {
                    let s = sessions_ref.load(Ordering::SeqCst);
                    let bytes = if s > 1 {
                        350 * 1024 * 1024
                    } else {
                        200 * 1024 * 1024
                    };
                    Ok(json!({ "allocated_bytes": bytes }))
                }
                _ => Ok(json!(true)),
            })
        });

        let _ = worker.session_call("open", "{}".to_owned()).unwrap();
        assert_eq!(sessions.load(Ordering::SeqCst), 1);
    }
}
