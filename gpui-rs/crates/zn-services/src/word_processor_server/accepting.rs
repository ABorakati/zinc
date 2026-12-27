//! Waiting for the next client of a listening socket, without looking for the end now and then.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const WAKE_TIMEOUT: Duration = Duration::from_secs(1);
const WAKE_ATTEMPTS: usize = 3;

/// The wait of one thread for the clients of one socket, which another thread can end.
pub(super) struct Accepting {
    addr: SocketAddr,
    state: Mutex<State>,
    ended: Condvar,
}

#[derive(Default)]
struct State {
    ending: bool,
    /// The thread is in `accept`, or has just left it.
    waiting: bool,
    /// The connection that ends the wait, until the thread has taken it out of the queue.
    wake: Option<TcpStream>,
}

impl Accepting {
    pub(super) fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            state: Mutex::default(),
            ended: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn ending(&self) -> bool {
        self.lock().ending
    }

    /// The next client, or `None` after [`Self::end`]. Nothing of Zinc's own is left in the
    /// socket's queue then: a supervisor that holds the socket would start an engine for it.
    pub(super) fn next(&self, listener: &TcpListener) -> Option<io::Result<TcpStream>> {
        {
            let mut state = self.lock();
            // A client can come just before the connection that ends the wait. That one is still
            // in the queue then, so go on until it is out.
            if state.ending && state.wake.is_none() {
                return None;
            }
            state.waiting = true;
        }
        let client = listener.accept();
        let mut state = self.lock();
        state.waiting = false;
        let wake = state.wake.as_ref().and_then(|wake| wake.local_addr().ok());
        match client {
            Ok((_, peer)) if wake == Some(peer) => {
                state.wake = None;
                None
            }
            client => Some(client.map(|(stream, _)| stream)),
        }
    }

    /// Waits for `time`, or until [`Self::end`].
    pub(super) fn pause(&self, time: Duration) {
        let _ = self
            .ended
            .wait_timeout_while(self.lock(), time, |state| !state.ending);
    }

    /// Makes [`Self::next`] return `None`, also when it is waiting now. `false` if the waiting
    /// thread could not be told.
    pub(super) fn end(&self) -> bool {
        let mut state = self.lock();
        state.ending = true;
        self.ended.notify_all();
        if !state.waiting || state.wake.is_some() {
            return true;
        }
        // Only a connection ends `accept` on every system; `zn_http_server` does the same.
        for _ in 0..WAKE_ATTEMPTS {
            match TcpStream::connect_timeout(&self.addr, WAKE_TIMEOUT) {
                Ok(wake) => {
                    state.wake = Some(wake);
                    return true;
                }
                Err(e) => log::warn!("zn-services(wp): could not stop accepting connections: {e}"),
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    use super::*;

    fn listener() -> (TcpListener, Arc<Accepting>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let addr = listener.local_addr().expect("address");
        (listener, Arc::new(Accepting::new(addr)))
    }

    fn assert_queue_is_empty(listener: &TcpListener) {
        listener.set_nonblocking(true).expect("do not wait");
        let left = listener.accept().expect_err("nothing is left in the queue");
        assert_eq!(left.kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn a_waiting_thread_ends_and_leaves_nothing_in_the_queue() {
        let (socket, accepting) = listener();
        let waiting = Arc::clone(&accepting);
        let thread = thread::spawn(move || {
            assert!(waiting.next(&socket).is_none());
            socket
        });
        while !accepting.lock().waiting {
            thread::yield_now();
        }
        assert!(accepting.end());
        assert!(accepting.end(), "ending twice is fine");
        assert_queue_is_empty(&thread.join().expect("ended"));
    }

    #[test]
    fn an_end_before_the_wait_leaves_the_clients_in_the_queue() {
        let (socket, accepting) = listener();
        let client = TcpStream::connect(accepting.addr).expect("connect");
        assert!(accepting.end());
        assert!(accepting.next(&socket).is_none());
        let (_, peer) = socket.accept().expect("the client still waits");
        assert_eq!(peer, client.local_addr().expect("address"));
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn a_client_that_comes_just_before_the_end_is_served() {
        let (socket, accepting) = listener();
        // As if the thread were in `accept` and had not seen the client yet.
        accepting.lock().waiting = true;
        let client = TcpStream::connect(accepting.addr).expect("connect");
        assert!(accepting.end());
        let served = accepting.next(&socket).expect("the client").expect("accepted");
        assert_eq!(
            served.peer_addr().expect("peer"),
            client.local_addr().expect("address")
        );
        assert!(accepting.next(&socket).is_none());
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn a_pause_ends_early() {
        let (_socket, accepting) = listener();
        let pausing = Arc::clone(&accepting);
        let started = Instant::now();
        let thread = thread::spawn(move || pausing.pause(Duration::from_secs(60)));
        assert!(accepting.end());
        thread.join().expect("ended");
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
