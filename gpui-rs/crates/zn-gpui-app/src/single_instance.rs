//! One desktop window per user and library.
//!
//! Each running window holds a lock file named after its library and writes the port it answers on
//! beside it. A later start of the same library asks that app to raise its window and then exits,
//! so two copies never write the same library and settings.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often a second start looks again while the first one is still starting or closing.
const RETRY_EVERY: Duration = Duration::from_millis(150);

struct Held {
    /// The OS drops the lock when this closes, also after a crash.
    _lock: File,
    port_file: PathBuf,
    /// The port last written to `port_file`; 0 while none was.
    port: u16,
}

/// This process's claim on the library its window shows.
pub struct Instance {
    dir: PathBuf,
    /// The last library [`Instance::follow`] looked at, held or not.
    library: String,
    held: Option<Held>,
}

/// What [`claim`] found.
pub enum Claim {
    /// This process now holds the library.
    Owned(Instance),
    /// Another Zinc holds it and raised its window.
    Raised,
    /// Another Zinc holds it and did not answer in time.
    NotResponding,
}

/// Take `library`, or ask the Zinc that has it to raise its window. `raise` is given that app's
/// port and says whether it did. Retries for up to `wait`: the other app may still be starting, or
/// may be closing and about to let go.
pub fn claim(
    dir: PathBuf,
    library: &str,
    wait: Duration,
    mut raise: impl FnMut(u16) -> bool,
) -> io::Result<Claim> {
    let mut instance = Instance::new(dir);
    let started = Instant::now();
    loop {
        if instance.hold(library)? {
            return Ok(Claim::Owned(instance));
        }
        let port = fs::read_to_string(instance.path(library, "port"))
            .ok()
            .and_then(|text| text.trim().parse::<u16>().ok());
        if port.is_some_and(&mut raise) {
            return Ok(Claim::Raised);
        }
        if started.elapsed() >= wait {
            return Ok(Claim::NotResponding);
        }
        std::thread::sleep(RETRY_EVERY);
    }
}

impl Instance {
    /// Holds nothing yet: a first run, before a library is chosen.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            library: String::new(),
            held: None,
        }
    }

    /// Keep the claim on the library the window shows now and publish the port the app answers on
    /// (0 while its server is not up). Returns `false`, once, when the window switched to a library
    /// another Zinc already has. An in-memory library keeps the previous claim.
    pub fn follow(&mut self, library: &str, port: u16) -> io::Result<bool> {
        let mut free = true;
        let trimmed = library.trim();
        if !trimmed.is_empty() && trimmed != ":memory:" && library != self.library {
            // Let go first: the new name may be another spelling of the same file.
            self.held = None;
            free = self.hold(library)?;
        }
        if port != 0
            && let Some(held) = &mut self.held
            && held.port != port
        {
            held.port = port;
            fs::write(&held.port_file, port.to_string())?;
        }
        Ok(free)
    }

    /// Try to lock `library`; `false` when another process has it.
    fn hold(&mut self, library: &str) -> io::Result<bool> {
        library.clone_into(&mut self.library);
        fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path(library, "lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(err)) => return Err(err),
        }
        let port_file = self.path(library, "port");
        // A port left by an earlier run is not this one's.
        match fs::remove_file(&port_file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        self.held = Some(Held {
            _lock: lock,
            port_file,
            port: 0,
        });
        Ok(true)
    }

    fn path(&self, library: &str, extension: &str) -> PathBuf {
        self.dir
            .join(format!("{:016x}.{extension}", library_id(library)))
    }
}

/// The same number for every way of writing one library's path.
fn library_id(library: &str) -> u64 {
    let path = std::path::absolute(library).unwrap_or_else(|_| PathBuf::from(library));
    // A file that is not there yet is named through its folder, as it will be once it is.
    let path = fs::canonicalize(&path)
        .ok()
        .or_else(|| {
            let folder = fs::canonicalize(path.parent().unwrap_or(Path::new("."))).ok()?;
            Some(folder.join(path.file_name()?))
        })
        .unwrap_or(path);
    let mut key = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        key = key.to_lowercase();
    }
    zn_doc_cite::fnv1a_hash(key.as_bytes())
}

/// Ask the Zinc listening on `127.0.0.1:{port}` to bring its window to the front. `true` only when
/// an app with a window says it will (a background service says no). It also opens `link`, a
/// `zinc://` link this start was given.
pub fn request_show_window(port: u16, link: Option<&str>) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(300)) else {
        return false;
    };
    let timeout = Some(Duration::from_secs(1));
    if stream.set_read_timeout(timeout).is_err() || stream.set_write_timeout(timeout).is_err() {
        return false;
    }
    let auth_header = zn_engine_ctl::local_auth::load_token()
        .map(|tok| format!("Authorization: Bearer {tok}\r\n"))
        .unwrap_or_default();
    let body = link
        .map(|link| serde_json::json!({ "link": link }).to_string())
        .unwrap_or_default();
    let request = format!(
        "POST /api/internal/show-window HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = Vec::new();
    // A connection left open ends in a timeout: judge what arrived.
    let _ = stream.take(4096).read_to_end(&mut response);
    let response = String::from_utf8_lossy(&response);
    response.starts_with("HTTP/1.1 200") && response.contains("\"shown\":true")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("zinc-instance-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            assert!(fs::create_dir_all(&root).is_ok());
            Self(root)
        }

        fn library(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn start(folder: &Folder, library: &str) -> (Claim, Option<u16>) {
        let mut asked = None;
        let claim = claim(
            folder.0.join("instances"),
            library,
            Duration::ZERO,
            |port| {
                asked = Some(port);
                true
            },
        );
        match claim {
            Ok(claim) => (claim, asked),
            Err(err) => panic!("claim failed: {err}"),
        }
    }

    #[test]
    fn a_second_start_raises_the_window_that_has_the_library() {
        let folder = Folder::new("second");
        let library = folder.library("a.sqlite");
        let (Claim::Owned(mut first), None) = start(&folder, &library) else {
            panic!("the first start owns the library");
        };
        assert!(matches!(first.follow(&library, 4567), Ok(true)));

        // The same file written another way, before and after it exists.
        let respelled = folder.0.join(".").join("a.sqlite");
        let respelled = respelled.to_string_lossy();
        assert!(matches!(start(&folder, &respelled), (Claim::Raised, Some(4567))));
        assert!(fs::write(&library, b"").is_ok());
        assert!(matches!(start(&folder, &library), (Claim::Raised, Some(4567))));
        assert!(matches!(
            start(&folder, &folder.library("b.sqlite")),
            (Claim::Owned(_), None)
        ));

        drop(first);
        assert!(matches!(start(&folder, &library), (Claim::Owned(_), None)));
    }

    #[test]
    fn switching_to_a_library_open_elsewhere_is_reported_once() {
        let folder = Folder::new("switch");
        let (a, b) = (folder.library("a.sqlite"), folder.library("b.sqlite"));
        let (Claim::Owned(_other), _) = start(&folder, &b) else {
            panic!("b is free");
        };
        let (Claim::Owned(mut window), _) = start(&folder, &a) else {
            panic!("a is free");
        };
        assert!(matches!(window.follow(":memory:", 1), Ok(true)));
        assert!(matches!(start(&folder, &a), (Claim::Raised, Some(1))));
        assert!(matches!(window.follow(&b, 1), Ok(false)));
        assert!(matches!(window.follow(&b, 1), Ok(true)));
        // Its old library is free again.
        assert!(matches!(start(&folder, &a), (Claim::Owned(_), None)));
    }

    #[test]
    fn a_second_start_hands_its_link_over() {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
            panic!("no loopback port");
        };
        let Ok(address) = listener.local_addr() else {
            panic!("no local address");
        };
        let server = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return String::new();
            };
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\n\r\n{{\"shown\":true}}");
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        let link = "zinc://select/library/items/ABCD1234";
        assert!(request_show_window(address.port(), Some(link)));
        let request = server.join().unwrap_or_default();
        let body = format!(r#"{{"link":"{link}"}}"#);
        assert!(request.ends_with(&format!("\r\n\r\n{body}")), "{request}");
        assert!(request.contains(&format!("Content-Length: {}\r\n", body.len())));
    }

    #[test]
    fn only_an_app_that_says_yes_counts_as_raised() {
        for (body, raised) in [(r#"{"shown":true}"#, true), (r#"{"shown":false}"#, false)] {
            let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
                panic!("no loopback port");
            };
            let Ok(address) = listener.local_addr() else {
                panic!("no local address");
            };
            let server = std::thread::spawn(move || {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = [0u8; 512];
                let _ = stream.read(&mut request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
            assert_eq!(request_show_window(address.port(), None), raised);
            assert!(server.join().is_ok());
        }
    }
}
