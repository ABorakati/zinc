//! Listening sockets this process was given, or bound ahead of its servers.
//!
//! systemd and launchd listen on the engine's ports while it is not running and hand the open
//! sockets over when they start it. The desktop app binds the ports before its servers are
//! ready, so that a client waits in the socket's queue instead of being refused. Both put the
//! sockets here, and each server takes the one for its port.

use std::io;
use std::net::TcpListener;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Name of the socket entry in the macOS LaunchAgent.
pub(crate) const LAUNCHD_SOCKETS: &str = "Listeners";

static OFFERED: Mutex<Vec<TcpListener>> = Mutex::new(Vec::new());

/// Open listening sockets, looked up by port.
#[derive(Debug, Default)]
pub struct ListenSockets(Vec<TcpListener>);

impl ListenSockets {
    /// The sockets systemd (`LISTEN_FDS`) or launchd opened for this process. Call once, before
    /// anything else opens files. Empty when the process was started in any other way.
    pub fn from_supervisor() -> Self {
        #[cfg(target_os = "macos")]
        let fds = launchd_fds();
        #[cfg(all(unix, not(target_os = "macos")))]
        let fds = systemd_fds(
            std::env::var("LISTEN_PID").ok().as_deref(),
            std::env::var("LISTEN_FDS").ok().as_deref(),
            std::process::id(),
        );
        #[cfg(unix)]
        {
            Self(fds.into_iter().filter_map(adopt).collect())
        }
        #[cfg(not(unix))]
        {
            Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn push(&mut self, socket: TcpListener) {
        self.0.push(socket);
    }

    /// Whether one of the sockets listens on `port`.
    pub fn has(&self, port: u16) -> bool {
        self.0.iter().any(|socket| listens_on(socket, port))
    }

    /// Makes the sockets available to the servers this process starts.
    pub fn offer(self) {
        lock_offered().extend(self.0);
    }

    /// Closes the connections that are waiting, for a process that cannot serve them. Without
    /// this the supervisor sees them again and starts the process over and over.
    pub fn refuse_waiting(self) {
        for socket in self.0 {
            if socket.set_nonblocking(true).is_ok() {
                while socket.accept().is_ok() {}
            }
        }
    }
}

fn listens_on(socket: &TcpListener, port: u16) -> bool {
    socket.local_addr().is_ok_and(|addr| addr.port() == port)
}

fn lock_offered() -> std::sync::MutexGuard<'static, Vec<TcpListener>> {
    OFFERED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The offered socket for `127.0.0.1:<port>`, or a newly bound one.
pub(crate) fn listen_on(port: u16) -> io::Result<TcpListener> {
    let offered = {
        let mut offered = lock_offered();
        offered
            .iter()
            .position(|socket| listens_on(socket, port))
            .map(|i| offered.swap_remove(i))
    };
    match offered {
        Some(socket) => {
            // On Unix the flag belongs to the socket, not to this process: an earlier engine set
            // it. On Windows it belongs to the handle, which is this one.
            socket.set_nonblocking(false)?;
            Ok(socket)
        }
        None => TcpListener::bind(("127.0.0.1", port)),
    }
}

/// Waits for `thread`, but not for ever: ending the process must not depend on it.
pub(crate) fn ends_within<T>(thread: &JoinHandle<T>, limit: Duration) -> bool {
    let started = Instant::now();
    while !thread.is_finished() {
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

/// Descriptors named by systemd's `LISTEN_PID` / `LISTEN_FDS`; none when they are meant for
/// another process.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn systemd_fds(listen_pid: Option<&str>, listen_fds: Option<&str>, own_pid: u32) -> Vec<i32> {
    const FIRST: i32 = 3;
    if listen_pid.and_then(|pid| pid.parse().ok()) != Some(own_pid) {
        return Vec::new();
    }
    match listen_fds.and_then(|n| n.parse::<i32>().ok()) {
        Some(n) if (1..=64).contains(&n) => (FIRST..FIRST + n).collect(),
        _ => Vec::new(),
    }
}

/// Descriptors launchd opened for the [`LAUNCHD_SOCKETS`] entry of this job.
#[cfg(target_os = "macos")]
fn launchd_fds() -> Vec<i32> {
    use std::ffi::{CString, c_char, c_int, c_void};

    unsafe extern "C" {
        fn launch_activate_socket(name: *const c_char, fds: *mut *mut c_int, count: *mut usize)
        -> c_int;
        fn free(ptr: *mut c_void);
    }

    let Ok(name) = CString::new(LAUNCHD_SOCKETS) else {
        return Vec::new();
    };
    let mut fds: *mut c_int = std::ptr::null_mut();
    let mut count = 0usize;
    // SAFETY: the pointers are valid for the call. On success launchd returns an array of
    // `count` descriptors that the caller frees.
    unsafe {
        if launch_activate_socket(name.as_ptr(), &mut fds, &mut count) != 0 || fds.is_null() {
            return Vec::new();
        }
        let found = std::slice::from_raw_parts(fds, count).to_vec();
        free(fds.cast());
        found
    }
}

/// Takes over a descriptor the supervisor passed. Anything but a loopback socket is closed.
#[cfg(unix)]
fn adopt(fd: i32) -> Option<TcpListener> {
    use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};

    // SAFETY: the supervisor opened `fd` for this process and nothing else uses it.
    let copy = unsafe { BorrowedFd::borrow_raw(fd) }
        .try_clone_to_owned()
        .ok()?;
    // The copy closes on exec, unlike the original: a picker window started by the engine must
    // not keep the ports.
    // SAFETY: copying it succeeded, so `fd` is open, and this is its only owner.
    drop(unsafe { OwnedFd::from_raw_fd(fd) });
    let socket = TcpListener::from(copy);
    socket
        .local_addr()
        .is_ok_and(|addr| addr.ip().is_loopback())
        .then_some(socket)
}

#[cfg(test)]
mod drain_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;

    fn socket() -> (TcpListener, u16) {
        let socket = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = socket.local_addr().expect("address").port();
        (socket, port)
    }

    #[test]
    fn systemd_descriptors_are_only_for_the_named_process() {
        assert_eq!(systemd_fds(Some("42"), Some("3"), 42), [3, 4, 5]);
        assert!(systemd_fds(Some("41"), Some("3"), 42).is_empty());
        assert!(systemd_fds(None, Some("3"), 42).is_empty());
        assert!(systemd_fds(Some("42"), None, 42).is_empty());
        assert!(systemd_fds(Some("42"), Some("-1"), 42).is_empty());
        assert!(systemd_fds(Some("42"), Some("junk"), 42).is_empty());
    }

    #[test]
    fn sockets_are_matched_by_port_whatever_their_order() {
        let (first, first_port) = socket();
        let (second, second_port) = socket();
        let client = TcpStream::connect(("127.0.0.1", first_port)).expect("connect");
        let mut sockets = ListenSockets::default();
        sockets.push(second);
        sockets.push(first);
        assert!(sockets.has(first_port) && sockets.has(second_port));
        sockets.offer();

        let taken = listen_on(first_port).expect("offered socket");
        let (_, peer) = taken.accept().expect("the client that was already waiting");
        assert_eq!(peer, client.local_addr().expect("client address"));
        let other = listen_on(second_port).expect("offered socket");
        assert_eq!(other.local_addr().expect("address").port(), second_port);
        assert!(
            listen_on(first_port).is_err(),
            "each socket is given out once; the port is in use now"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_adopted_socket_is_not_inherited_by_programs_the_engine_starts() {
        use std::os::fd::{AsRawFd, IntoRawFd};

        let (original, port) = socket();
        let adopted = adopt(original.into_raw_fd()).expect("adopt");
        assert_eq!(adopted.local_addr().expect("address").port(), port);
        let fd = adopted.as_raw_fd();
        let inherited = std::process::Command::new("sh")
            .args(["-c", &format!("[ -e /dev/fd/{fd} ]")])
            .status()
            .expect("sh");
        assert!(!inherited.success());
    }

    #[test]
    fn refused_clients_see_a_closed_connection() {
        let (socket, port) = socket();
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let keep_open = socket.try_clone().expect("the supervisor's copy");
        // On Windows each handle has its own flag.
        keep_open.set_nonblocking(true).expect("do not wait");
        ListenSockets(vec![socket]).refuse_waiting();
        assert_eq!(client.read(&mut [0u8; 1]).expect("closed cleanly"), 0);
        assert_eq!(
            keep_open.accept().expect_err("nothing is waiting").kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
