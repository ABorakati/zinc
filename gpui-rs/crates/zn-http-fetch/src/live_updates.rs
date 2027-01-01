//! The live connection to zotero.org, which says when a library of the account has changed.
//!
//! It brings no data: whoever gets the news starts a normal sync. The protocol is described at
//! <https://www.zotero.org/support/dev/web_api/v3/streaming_api>.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs as _};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Error, Message, WebSocket};
use zn_base::wake_signal::WakeSignal;

pub const ZOTERO_STREAM: &str = "wss://stream.zotero.org";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// After this long without a message, the connection is tested; after twice as long, it is given up.
const QUIET: Duration = Duration::from_secs(60);
/// The wait after a lost connection. It doubles until a connection lasts.
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LONGEST_RETRY: Duration = Duration::from_secs(30 * 60);
/// A connection that lasted this long worked, so the wait starts again at [`FIRST_RETRY`].
const LASTING: Duration = Duration::from_secs(5 * 60);
/// The messages have a few hundred bytes.
const LONGEST_MESSAGE: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveNews {
    /// Zinc hears about changes from now on. Earlier ones are not reported.
    Listening,
    /// The account joined or left a library.
    LibrariesChanged,
    /// A library, such as `/users/42` or `/groups/7`, has this version now.
    Changed { topic: String, version: i64 },
}

#[derive(Debug, PartialEq, Eq)]
enum Received {
    Connected,
    News(LiveNews),
    /// zotero.org does not accept the key.
    Refused,
    Other,
}

/// Follows the libraries of one API key until it is dropped.
pub struct LiveUpdates {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for LiveUpdates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveUpdates").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    stopped: Condvar,
    wake: Arc<WakeSignal>,
}

#[derive(Default)]
struct State {
    stop: bool,
    socket: Option<TcpStream>,
    news: Vec<LiveNews>,
}

impl LiveUpdates {
    /// Raises `wake` whenever there is news to [take](Self::take).
    pub fn start(url: &str, api_key: String, wake: Arc<WakeSignal>) -> std::io::Result<Self> {
        let shared = Arc::new(Shared { wake, ..Default::default() });
        let (url, worker) = (url.to_owned(), Arc::clone(&shared));
        std::thread::Builder::new()
            .name("zotero-live-updates".to_owned())
            .spawn(move || follow(&url, &api_key, &worker))?;
        Ok(Self { shared })
    }

    pub fn take(&self) -> Vec<LiveNews> {
        std::mem::take(&mut self.shared.lock().news)
    }
}

impl Drop for LiveUpdates {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.stop = true;
        // Ends the wait for the next message: at once, or on Windows when the server closes its side.
        // A server that does not is given up after `QUIET`.
        if let Some(Err(error)) = state.socket.take().map(|socket| socket.shutdown(Shutdown::Both)) {
            log::debug!("live updates end with the next message: {error}");
        }
        self.shared.stopped.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, news: LiveNews) {
        let mut state = self.lock();
        // The latest version of a library replaces an earlier one that nobody has read yet.
        if let LiveNews::Changed { topic, .. } = &news {
            state.news.retain(|old| !matches!(old, LiveNews::Changed { topic: t, .. } if t == topic));
        } else {
            state.news.retain(|old| *old != news);
        }
        state.news.push(news);
        drop(state);
        self.wake.raise();
    }

    /// Whether to go on after waiting.
    fn wait(&self, time: Duration) -> bool {
        let waited = self.stopped.wait_timeout_while(self.lock(), time, |state| !state.stop);
        !waited.unwrap_or_else(PoisonError::into_inner).0.stop
    }
}

/// Why a connection ended.
enum End {
    Lost,
    Refused,
}

fn follow(url: &str, api_key: &str, shared: &Shared) {
    let mut wait = FIRST_RETRY;
    loop {
        let start = Instant::now();
        match listen(url, api_key, shared) {
            Ok(End::Refused) => {
                log::warn!("zotero.org refused the key for live updates");
                return;
            }
            Ok(End::Lost) => {}
            Err(error) => log::info!("no live updates from zotero.org: {error}"),
        }
        shared.lock().socket = None;
        if start.elapsed() >= LASTING {
            wait = FIRST_RETRY;
        }
        if !shared.wait(wait) {
            return;
        }
        wait = wait.saturating_mul(2).min(LONGEST_RETRY);
    }
}

/// One connection, from its start to its end.
fn listen(url: &str, api_key: &str, shared: &Shared) -> Result<End, Error> {
    let mut socket = connect(url, shared)?;
    let mut tested = false;
    let mut last = SystemTime::now();
    loop {
        let message = socket.read();
        // This clock goes on while the computer sleeps. The server has given up on it by then.
        let slept = last.elapsed().is_ok_and(|time| time > 3 * QUIET);
        last = SystemTime::now();
        let text = match message {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(frame)) => {
                let code = frame.map_or(0, |frame| u16::from(frame.code));
                // 4429 asks for fewer connections, not for none.
                let refused = (4400..4500).contains(&code) && code != 4429;
                return Ok(if refused { End::Refused } else { End::Lost });
            }
            Ok(_) => {
                tested = false;
                continue;
            }
            Err(Error::Io(error)) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if tested || slept {
                    return Ok(End::Lost);
                }
                socket.send(Message::Ping(Default::default()))?;
                tested = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        tested = false;
        match read_message(&text) {
            Received::Connected => {
                let request = json!({ "action": "createSubscriptions", "subscriptions": [{ "apiKey": api_key }] });
                socket.send(Message::text(request.to_string()))?;
            }
            Received::News(news) => shared.tell(news),
            Received::Refused => return Ok(End::Refused),
            Received::Other => {}
        }
    }
}

/// Reads one message of the server. The key can be in it, so it is never logged.
fn read_message(text: &str) -> Received {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return Received::Other;
    };
    match message["event"].as_str() {
        Some("connected") => Received::Connected,
        Some("subscriptionsCreated") => {
            let follows = message["subscriptions"].as_array().is_some_and(|list| !list.is_empty());
            if follows { Received::News(LiveNews::Listening) } else { Received::Refused }
        }
        Some("topicAdded" | "topicRemoved") => Received::News(LiveNews::LibrariesChanged),
        Some("topicUpdated") => match (message["topic"].as_str(), message["version"].as_i64()) {
            (Some(topic), Some(version)) => {
                Received::News(LiveNews::Changed { topic: topic.to_owned(), version })
            }
            _ => Received::Other,
        },
        _ => Received::Other,
    }
}

/// For the fuzz test: reading a message never fails, whatever the server sends.
#[doc(hidden)]
pub fn news_in(text: &str) -> Option<LiveNews> {
    match read_message(text) {
        Received::News(news) => Some(news),
        _ => None,
    }
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

fn connect(url: &str, shared: &Shared) -> Result<WebSocket<Box<dyn Stream>>, Error> {
    let bad_address = || Error::Io(std::io::Error::new(ErrorKind::InvalidInput, "not a stream address"));
    let (secure, rest) = match url.split_once("://") {
        Some(("wss", rest)) => (true, rest),
        Some(("ws", rest)) => (false, rest),
        _ => return Err(bad_address()),
    };
    let host_and_port = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match host_and_port.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| bad_address())?),
        None => (host_and_port, if secure { 443 } else { 80 }),
    };
    let mut last_error = bad_address();
    let mut tcp = None;
    for address in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(error) => last_error = Error::Io(error),
        }
    }
    let tcp = tcp.ok_or(last_error)?;
    tcp.set_read_timeout(Some(QUIET))?;
    tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    {
        let mut state = shared.lock();
        if state.stop {
            return Err(Error::ConnectionClosed);
        }
        state.socket = Some(tcp.try_clone()?);
    }
    let stream: Box<dyn Stream> = if secure { Box::new(encrypt(host, tcp)?) } else { Box::new(tcp) };
    let config = WebSocketConfig::default()
        .max_message_size(Some(LONGEST_MESSAGE))
        .max_frame_size(Some(LONGEST_MESSAGE));
    tungstenite::client::client_with_config(url, stream, Some(config))
        .map(|(socket, _)| socket)
        .map_err(|error| match error {
            tungstenite::HandshakeError::Failure(error) => error,
            tungstenite::HandshakeError::Interrupted(_) => Error::Io(ErrorKind::TimedOut.into()),
        })
}

fn encrypt(
    host: &str,
    tcp: TcpStream,
) -> std::io::Result<rustls::StreamOwned<rustls::ClientConnection, TcpStream>> {
    let other = |error: &dyn std::fmt::Display| std::io::Error::other(error.to_string());
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    #[allow(deprecated, reason = "`ureq` uses it too; the other one would add a second crypto library")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| other(&e))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = host.to_owned().try_into().map_err(|e: rustls::pki_types::InvalidDnsNameError| other(&e))?;
    let connection = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| other(&e))?;
    Ok(rustls::StreamOwned::new(connection, tcp))
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc;

    use super::*;

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The thread lets go of its half when it ends.
    fn has_ended(shared: &Arc<Shared>, others: usize) -> bool {
        Arc::strong_count(shared) == others
    }

    /// A server that accepts one connection and hands it over once the key has arrived.
    fn server() -> (String, mpsc::Receiver<WebSocket<TcpStream>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            socket.send(Message::text(r#"{"event":"connected","retry":10000}"#)).unwrap();
            let request: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(request["action"], "createSubscriptions");
            assert_eq!(request["subscriptions"], json!([{ "apiKey": "secret" }]));
            tx.send(socket).unwrap();
        });
        (url, rx)
    }

    #[test]
    fn changes_arrive_and_dropping_it_ends_the_connection() {
        let (url, sockets) = server();
        let wake = Arc::<WakeSignal>::default();
        let seen = wake.seen();
        let live = LiveUpdates::start(&url, "secret".to_owned(), Arc::clone(&wake)).unwrap();
        let mut socket = sockets.recv_timeout(Duration::from_secs(10)).unwrap();
        for message in [
            r#"{"event":"subscriptionsCreated","subscriptions":[{"apiKey":"secret","topics":["/users/42"]}],"errors":[]}"#,
            r#"{"event":"topicUpdated","topic":"/users/42","version":7}"#,
            r#"{"event":"topicUpdated","topic":"/groups/5","version":3}"#,
            r#"{"event":"topicUpdated","topic":"/users/42","version":8}"#,
            r#"{"event":"topicAdded","apiKey":"secret","topic":"/groups/6"}"#,
        ] {
            socket.send(Message::text(message)).unwrap();
        }
        until("all the news", || live.shared.lock().news.contains(&LiveNews::LibrariesChanged));
        assert_ne!(wake.seen(), seen, "the window is woken");
        let changed = |topic: &str, version| LiveNews::Changed { topic: topic.to_owned(), version };
        assert_eq!(
            live.take(),
            [LiveNews::Listening, changed("/groups/5", 3), changed("/users/42", 8), LiveNews::LibrariesChanged]
        );
        assert!(live.take().is_empty());

        let shared = Arc::clone(&live.shared);
        drop(live);
        socket.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let end = socket.read().unwrap_err();
        let too_late = matches!(&end, Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut));
        // On Windows it can take until the server closes its side, which comes next.
        assert!(cfg!(windows) || !too_late, "the server sees the end");
        drop(socket);
        until("the thread ends", || has_ended(&shared, 1));
    }

    #[test]
    fn a_refused_key_is_not_tried_again() {
        for answer in [
            Message::text(r#"{"event":"subscriptionsCreated","subscriptions":[],"errors":[{"error":"Invalid"}]}"#),
            Message::Close(Some(tungstenite::protocol::CloseFrame { code: 4403.into(), reason: "Invalid API key".into() })),
        ] {
            let (url, sockets) = server();
            let live = LiveUpdates::start(&url, "secret".to_owned(), Default::default()).unwrap();
            let mut socket = sockets.recv_timeout(Duration::from_secs(10)).unwrap();
            socket.send(answer).unwrap();
            until("the end", || has_ended(&live.shared, 1));
            assert!(live.take().is_empty());
        }
    }

    #[test]
    fn dropping_it_while_it_waits_for_the_next_try_ends_it() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let live = LiveUpdates::start(&format!("ws://{closed}"), "secret".to_owned(), Default::default()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!has_ended(&live.shared, 1), "it tries again later");
        let shared = Arc::clone(&live.shared);
        drop(live);
        until("the thread ends", || has_ended(&shared, 1));
    }

    #[test]
    fn unknown_or_broken_messages_are_ignored() {
        for text in ["", "{", "[]", "null", r#"{"event":5}"#, r#"{"event":"topicUpdated","topic":"/users/1"}"#, r#"{"event":"new"}"#] {
            assert_eq!(read_message(text), Received::Other, "{text}");
        }
    }
}
