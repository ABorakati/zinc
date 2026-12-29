use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use futures::Stream;
use futures::channel::{mpsc, oneshot};
use futures::executor::block_on;
use futures::future::{Either, select};
use futures::io::{AsyncRead, AsyncWrite};
use futures::sink::SinkExt;

use crate::client::connect_with_byte_streams;
use crate::error::{AcpError, AcpResult};
use crate::types::{ClientConfig, ShutdownReport};

const STDOUT_CHUNK_BYTES: usize = 8192;
const STDOUT_CHANNEL_CAPACITY: usize = 64;
const STDERR_TAIL_MAX_BYTES: usize = 64 * 1024;
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Generic launch specification for an installed ACP-capable agent executable.
///
/// The runner executes `executable` directly with `std::process::Command`
/// (no shell, no OS sandbox, no registry lookup or auto-execution).
/// `env_overrides` are layered on top of the inherited environment so the
/// agent's own existing sign-in and configuration keep working natively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpCommandSpec {
    pub executable: PathBuf,
    pub argv: Vec<String>,
    pub env_overrides: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

impl AcpCommandSpec {
    /// Construct a command spec with empty `argv` and `env_overrides`.
    pub fn new(executable: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            argv: Vec::new(),
            env_overrides: BTreeMap::new(),
            cwd: cwd.into(),
        }
    }

    /// Validate executable, arguments, environment overrides, and working
    /// directory before launching a subprocess.
    pub fn validate(&self) -> AcpResult<()> {
        let exe_os = self.executable.as_os_str();
        if exe_os.is_empty() {
            return Err(AcpError::InvalidConfig(
                "executable path must not be empty".to_string(),
            ));
        }
        if let Some(s) = exe_os.to_str() {
            if s.trim().is_empty() {
                return Err(AcpError::InvalidConfig(
                    "executable path must not be blank".to_string(),
                ));
            }
            if s.contains('\0') {
                return Err(AcpError::InvalidConfig(
                    "executable path must not contain NUL bytes".to_string(),
                ));
            }
        } else if exe_os.as_encoded_bytes().contains(&0) {
            return Err(AcpError::InvalidConfig(
                "executable path must not contain NUL bytes".to_string(),
            ));
        }

        for (idx, arg) in self.argv.iter().enumerate() {
            if arg.contains('\0') {
                return Err(AcpError::InvalidConfig(format!(
                    "argv[{idx}] must not contain NUL bytes"
                )));
            }
        }

        for (key, value) in &self.env_overrides {
            if key.is_empty() {
                return Err(AcpError::InvalidConfig(
                    "env_overrides key must not be empty".to_string(),
                ));
            }
            if key.contains('=') || key.contains('\0') {
                return Err(AcpError::InvalidConfig(format!(
                    "env_overrides key {key:?} contains forbidden character ('=' or NUL)"
                )));
            }
            if value.contains('\0') {
                return Err(AcpError::InvalidConfig(format!(
                    "env_overrides value for {key:?} must not contain NUL bytes"
                )));
            }
        }

        if self.cwd.as_os_str().is_empty() {
            return Err(AcpError::InvalidConfig("cwd must not be empty".to_string()));
        }
        if !self.cwd.is_dir() {
            return Err(AcpError::InvalidConfig(format!(
                "cwd {:?} does not exist or is not a directory",
                self.cwd
            )));
        }

        Ok(())
    }
}

/// Bounded ring buffer capturing the trailing bytes of a child process's
/// stderr for diagnostics when an agent fails to start or exits unexpectedly.
#[derive(Clone, Debug)]
pub struct StderrTail {
    inner: Arc<Mutex<VecDeque<u8>>>,
}

impl StderrTail {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn push_bytes(&self, bytes: &[u8]) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for &b in bytes {
            if guard.len() == STDERR_TAIL_MAX_BYTES {
                guard.pop_front();
            }
            guard.push_back(b);
        }
    }

    /// Snapshot the captured stderr tail as lossy UTF-8 if non-empty.
    pub fn snapshot(&self) -> Option<String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return None;
        }
        let bytes: Vec<u8> = guard.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        if text.is_empty() { None } else { Some(text) }
    }
}

enum WriterMsg {
    Data(Vec<u8>),
    Flush,
    Close,
}

/// Async `futures::io::AsyncWrite` handle forwarding bytes to the child
/// process's stdin pipe via a dedicated writer thread.
pub struct ProcessStdin {
    tx: Option<std_mpsc::Sender<WriterMsg>>,
}

impl ProcessStdin {
    /// Signal EOF to the child process's stdin without waiting for exit.
    pub fn close_now(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WriterMsg::Close);
        }
    }
}

impl Drop for ProcessStdin {
    fn drop(&mut self) {
        self.close_now();
    }
}

impl AsyncWrite for ProcessStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Some(tx) = self.tx.as_ref() else {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "child stdin already closed",
            )));
        };
        tx.send(WriterMsg::Data(buf.to_vec()))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "child stdin writer closed"))?;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(tx) = self.tx.as_ref() else {
            return Poll::Ready(Ok(()));
        };
        tx.send(WriterMsg::Flush)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "child stdin writer closed"))?;
        Poll::Ready(Ok(()))
    }

    fn poll_close(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.close_now();
        Poll::Ready(Ok(()))
    }
}

/// Async `futures::io::AsyncRead` handle reading bytes from the child
/// process's stdout pipe via a dedicated reader thread with backpressure.
pub struct ProcessStdout {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl AsyncRead for ProcessStdout {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }

        if self.buf.is_empty() {
            match Pin::new(&mut self.rx).poll_next(cx) {
                Poll::Ready(Some(chunk)) => {
                    self.buf.extend(chunk);
                }
                Poll::Ready(None) => return Poll::Ready(Ok(0)),
                Poll::Pending => return Poll::Pending,
            }
        }

        let n = out.len().min(self.buf.len());
        for slot in &mut out[..n] {
            *slot = self.buf.pop_front().unwrap_or(0);
        }
        Poll::Ready(Ok(n))
    }
}

/// Running installed ACP subprocess with piped stdio and process-tree teardown.
///
/// On Windows, the child is placed in a kill-on-close Job Object so forced
/// shutdown (or even a crash of Zinc) terminates the whole process tree.
/// On Unix, the child is placed in its own process group (`pgid == pid`).
/// No OS sandbox is applied; the agent runs as the current user with its own
/// existing login state.
pub struct AcpProcess {
    child: Option<Child>,
    close_tx: Option<std_mpsc::Sender<WriterMsg>>,
    stderr_tail: StderrTail,
    #[cfg(windows)]
    job: Option<platform::WinJob>,
    #[cfg(unix)]
    pgid: Option<u32>,
}

impl AcpProcess {
    /// Validate `spec` and spawn the agent directly without a shell.
    pub fn spawn(spec: &AcpCommandSpec) -> AcpResult<(Self, ProcessStdout, ProcessStdin)> {
        spec.validate()?;

        let mut cmd = Command::new(&spec.executable);
        cmd.args(&spec.argv)
            .current_dir(&spec.cwd)
            .envs(&spec.env_overrides)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        platform::configure_process_group(&mut cmd);
        // The agents are console programs. Without this, Windows opens a console window for them.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|err| {
            AcpError::SpawnFailed(format!("could not launch {:?}: {err}", spec.executable))
        })?;

        #[cfg(windows)]
        let job = platform::WinJob::assign_child(&child);
        #[cfg(unix)]
        let pgid = Some(child.id());

        let stdin = child.stdin.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            AcpError::SpawnFailed("child stdin pipe unavailable".to_string())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            AcpError::SpawnFailed("child stdout pipe unavailable".to_string())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            AcpError::SpawnFailed("child stderr pipe unavailable".to_string())
        })?;

        let (writer_tx, writer_rx) = std_mpsc::channel::<WriterMsg>();
        let close_tx = writer_tx.clone();
        spawn_stdin_thread(stdin, writer_rx);

        let (stdout_tx, stdout_rx) = mpsc::channel::<Vec<u8>>(STDOUT_CHANNEL_CAPACITY);
        spawn_stdout_thread(stdout, stdout_tx);

        let stderr_tail = StderrTail::new();
        spawn_stderr_thread(stderr, stderr_tail.clone());

        let process = Self {
            child: Some(child),
            close_tx: Some(close_tx),
            stderr_tail,
            #[cfg(windows)]
            job,
            #[cfg(unix)]
            pgid,
        };
        let async_stdout = ProcessStdout {
            rx: stdout_rx,
            buf: VecDeque::new(),
        };
        let async_stdin = ProcessStdin {
            tx: Some(writer_tx),
        };
        Ok((process, async_stdout, async_stdin))
    }

    /// Access the bounded stderr tail handle for diagnostic reporting.
    pub fn stderr_tail(&self) -> StderrTail {
        self.stderr_tail.clone()
    }

    /// Return the OS process ID while the child has not yet been reaped.
    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Gracefully close stdin, wait up to `timeout` for clean exit, and kill
    /// the process only if it does not exit in time.
    pub fn shutdown(mut self, timeout: Duration) -> ShutdownReport {
        self.shutdown_inner(timeout)
    }

    fn shutdown_inner(&mut self, timeout: Duration) -> ShutdownReport {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(WriterMsg::Close);
        }

        let Some(mut child) = self.child.take() else {
            return ShutdownReport {
                exit_code: None,
                stderr_tail: self.stderr_tail.snapshot(),
                forced_kill: false,
                error: None,
            };
        };

        let deadline = Instant::now() + timeout;
        let mut forced_kill = false;
        let mut exit_code = None;
        let mut error = None;

        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        forced_kill = true;
                        if let Err(err) = self.terminate_tree(&mut child) {
                            error = Some(format!("failed to kill ACP process tree: {err}"));
                        }
                        match child.wait() {
                            Ok(status) => exit_code = status.code(),
                            Err(err) => {
                                error.get_or_insert_with(|| {
                                    format!("failed to wait on ACP process: {err}")
                                });
                            }
                        }
                        break;
                    }
                    thread::sleep(SHUTDOWN_POLL_INTERVAL);
                }
                Err(err) => {
                    error = Some(format!("failed to poll ACP process status: {err}"));
                    let _ = self.terminate_tree(&mut child);
                    let _ = child.wait();
                    forced_kill = true;
                    break;
                }
            }
        }

        // Release job handle after waiting so any surviving grandchildren are
        // killed by JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
        #[cfg(windows)]
        {
            self.job.take();
        }

        ShutdownReport {
            exit_code,
            stderr_tail: self.stderr_tail.snapshot(),
            forced_kill,
            error,
        }
    }

    fn terminate_tree(&mut self, child: &mut Child) -> io::Result<()> {
        #[cfg(windows)]
        {
            if let Some(job) = self.job.as_ref()
                && job.terminate()
            {
                return Ok(());
            }
            child.kill()
        }
        #[cfg(unix)]
        {
            if let Some(pgid) = self.pgid.take() {
                platform::terminate_process_group(pgid, child);
                return Ok(());
            }
            child.kill()
        }
        #[cfg(not(any(windows, unix)))]
        {
            child.kill()
        }
    }
}

/// Starts `spec`, waits for its answer to `initialize` and stops it. Opens no session, so it uses no
/// account. Blocks the calling thread for at most `timeout`, or until `cancel` is set.
pub fn check_starts(
    spec: &AcpCommandSpec,
    timeout: Duration,
    cancel: &AtomicBool,
) -> AcpResult<()> {
    let (process, stdout, stdin) = AcpProcess::spawn(spec)?;
    let result = thread::scope(|scope| {
        let (stop, stopped) = oneshot::channel();
        scope.spawn(move || {
            let deadline = Instant::now() + timeout;
            while !stop.is_canceled() {
                if cancel.load(Ordering::Relaxed) {
                    let _ = stop.send(AcpError::Cancelled);
                    return;
                }
                if Instant::now() >= deadline {
                    let _ = stop.send(AcpError::SpawnFailed(format!(
                        "no answer within {} seconds",
                        timeout.as_secs()
                    )));
                    return;
                }
                thread::sleep(SHUTDOWN_POLL_INTERVAL);
            }
        });
        let answer = pin!(connect_with_byte_streams(
            stdout,
            stdin,
            ClientConfig::default(),
            async |_| Ok(()),
        ));
        match block_on(select(answer, stopped)) {
            Either::Left((answer, _)) => answer,
            Either::Right((reason, _)) => Err(reason.unwrap_or(AcpError::Cancelled)),
        }
    });
    // Also ends its child processes, so the caller can delete the files.
    let report = process.shutdown(Duration::from_secs(1));
    match (result, report.stderr_tail) {
        (Err(AcpError::Cancelled), _) => Err(AcpError::Cancelled),
        (Err(error), Some(output)) => {
            let last = output.lines().rev().find(|line| !line.trim().is_empty());
            Err(AcpError::SpawnFailed(match last {
                Some(line) => format!("{error}: {}", line.trim()),
                None => error.to_string(),
            }))
        }
        (result, _) => result,
    }
}

impl Drop for AcpProcess {
    fn drop(&mut self) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(WriterMsg::Close);
        }
        if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    let _ = self.terminate_tree(&mut child);
                    let _ = child.wait();
                }
            }
        }
        #[cfg(windows)]
        {
            self.job.take();
        }
    }
}

fn spawn_stdin_thread(mut stdin: ChildStdin, rx: std_mpsc::Receiver<WriterMsg>) {
    let _ = thread::Builder::new()
        .name("zn-acp-stdin".to_string())
        .spawn(move || {
            for msg in rx {
                match msg {
                    WriterMsg::Data(bytes) => {
                        if stdin.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                    WriterMsg::Flush => {
                        if stdin.flush().is_err() {
                            break;
                        }
                    }
                    WriterMsg::Close => {
                        let _ = stdin.flush();
                        break;
                    }
                }
            }
            drop(stdin);
        });
}

fn should_drop_unparseable_notification(line: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(line) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    // Only filter notifications (have "method", no "id"). Requests and responses pass untouched.
    if obj.contains_key("id") {
        return false;
    }
    let Some(method) = obj.get("method").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if method != "session/update" {
        return false;
    }
    let Some(params) = obj.get("params") else {
        return true;
    };
    serde_json::from_value::<agent_client_protocol::v1::schema::SessionNotification>(params.clone())
        .is_err()
}

fn spawn_stdout_thread(mut stdout: ChildStdout, mut tx: mpsc::Sender<Vec<u8>>) {
    let _ = thread::Builder::new()
        .name("zn-acp-stdout".to_string())
        .spawn(move || {
            let mut buf = [0u8; STDOUT_CHUNK_BYTES];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => {
                        if !pending.is_empty() && !should_drop_unparseable_notification(&pending) {
                            let _ = block_on(tx.send(std::mem::take(&mut pending)));
                        }
                        break;
                    }
                    Ok(n) => {
                        pending.extend_from_slice(&buf[..n]);
                        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                            let mut line: Vec<u8> = pending.drain(..=pos).collect();
                            let trimmed_end = line
                                .iter()
                                .rposition(|&b| b != b'\n' && b != b'\r')
                                .map_or(0, |i| i + 1);
                            if should_drop_unparseable_notification(&line[..trimmed_end]) {
                                // Log and drop unparseable agent notifications so an agent
                                // schema mismatch never kills the entire session.
                                eprintln!(
                                    "zn-chat-acp: ignoring unparseable session/update notification"
                                );
                                continue;
                            }
                            if block_on(tx.send(std::mem::take(&mut line))).is_err() {
                                tx.close_channel();
                                return;
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            tx.close_channel();
        });
}

fn spawn_stderr_thread(mut stderr: ChildStderr, tail: StderrTail) {
    let _ = thread::Builder::new()
        .name("zn-acp-stderr".to_string())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => tail.push_bytes(&buf[..n]),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
}

#[cfg(windows)]
mod platform {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// so closing the handle (including on host crash) terminates the entire
    /// spawned agent process tree.
    pub(super) struct WinJob {
        handle: HANDLE,
    }

    #[allow(
        unsafe_code,
        reason = "kernel HANDLE is thread-safe for job termination and close"
    )]
    // SAFETY: Windows Job Object kernel handles are process-wide and safe to
    // transfer across threads and terminate/close from any thread.
    unsafe impl Send for WinJob {}
    #[allow(
        unsafe_code,
        reason = "kernel HANDLE is thread-safe for job termination and close"
    )]
    // SAFETY: Windows Job Object kernel handles are process-wide and safe to
    // share across threads for termination.
    unsafe impl Sync for WinJob {}

    impl WinJob {
        #[allow(
            unsafe_code,
            reason = "Win32 Job Object creation and assignment for kill-on-close process tree"
        )]
        pub(super) fn assign_child(child: &Child) -> Option<Self> {
            // SAFETY: Creating an anonymous Job Object with null security
            // attributes and name is a safe Win32 call; we check for null
            // before using the returned handle.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Self { handle };

            // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a plain C struct
            // where all-zero bytes is a valid initial value.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            // SAFETY: `job.handle` is a valid Job Object handle and `info` is
            // properly sized and aligned for `JobObjectExtendedLimitInformation`.
            let configured = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                return None;
            }

            let proc_handle = child.as_raw_handle() as HANDLE;
            // SAFETY: `job.handle` is valid and `proc_handle` is borrowed from
            // the live `Child` for the duration of this call.
            let assigned = unsafe { AssignProcessToJobObject(job.handle, proc_handle) };
            if assigned == 0 {
                return None;
            }
            Some(job)
        }

        #[allow(
            unsafe_code,
            reason = "Win32 TerminateJobObject to stop the agent process tree"
        )]
        pub(super) fn terminate(&self) -> bool {
            // SAFETY: `self.handle` is an owned, valid Job Object handle.
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            ok != 0
        }
    }

    impl Drop for WinJob {
        #[allow(unsafe_code, reason = "Win32 CloseHandle on owned Job Object")]
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` is uniquely owned by `WinJob` and closed
                // once on drop.
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::thread;
    use std::time::{Duration, Instant};

    pub(super) fn configure_process_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    #[allow(
        unsafe_code,
        reason = "POSIX kill(-pgid, SIGTERM/SIGKILL) for process group shutdown"
    )]
    pub(super) fn terminate_process_group(pgid: u32, child: &mut Child) {
        let neg = -(pgid as i32);
        // SAFETY: `pgid` was created via `process_group(0)` for this child.
        unsafe {
            libc::kill(neg, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: `pgid` was created via `process_group(0)` for this child.
        unsafe {
            libc::kill(neg, libc::SIGKILL);
        }
    }
}
