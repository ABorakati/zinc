//! Waiting for the next client of a listening socket, without looking for the end now and then.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const WAKE_TIMEOUT: Duration = Duration::from_secs(1);
const WAKE_ATTEMPTS: usize = 3;
/// Upper bound on queued connections drained while removing Zinc's own wake socket.
const DRAIN_WAKE_CAP: usize = 64;

/// An `accept` that failed because the client gave up, not because of the listener.
pub(super) fn is_about_the_client(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}

/// The wait of one thread for the clients of one socket, which another thread can end.
pub(super) struct Accepting {
    state: Mutex<State>,
    ended: Condvar,
}

struct State {
    addr: SocketAddr,
    ending: bool,
    /// The thread is in `accept`, or has just left it.
    waiting: bool,
    /// Another thread is connecting the wake socket outside the lock.
    waking: bool,
    /// The connection that ends the wait and its local address, until taken out of the queue.
    wake: Option<(TcpStream, SocketAddr)>,
}

impl Accepting {
    pub(super) fn new(addr: SocketAddr) -> Self {
        Self {
            state: Mutex::new(State {
                addr,
                ending: false,
                waiting: false,
                waking: false,
                wake: None,
            }),
            ended: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn set_addr(&self, addr: SocketAddr) {
        self.lock().addr = addr;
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
            if state.ending && state.wake.is_none() && !state.waking {
                return None;
            }
            state.waiting = true;
        }
        let client = listener.accept();
        let mut state = self.lock();
        // Wait until an in-flight `end()` publishes its wake address before clearing `waiting`
        // or classifying `client`, so Zinc's wake socket is never mistaken for a real client.
        while state.waking {
            state = self
                .ended
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.waiting = false;
        let wake_addr = state.wake.as_ref().map(|(_, addr)| *addr);
        match client {
            Ok((_, peer)) if wake_addr == Some(peer) => {
                state.wake = None;
                None
            }
            client => Some(client.map(|(stream, _)| stream)),
        }
    }

    /// Removes Zinc's own wake connection from `listener`'s queue on early-exit paths such as
    /// `stop` or an unrecoverable `accept` error.
    pub(super) fn drain_wake(&self, listener: &TcpListener) {
        let mut state = self.lock();
        while state.waking {
            state = self
                .ended
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // Keep `wake` alive until after the loop so its local ephemeral address cannot be reused.
        let Some((wake, wake_addr)) = state.wake.take() else {
            return;
        };
        drop(state);

        if listener.set_nonblocking(true).is_ok() {
            for _ in 0..DRAIN_WAKE_CAP {
                match listener.accept() {
                    Ok((stream, peer)) if peer == wake_addr => {
                        drop(stream);
                        break;
                    }
                    Ok((stream, _)) => drop(stream),
                    Err(e) if is_about_the_client(&e) => continue,
                    Err(_) => break,
                }
            }
            let _ = listener.set_nonblocking(false);
        }
        drop(wake);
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
        let addr = {
            let mut state = self.lock();
            state.ending = true;
            self.ended.notify_all();
            while state.waking {
                state = self
                    .ended
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if !state.waiting || state.wake.is_some() {
                return true;
            }
            state.waking = true;
            state.addr
        };
        // Only a connection ends `accept` on every system; `zn_http_server` does the same.
        // Connect without holding `self.state` so a full backlog cannot deadlock with the worker
        // thread leaving `accept`.
        let mut connected = None;
        for _ in 0..WAKE_ATTEMPTS {
            match TcpStream::connect_timeout(&addr, WAKE_TIMEOUT) {
                Ok(wake) => match wake.local_addr() {
                    Ok(wake_addr) => {
                        connected = Some((wake, wake_addr));
                        break;
                    }
                    Err(e) => {
                        log::warn!("zn-services(wp): could not read wake socket address: {e}");
                    }
                },
                Err(e) => log::warn!("zn-services(wp): could not stop accepting connections: {e}"),
            }
        }
        let mut state = self.lock();
        state.waking = false;
        let ok = match connected {
            Some((wake, wake_addr)) => {
                if state.waiting {
                    state.wake = Some((wake, wake_addr));
                } else {
                    drop(wake);
                }
                true
            }
            None => !state.waiting,
        };
        self.ended.notify_all();
        ok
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
        let addr = accepting.lock().addr;
        let client = TcpStream::connect(addr).expect("connect");
        assert!(accepting.end());
        assert!(accepting.next(&socket).is_none());
        let (_, peer) = socket.accept().expect("the client still waits");
        assert_eq!(peer, client.local_addr().expect("address"));
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn a_client_that_comes_just_before_the_end_is_served() {
        let (socket, accepting) = listener();
        let addr = accepting.lock().addr;
        // As if the thread were in `accept` and had not seen the client yet.
        accepting.lock().waiting = true;
        let client = TcpStream::connect(addr).expect("connect");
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
    fn drain_wake_removes_wake_when_a_real_client_is_queued_ahead() {
        let (socket, accepting) = listener();
        let addr = accepting.lock().addr;
        accepting.lock().waiting = true;
        let _real_client = TcpStream::connect(addr).expect("connect real client");
        assert!(accepting.end());
        assert!(accepting.lock().wake.is_some());
        accepting.drain_wake(&socket);
        assert!(accepting.lock().wake.is_none());
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn drain_wake_removes_wake_after_next_accepts_a_real_client() {
        let (socket, accepting) = listener();
        let addr = accepting.lock().addr;
        accepting.lock().waiting = true;
        let real_client = TcpStream::connect(addr).expect("connect real client");
        assert!(accepting.end());
        let served = accepting
            .next(&socket)
            .expect("the real client")
            .expect("accepted");
        assert_eq!(
            served.peer_addr().expect("peer"),
            real_client.local_addr().expect("address")
        );
        assert!(accepting.lock().wake.is_some());
        accepting.drain_wake(&socket);
        assert!(accepting.lock().wake.is_none());
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn end_captures_wake_addr_eagerly_and_coordinates_concurrent_callers() {
        let (socket, accepting) = listener();
        let waiting = Arc::clone(&accepting);
        let worker = thread::spawn(move || {
            assert!(waiting.next(&socket).is_none());
            socket
        });
        while !accepting.lock().waiting {
            thread::yield_now();
        }
        let end_a = Arc::clone(&accepting);
        let end_b = Arc::clone(&accepting);
        let t_a = thread::spawn(move || end_a.end());
        let t_b = thread::spawn(move || end_b.end());
        assert!(t_a.join().expect("end_a"));
        assert!(t_b.join().expect("end_b"));
        let socket = worker.join().expect("worker ended");
        let state = accepting.lock();
        assert!(!state.waking);
        assert!(state.wake.is_none());
        drop(state);
        assert_queue_is_empty(&socket);
    }

    #[test]
    fn end_stores_matching_wake_local_addr_and_set_addr_updates_target() {
        let (socket, accepting) = listener();
        let addr = socket.local_addr().expect("address");
        let wrong_addr: SocketAddr = ([127, 0, 0, 1], 1).into();
        let accepting_retargeted = Accepting::new(wrong_addr);
        accepting_retargeted.set_addr(addr);
        accepting_retargeted.lock().waiting = true;
        assert!(accepting_retargeted.end());
        {
            let state = accepting_retargeted.lock();
            assert!(!state.waking);
            let (wake, wake_addr) = state.wake.as_ref().expect("wake stored");
            assert_eq!(*wake_addr, wake.local_addr().expect("local addr"));
        }
        assert!(accepting_retargeted.next(&socket).is_none());
        assert_queue_is_empty(&socket);
        drop(accepting);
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
