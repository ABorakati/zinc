//! Zinc: ending the accept thread without losing a client, and knowing which clients still have to
//! send their request.

use std::io::{Error as IoError, ErrorKind, Result as IoResult};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const CONNECT_ATTEMPTS: usize = 3;

/// Shared by the server and its accept thread.
#[derive(Default)]
pub(crate) struct AcceptControl {
    stop: AtomicBool,
    state: Mutex<State>,
    /// Accepted connections whose first request has not arrived.
    starting: AtomicUsize,
}

#[derive(Default)]
struct State {
    /// The connection that wakes the accept thread. It stays open until it is accepted.
    wake: Option<TcpStream>,
    /// The thread accepts nothing more.
    ended: bool,
}

impl AcceptControl {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the accept thread end, by connecting to it: it waits inside `accept`, and no other
    /// way to end that works the same on every system.
    pub(crate) fn stop(&self, addr: SocketAddr) -> IoResult<()> {
        // Set first: whoever accepts the connection below finds it set.
        self.stop.store(true, Ordering::SeqCst);
        let mut state = self.lock();
        if state.ended || state.wake.is_some() {
            return Ok(());
        }
        let mut attempt = 1;
        loop {
            match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(wake) => {
                    state.wake = Some(wake);
                    return Ok(());
                }
                Err(e) if attempt == CONNECT_ATTEMPTS => return Err(e),
                Err(_) => attempt += 1,
            }
        }
    }

    /// Whether `peer` is the connection made by `stop`. Nothing but the accept thread calls this,
    /// and it must then end.
    pub(crate) fn is_wake(&self, peer: Option<SocketAddr>) -> bool {
        if !self.stop.load(Ordering::SeqCst) {
            return false;
        }
        let mut state = self.lock();
        let wake = state.wake.as_ref().and_then(|wake| wake.local_addr().ok());
        if wake.is_none() || wake != peer {
            return false;
        }
        *state = State {
            wake: None,
            ended: true,
        };
        true
    }

    pub(crate) fn mark_ended(&self) {
        self.lock().ended = true;
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.lock().ended
    }

    pub(crate) fn starting(&self) -> usize {
        self.starting.load(Ordering::SeqCst)
    }

    pub(crate) fn client_starts(self: &Arc<Self>) -> Starting {
        self.starting.fetch_add(1, Ordering::SeqCst);
        Starting(Arc::clone(self))
    }
}

/// Counts a connection until its first request has arrived.
pub(crate) struct Starting(Arc<AcceptControl>);

impl Drop for Starting {
    fn drop(&mut self) {
        self.0.starting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An `accept` that failed because of the client it was for, not because of the listener.
pub(crate) fn only_this_client(e: &IoError) -> bool {
    matches!(
        e.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted
    )
}
