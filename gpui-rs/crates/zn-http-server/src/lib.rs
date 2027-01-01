//! The loopback HTTP server. It owns the sockets, the threads and every limit; `ureq-proto` (the
//! state machine of our HTTP client, without any input or output of its own) decides what the
//! bytes mean. Nothing outside this file knows about `ureq-proto`.
//!
//! One thread accepts. Each connection has a thread, which also waits for the answer; threads are
//! used again for later connections.
//!
//! **When `ureq` is updated:** `ureq-proto` is a crate for `ureq` and may change with it.
//! `cargo tree -i ureq-proto` must show one version. The tests in `tests.rs` pin what
//! this file relies on: where a request ends (`force_recv_body`, lengths, `chunked`), `abandon`,
//! `must_close_connection`, and that `provide` accepts the headers made in [`send`].

#![cfg(not(target_arch = "wasm32"))]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ureq::http;
use ureq_proto::server::state::{ProvideResponse, RecvBody, Send100};
use ureq_proto::server::{RecvRequestResult, Reply, SendResponseResult};

/// Connections open at once, each with a thread. One more takes the place of the connection that
/// has been unused the longest; if all are in use, it waits in the socket's queue.
const MAX_CONNECTIONS: usize = 64;
/// The largest request line and headers together.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// How long a client may take for all of a request's head, and for its first one to begin.
const HEAD_LIMIT: Duration = Duration::from_secs(30);
/// How long a connection stays open for a next request.
const IDLE_LIMIT: Duration = Duration::from_secs(10);
/// Ending the receiving side of a connection from another thread wakes a thread that reads from it,
/// and leaves it what has arrived. Only Linux does both: Windows does not wake it, and macOS throws
/// away what has arrived.
const CAN_END_READING: bool = cfg!(target_os = "linux");
/// Elsewhere a connection that waits for a request looks this often whether it is to end.
const LOOK_EVERY: Duration = if CAN_END_READING {
    Duration::MAX
} else {
    Duration::from_millis(250)
};
/// How long a client may pause within a body, or not take the answer.
const STALL_LIMIT: Duration = Duration::from_secs(60);
/// How long all of a body may take.
const BODY_LIMIT: Duration = Duration::from_secs(10 * 60);
/// The most that is kept of a body before the end of a chunk's size line or trailer is found.
const MAX_CHUNK_LINE_BYTES: usize = 16 * 1024;
/// An unread rest of a body up to this size is read, so that the connection can be used again.
const SMALL_REST_BYTES: u64 = 64 * 1024;
/// How long a client may go on sending after its request was answered. Closing earlier could take
/// the answer away from it.
const REST_LIMIT: Duration = Duration::from_secs(30);
const REST_STALL_LIMIT: Duration = Duration::from_secs(2);
/// A connection used this recently is not ended to make room: its client may be sending the next
/// request at this moment, and could not know that nobody hears it.
const FRESH: Duration = Duration::from_millis(250);
/// How long a thread without a connection waits for one.
const SPARE_LIMIT: Duration = Duration::from_secs(5);

/// How long a draining server waits for the first request of a client that has connected.
/// Browsers also open connections they never use.
const FIRST_REQUEST_LIMIT: Duration = Duration::from_secs(5);
/// How long a draining server waits for a next request on a connection.
const NEXT_REQUEST_LIMIT: Duration = Duration::from_millis(100);
/// The longest a draining server waits for a request that does not finish.
const DRAIN_LIMIT: Duration = Duration::from_secs(300);
/// The same for a server that stops at once.
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// Clients still taken from the queue when the server stops accepting. A limit, so that clients
/// that keep connecting cannot keep the server running.
const LAST_CLIENTS: usize = 128;
/// Pause after the system could not accept, for example because too many files are open.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
const WAKE_TIMEOUT: Duration = Duration::from_secs(1);
const WAKE_ATTEMPTS: usize = 3;

/// A request; the body is read when asked for.
pub struct Request<'a> {
    /// In capitals.
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// By name in small letters. Of headers with the same name, the last.
    pub headers: BTreeMap<String, String>,
    pub body: Body<'a>,
}

#[derive(Debug, Default)]
pub struct Response {
    pub status: u16,
    headers: Vec<(http::HeaderName, http::HeaderValue)>,
    body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Leaves out a header that is not valid, such as one with a line break, and those that say
    /// how the answer is sent, which this server decides.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        let (Ok(name), Ok(value)) = (
            http::HeaderName::from_bytes(name.as_bytes()),
            http::HeaderValue::from_str(value),
        ) else {
            log::warn!("zn-services: left out an invalid HTTP header");
            return self;
        };
        if !matches!(
            name.as_str(),
            "connection" | "transfer-encoding" | "trailer" | "upgrade" | "date"
        ) {
            self.headers.push((name, value));
        }
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Connected, and has sent nothing. Also after the last answer, until the client has stopped
    /// sending.
    New,
    /// Was answered, and has sent nothing since.
    Idle,
    /// Part of a head has arrived.
    Asking,
    /// A request is being answered.
    Busy,
    /// Told to end.
    Closing,
}

struct Connection {
    stream: Arc<TcpStream>,
    phase: Phase,
    since: Instant,
    /// To end once what has arrived is answered.
    is_leaving: bool,
}

impl Connection {
    /// Ends an unused connection. A request that the client has just sent is still answered.
    fn leave(&mut self) {
        self.is_leaving = true;
        if CAN_END_READING {
            let _ = self.stream.shutdown(Shutdown::Read);
        }
    }

    /// Ends a connection that waits for the client, whatever has arrived.
    fn close(&mut self) {
        self.phase = Phase::Closing;
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Everyone who has connected is answered.
    Drain,
    /// Only requests that are being answered are finished.
    Stop,
}

#[derive(Default)]
struct State {
    connections: HashMap<u64, Connection>,
    last_id: u64,
    ending: Option<Ending>,
    /// A client waits for a place.
    is_full: bool,
    /// Wakes the accepting thread; stays open until that has accepted it.
    wake: Option<TcpStream>,
    accepting_ended: bool,
    /// Accepted connections for threads that wait for one, and how many of those there are.
    handed: VecDeque<u64>,
    spare_threads: usize,
}

impl State {
    /// Ends the connection that has been unused the longest, unless that is [`FRESH`]. One that
    /// never asked for anything counts once its request should have come.
    fn end_longest_unused(&mut self) {
        let unused = self
            .connections
            .values_mut()
            .filter(|c| !c.is_leaving)
            .filter(|c| match c.phase {
                Phase::Idle => c.since.elapsed() >= FRESH,
                Phase::New => c.since.elapsed() >= FIRST_REQUEST_LIMIT,
                Phase::Asking | Phase::Busy | Phase::Closing => false,
            })
            .min_by_key(|c| c.since);
        if let Some(unused) = unused {
            unused.leave();
        }
    }
}

/// The limits that the tests make shorter.
struct Limits {
    connections: usize,
    head: Duration,
    idle: Duration,
    stall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: MAX_CONNECTIONS,
            head: HEAD_LIMIT,
            idle: IDLE_LIMIT,
            stall: STALL_LIMIT,
        }
    }
}

/// One listening socket and its connections.
pub struct HttpServer {
    limits: Limits,
    addr: SocketAddr,
    listener: Mutex<Option<TcpListener>>,
    state: Mutex<State>,
    /// A connection or `ending` has changed.
    changed: Condvar,
    /// There is a connection for a spare thread, or never will be.
    work: Condvar,
}

impl HttpServer {
    pub fn new(listener: TcpListener) -> io::Result<Self> {
        Ok(Self {
            limits: Limits::default(),
            addr: listener.local_addr()?,
            listener: Mutex::new(Some(listener)),
            state: Mutex::default(),
            changed: Condvar::new(),
            work: Condvar::new(),
        })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Stops accepting. Clients that have connected are still answered, within limits. The port
    /// closes when none is left in its queue, unless there is another handle to the socket: then
    /// later clients wait there, and nothing of this server is left among them.
    pub fn drain(&self) {
        self.end(Ending::Drain);
    }

    /// Stops accepting, and ends every connection that has no request being answered.
    pub fn stop(&self) {
        self.end(Ending::Stop);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, how: Ending) {
        let mut state = self.lock();
        if state.ending != Some(Ending::Stop) {
            state.ending = Some(how);
        }
        self.changed.notify_all();
        if state.wake.is_some() || state.accepting_ended {
            return;
        }
        // The accepting thread waits in `accept`. A connection ends that on every system; closing
        // the socket, `shutdown` or a signal each work on some only, and looking for the end now
        // and then would delay clients or keep the computer awake.
        for _ in 0..WAKE_ATTEMPTS {
            match TcpStream::connect_timeout(&self.addr, WAKE_TIMEOUT) {
                Ok(wake) => {
                    state.wake = Some(wake);
                    return;
                }
                Err(e) => log::warn!("zn-services: could not stop accepting connections: {e}"),
            }
        }
    }

    /// Whether `peer` is the connection made by [`Self::end`].
    fn is_wake(&self, peer: SocketAddr) -> bool {
        let mut state = self.lock();
        let wake = state.wake.as_ref().and_then(|wake| wake.local_addr().ok());
        let found = wake == Some(peer);
        if found {
            state.wake = None;
            state.accepting_ended = true;
            self.work.notify_all();
        }
        found
    }

    /// Accepts and answers until [`Self::drain`] or [`Self::stop`], then until the last connection
    /// has ended. `handle` runs on the connection's thread, several at once.
    pub fn serve<H>(self: &Arc<Self>, handle: H)
    where
        H: Fn(Request<'_>) -> Response + Send + Sync + 'static,
    {
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(listener) = listener else { return };
        let handle = Arc::new(handle);
        let mut failing = false;
        loop {
            match listener.accept() {
                Ok((_, peer)) if self.is_wake(peer) => break,
                Ok((stream, _)) => {
                    failing = false;
                    self.make_room();
                    self.start(stream, &handle);
                }
                Err(e) if is_about_the_client(&e) => {}
                Err(e) => {
                    if !std::mem::replace(&mut failing, true) {
                        log::warn!("zn-services: could not accept a connection: {e}");
                    }
                    self.lock().end_longest_unused();
                    std::thread::sleep(ACCEPT_PAUSE);
                }
            }
        }
        if listener.set_nonblocking(true).is_ok() {
            for _ in 0..LAST_CLIENTS {
                match listener.accept() {
                    // Accepted sockets take the setting over on Windows and macOS.
                    Ok((stream, _)) if stream.set_nonblocking(false).is_ok() => {
                        self.start(stream, &handle);
                    }
                    Ok(_) => {}
                    Err(e) if is_about_the_client(&e) => {}
                    Err(_) => break,
                }
            }
        }
        drop(listener);
        self.finish();
    }

    fn make_room(&self) {
        let mut state = self.lock();
        while state.connections.len() >= self.limits.connections && state.ending.is_none() {
            // Until there is room, answers tell the client not to use its connection again.
            state.is_full = true;
            state.end_longest_unused();
            // Looks again soon: that a connection counts as unused is not signalled.
            state = wait(&self.changed, state, FRESH / 4);
        }
        state.is_full = false;
    }

    fn start<H>(self: &Arc<Self>, stream: TcpStream, handle: &Arc<H>)
    where
        H: Fn(Request<'_>) -> Response + Send + Sync + 'static,
    {
        let mut state = self.lock();
        state.last_id += 1;
        let id = state.last_id;
        state.connections.insert(
            id,
            Connection {
                stream: Arc::new(stream),
                phase: Phase::New,
                since: Instant::now(),
                is_leaving: false,
            },
        );
        if state.spare_threads > state.handed.len() {
            state.handed.push_back(id);
            self.work.notify_one();
            return;
        }
        drop(state);
        let server = Arc::clone(self);
        let handle = Arc::clone(handle);
        let spawned = std::thread::Builder::new()
            .name("zn-http-connection".to_owned())
            .stack_size(1024 * 1024)
            .spawn(move || {
                let mut next = Some(id);
                while let Some(id) = next {
                    let open = Open {
                        server: &server,
                        id,
                    };
                    if let Err(e) = open.converse(&*handle) {
                        log::debug!("zn-services: HTTP connection ended: {e}");
                    }
                    drop(open);
                    next = server.next_connection();
                }
            });
        if let Err(e) = spawned {
            log::warn!("zn-services: could not start a thread for a connection: {e}");
            self.lock().connections.remove(&id);
        }
    }

    /// For a thread whose connection has ended: the next one, if one comes soon.
    fn next_connection(&self) -> Option<u64> {
        let until = Instant::now() + SPARE_LIMIT;
        let mut state = self.lock();
        state.spare_threads += 1;
        let next = loop {
            if let Some(id) = state.handed.pop_front() {
                break Some(id);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || state.accepting_ended {
                break None;
            }
            state = wait(&self.work, state, left);
        };
        state.spare_threads -= 1;
        next
    }

    /// Waits for the connections to end. Each gets the time it has a right to.
    fn finish(&self) {
        let started = Instant::now();
        let mut state = self.lock();
        while !state.connections.is_empty() {
            let at_once = state.ending == Some(Ending::Stop);
            let limit = if at_once { STOP_LIMIT } else { DRAIN_LIMIT };
            let mut look_again = started + limit;
            let now = Instant::now();
            if now >= look_again {
                log::warn!("zn-services: leaving an HTTP request that does not finish");
                state.connections.values_mut().for_each(Connection::close);
                return;
            }
            for connection in state.connections.values_mut() {
                let patience = match connection.phase {
                    Phase::Busy | Phase::Closing => continue,
                    Phase::New | Phase::Idle if connection.is_leaving && !at_once => continue,
                    _ if at_once => Duration::ZERO,
                    Phase::New | Phase::Asking => FIRST_REQUEST_LIMIT,
                    Phase::Idle => NEXT_REQUEST_LIMIT,
                };
                let until = connection.since.max(started) + patience;
                if now >= until {
                    if at_once || connection.phase == Phase::Asking {
                        connection.close();
                    } else {
                        connection.leave();
                    }
                } else {
                    look_again = look_again.min(until);
                }
            }
            let limit = look_again.saturating_duration_since(now);
            state = wait(&self.changed, state, limit);
        }
    }
}

fn wait<'a>(
    signal: &Condvar,
    state: MutexGuard<'a, State>,
    limit: Duration,
) -> MutexGuard<'a, State> {
    signal
        .wait_timeout(state, limit)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

/// An `accept` that failed because the client gave up, not because of the listener.
fn is_about_the_client(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}

/// A connection in the hands of its thread; forgotten when dropped, also after a panic.
struct Open<'a> {
    server: &'a HttpServer,
    id: u64,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.server.lock().connections.remove(&self.id);
        self.server.changed.notify_all();
    }
}

impl Open<'_> {
    /// `false` when the connection was told to end.
    fn enter(&self, phase: Phase) -> bool {
        let mut state = self.server.lock();
        let ending = state.ending.is_some();
        let Some(connection) = state.connections.get_mut(&self.id) else {
            return false;
        };
        if connection.phase == Phase::Closing {
            return false;
        }
        connection.phase = phase;
        connection.since = Instant::now();
        if ending {
            self.server.changed.notify_all();
        }
        true
    }

    /// `false` when the connection is to end now. One that is only leaving may finish its request.
    fn is_open(&self) -> bool {
        let state = self.server.lock();
        let connection = state.connections.get(&self.id);
        connection.is_some_and(|c| match c.phase {
            Phase::New | Phase::Idle => !c.is_leaving,
            Phase::Asking | Phase::Busy => true,
            Phase::Closing => false,
        })
    }

    /// Whether the client may use its connection again after this answer.
    fn may_go_on(&self) -> bool {
        let state = self.server.lock();
        let connection = state.connections.get(&self.id);
        !state.is_full && state.ending.is_none() && connection.is_some_and(|c| !c.is_leaving)
    }

    fn converse<H>(&self, handle: &H) -> io::Result<()>
    where
        H: Fn(Request<'_>) -> Response,
    {
        let stream = match self.server.lock().connections.get(&self.id) {
            Some(connection) => Arc::clone(&connection.stream),
            None => return Ok(()),
        };
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(self.server.limits.stall))?;
        let mut input = Input {
            stream,
            bytes: Vec::new(),
            timeout: None,
        };
        let mut waiting = Phase::New;
        loop {
            let (head, next) = match self.read_head(&mut input, waiting) {
                Ok(Some(head)) => head,
                Ok(None) => return Ok(()),
                Err(refused) => {
                    let answer = format!(
                        "HTTP/1.1 {refused}\r\ndate: {}\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
                        http_date(SystemTime::now())
                    );
                    input.write_all(answer.as_bytes())?;
                    return self.hear_out(
                        input,
                        match refused {
                            Refused::TooSlow => REST_STALL_LIMIT,
                            Refused::Malformed | Refused::TooLarge => REST_LIMIT,
                        },
                    );
                }
            };
            waiting = Phase::Idle;

            let is_head = head.method == http::Method::HEAD;
            let mut stage = Stage::from(next);
            let stall = self.server.limits.stall;
            let response = handle(request(head, &mut input, &mut stage, stall));

            stage.skip_small_rest(&mut input);
            let is_whole = stage.is_ended() && input.bytes.is_empty();
            let is_last = !self.may_go_on();
            if send(response, stage, &mut input, is_head, is_last)? {
                return if is_whole {
                    Ok(())
                } else {
                    self.hear_out(input, REST_LIMIT)
                };
            }
        }
    }

    /// Ends a connection whose client may still be sending. Closing with data unread would reset
    /// it, and the client might lose the answer.
    fn hear_out(&self, mut input: Input, limit: Duration) -> io::Result<()> {
        input.stream.shutdown(Shutdown::Write)?;
        // Like a client that has not asked: it goes first when its place is needed.
        if !self.enter(Phase::New) {
            return Ok(());
        }
        let until = Instant::now() + limit;
        loop {
            input.bytes.clear();
            let left = until.saturating_duration_since(Instant::now());
            if !input.receive(left.min(REST_STALL_LIMIT))? {
                return Ok(());
            }
        }
    }

    /// The next head; `None` when the client is done or has not asked in time.
    fn read_head(&self, input: &mut Input, waiting: Phase) -> Result<Option<Head>, Refused> {
        let mut reply = Reply::new().map_err(|_| Refused::Malformed)?;
        // A body is expected with every method: otherwise that of a HEAD request would be taken
        // for the next request.
        reply.force_recv_body();
        let mut started = Instant::now();
        let mut looked_at = 0usize;
        let mut phase = None;
        let mut has_waited = false;
        loop {
            // Empty lines before a request are allowed.
            let empty = input.bytes.chunks(2).take_while(|line| line == b"\r\n");
            let empty = 2 * empty.count();
            if empty > 0 {
                input.bytes.drain(..empty);
                looked_at = 0;
            }
            let now = match input.bytes.is_empty() || input.bytes == b"\r" {
                true => waiting,
                false => Phase::Asking,
            };
            if phase != Some(now) {
                if phase.replace(now).is_some() {
                    started = Instant::now();
                }
                if !self.enter(now) {
                    return Ok(None);
                }
            }

            // Only a whole head is parsed. Parsing again with each byte would let a slow client
            // cost much time.
            let from = looked_at.saturating_sub(3);
            let end = find(&input.bytes[from..], b"\r\n\r\n").map(|at| from + at + 4);
            let head = &input.bytes[..end.unwrap_or(input.bytes.len())];
            // Programs disagree on whether a line feed alone ends a line, which can hide a header.
            let lone = |at: usize| head[at] == b'\n' && (at == 0 || head[at - 1] != b'\r');
            if (from..head.len()).any(lone) {
                return Err(Refused::Malformed);
            }
            if head.len() > MAX_HEAD_BYTES {
                return Err(Refused::TooLarge);
            }
            looked_at = input.bytes.len();
            if end.is_some() {
                let (used, request) = reply.try_request(&input.bytes).map_err(|e| match e {
                    ureq_proto::Error::HttpParseTooManyHeaders => Refused::TooLarge,
                    _ => Refused::Malformed,
                })?;
                let (Some(request), Some(next)) = (request, reply.proceed()) else {
                    return Err(Refused::Malformed);
                };
                // `ureq-proto` allows `5, 5`; other programs may read that differently.
                let mut lengths = request.headers().get_all(http::header::CONTENT_LENGTH).iter();
                if !lengths.all(|length| length.as_bytes().iter().all(u8::is_ascii_digit)) {
                    return Err(Refused::Malformed);
                }
                input.bytes.drain(..used);
                return Ok(self
                    .enter(Phase::Busy)
                    .then(|| (request.into_parts().0, next)));
            }

            let limits = &self.server.limits;
            let limit = if now == Phase::Idle {
                limits.idle
            } else {
                limits.head
            };
            // The limit is for all that comes, not for each part.
            let left = if has_waited {
                limit.saturating_sub(started.elapsed())
            } else {
                limit
            };
            let part = left.min(LOOK_EVERY);
            match input.receive(part) {
                Ok(true) => has_waited = true,
                Err(e) if is_timeout(&e) && part < left => {
                    if !self.is_open() {
                        return Ok(None);
                    }
                    has_waited = true;
                }
                Err(e) if is_timeout(&e) && now == Phase::Asking => return Err(Refused::TooSlow),
                Ok(false) | Err(_) => return Ok(None),
            }
        }
    }
}

type Head = (http::request::Parts, RecvRequestResult);

/// Why a request is answered without being looked at.
enum Refused {
    Malformed,
    TooLarge,
    TooSlow,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "400 Bad Request",
            Self::TooLarge => "431 Request Header Fields Too Large",
            Self::TooSlow => "408 Request Timeout",
        })
    }
}

fn find(bytes: &[u8], wanted: &[u8]) -> Option<usize> {
    bytes.windows(wanted.len()).position(|part| part == wanted)
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn invalid(e: ureq_proto::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

fn request<'a>(
    head: http::request::Parts,
    input: &'a mut Input,
    stage: &'a mut Stage,
    stall: Duration,
) -> Request<'a> {
    let declared = head.headers.get(http::header::CONTENT_LENGTH);
    let declared = declared.and_then(|length| length.to_str().ok()?.parse().ok());
    Request {
        method: head.method.as_str().to_ascii_uppercase(),
        path: head.uri.path().to_owned(),
        query: head.uri.query().map(str::to_owned),
        headers: head
            .headers
            .iter()
            .map(|(name, value)| {
                let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                (name.as_str().to_owned(), value)
            })
            .collect(),
        body: Body {
            input,
            stage,
            declared,
            stall,
            until: Instant::now() + BODY_LIMIT,
        },
    }
}

/// What a client has sent and was not used yet.
struct Input {
    stream: Arc<TcpStream>,
    bytes: Vec<u8>,
    timeout: Option<Duration>,
}

impl Input {
    /// Adds what arrives within `limit`. `false` when the client sends no more.
    fn receive(&mut self, limit: Duration) -> io::Result<bool> {
        if limit.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if self.timeout != Some(limit) {
            // Windows counts in milliseconds, and zero means no limit.
            self.stream
                .set_read_timeout(Some(limit.max(Duration::from_millis(1))))?;
            self.timeout = Some(limit);
        }
        let mut chunk = [0; 16 * 1024];
        loop {
            match (&*self.stream).read(&mut chunk) {
                Ok(read) => {
                    self.bytes.extend_from_slice(&chunk[..read]);
                    return Ok(read > 0);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        (&*self.stream).write_all(bytes)
    }
}

/// How far the request being answered was read.
enum Stage {
    /// The client waits for a word before it sends the body.
    Asks(Reply<Send100>),
    Body(Reply<RecvBody>),
    /// There is no body.
    None(Reply<ProvideResponse>),
    /// The client did not take the word to go on.
    Failed,
}

impl From<RecvRequestResult> for Stage {
    fn from(next: RecvRequestResult) -> Self {
        match next {
            RecvRequestResult::Send100(reply) => Self::Asks(reply),
            RecvRequestResult::RecvBody(reply) => Self::Body(reply),
            RecvRequestResult::ProvideResponse(reply) => Self::None(reply),
        }
    }
}

impl Stage {
    fn is_ended(&self) -> bool {
        match self {
            Self::Asks(_) => false,
            Self::Body(reply) => reply.is_ended(),
            Self::None(_) | Self::Failed => true,
        }
    }

    fn read(&mut self, input: &mut Input, out: &mut [u8], limit: Duration) -> io::Result<usize> {
        if let Self::Asks(_) = self {
            let Self::Asks(reply) = std::mem::replace(self, Self::Failed) else {
                return Ok(0);
            };
            let mut line = [0; 64];
            let (used, reply) = reply.accept(&mut line).map_err(invalid)?;
            *self = Self::Body(reply);
            input.write_all(&line[..used])?;
        }
        let Self::Body(reply) = self else {
            return Ok(0);
        };
        let until = Instant::now() + limit;
        loop {
            if reply.is_ended() || out.is_empty() {
                return Ok(0);
            }
            let (used, written) = reply.read(&input.bytes, out).map_err(invalid)?;
            input.bytes.drain(..used);
            if written > 0 {
                return Ok(written);
            }
            if used > 0 {
                continue;
            }
            if input.bytes.len() > MAX_CHUNK_LINE_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if !input.receive(until.saturating_duration_since(Instant::now()))? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    fn skip_small_rest(&mut self, input: &mut Input) {
        let Self::Body(reply) = self else { return };
        if reply.remaining().is_none_or(|rest| rest > SMALL_REST_BYTES) {
            return;
        }
        let mut rest = [0; 4096];
        while matches!(self.read(input, &mut rest, REST_STALL_LIMIT), Ok(read) if read > 0) {}
    }
}

/// The body of the request being answered. Reading it ends with an error if the client stalls or
/// breaks the rules.
pub struct Body<'a> {
    input: &'a mut Input,
    stage: &'a mut Stage,
    declared: Option<u64>,
    stall: Duration,
    until: Instant,
}

impl Body<'_> {
    /// Whether nothing (more) is to be read.
    pub fn is_ended(&self) -> bool {
        self.stage.is_ended()
    }

    /// How long the rest is, if the client has said so.
    pub fn len(&self) -> Option<u64> {
        match &*self.stage {
            Stage::Asks(_) => self.declared,
            Stage::Body(reply) => reply.remaining(),
            Stage::None(_) | Stage::Failed => Some(0),
        }
    }
}

impl Read for Body<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        self.stage.read(self.input, out, left.min(self.stall))
    }
}

/// Sends `response`. `true` when the connection must end.
fn send(
    response: Response,
    stage: Stage,
    input: &mut Input,
    is_head: bool,
    is_last: bool,
) -> io::Result<bool> {
    // The rest of the body would be in the way of a next request. Nobody can tell whether a client
    // that was not told to go on will send it anyway.
    let is_last = is_last || !stage.is_ended();
    let reply = match stage {
        Stage::Asks(reply) => reply.reject(),
        Stage::Body(reply) => reply.abandon(),
        Stage::None(reply) => reply,
        Stage::Failed => return Ok(true),
    };
    let has_body = !matches!(response.status, 100..=199 | 204 | 304);
    let body = if has_body { response.body } else { Vec::new() };
    let mut head = http::Response::new(());
    *head.status_mut() = http::StatusCode::from_u16(response.status)
        .ok()
        .filter(|status| status.as_u16() >= 200)
        .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
    let headers = head.headers_mut();
    for (name, value) in response.headers {
        // The answer to HEAD can tell a length without having the body.
        if name != http::header::CONTENT_LENGTH || (is_head && body.is_empty()) {
            headers.append(name, value);
        }
    }
    if has_body && !headers.contains_key(http::header::CONTENT_LENGTH) {
        headers.insert(http::header::CONTENT_LENGTH, body.len().into());
    }
    if let Ok(date) = http::HeaderValue::from_str(&http_date(SystemTime::now())) {
        headers.insert(http::header::DATE, date);
    }
    if is_last {
        headers.insert(
            http::header::CONNECTION,
            http::HeaderValue::from_static("close"),
        );
    }

    let mut reply = reply.provide(head).map_err(invalid)?;
    let mut out = Vec::with_capacity(1024);
    let mut part = vec![0; 8 * 1024];
    while !reply.is_finished() {
        match reply.write(&mut part) {
            Ok(used) => out.extend_from_slice(&part[..used]),
            // One header is larger than the space for it.
            Err(ureq_proto::Error::OutputOverflow) => part.resize(part.len() * 2, 0),
            Err(e) => return Err(invalid(e)),
        }
    }
    let done = match reply.proceed() {
        SendResponseResult::Cleanup(done) => {
            input.write_all(&out)?;
            done
        }
        SendResponseResult::SendBody(mut reply) => {
            // One packet for a small answer, no copy for a large one.
            if body.len() <= 16 * 1024 {
                out.extend_from_slice(&body);
                input.write_all(&out)?;
            } else {
                input.write_all(&out)?;
                input.write_all(&body)?;
            }
            reply.consume_direct_write(body.len()).map_err(invalid)?;
            reply.proceed()
        }
    };
    Ok(done.must_close_connection())
}

/// For example `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's civil_from_days, for days after 1970.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        DAYS[(days % 7) as usize],
        MONTHS[(month - 1) as usize],
        rest / 3_600,
        rest / 60 % 60,
        rest % 60,
    )
}

#[cfg(test)]
mod tests;
