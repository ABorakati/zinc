use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};

/// Connections that may fail in a row before the remaining files are left for the next sync.
const MAX_FAILED_CONNECTIONS: usize = 3;

/// Counts connections that failed in a row. Any answer, also an error status, starts again.
///
/// A download whose connection fails is tried once more: a connection can go dead halfway through a
/// file while the server is well and answers new ones.
pub(crate) struct ConnectionGuard<'a> {
    inner: &'a dyn HttpBackend,
    failed: AtomicUsize,
}

impl<'a> ConnectionGuard<'a> {
    pub fn new(inner: &'a dyn HttpBackend) -> Self {
        Self { inner, failed: AtomicUsize::new(0) }
    }

    /// The server does not answer any more.
    pub fn is_lost(&self) -> bool {
        self.failed.load(Ordering::Relaxed) >= MAX_FAILED_CONNECTIONS
    }
}

/// The server answered, with a file that is too large.
fn is_answer(error: &CoreError) -> bool {
    matches!(error, CoreError::Unsupported(_))
}

impl HttpBackend for ConnectionGuard<'_> {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let again = (req.method == "GET").then(|| req.clone());
        let time_for_file = req.timeout_ms.map(Duration::from_millis);
        let started = Instant::now();
        let result = self.send_once(req);
        match again {
            // A file that used up its whole time would not arrive in time the second time either.
            Some(req)
                if result.as_ref().is_err_and(|e| !is_answer(e))
                    && !self.is_lost()
                    && time_for_file.is_none_or(|time| started.elapsed() < time) =>
            {
                self.send_once(req)
            }
            _ => result,
        }
    }
}

impl ConnectionGuard<'_> {
    fn send_once(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let result = self.inner.send(req);
        if result.as_ref().map_or_else(is_answer, |_| true) {
            self.failed.store(0, Ordering::Relaxed);
        } else {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
        result
    }
}

#[derive(Default)]
pub(crate) struct FileCounts {
    pub downloaded: usize,
    pub uploaded: usize,
    pub failed: usize,
}

#[derive(Default)]
pub(crate) struct AttachmentSync {
    pub counts: FileCounts,
    pub phase_errors: Vec<String>,
}

impl AttachmentSync {
    pub fn record(&mut self, phase: &str, result: Result<FileCounts, impl Display>) {
        match result {
            Ok(counts) => {
                self.counts.downloaded += counts.downloaded;
                self.counts.uploaded += counts.uploaded;
                self.counts.failed += counts.failed;
            }
            Err(err) => self.phase_errors.push(format!("{phase}: {err}")),
        }
    }

    /// Counts the files of the group library `name` too.
    pub fn add(&mut self, group: Self, name: &str) {
        self.counts.downloaded += group.counts.downloaded;
        self.counts.uploaded += group.counts.uploaded;
        self.counts.failed += group.counts.failed;
        self.phase_errors.extend(group.phase_errors.into_iter().map(|e| format!("{name}: {e}")));
    }

    pub fn message_suffix(&self) -> String {
        let FileCounts {
            downloaded,
            uploaded,
            failed,
        } = self.counts;
        let phases_failed = self.phase_errors.len();
        if downloaded == 0 && uploaded == 0 && failed == 0 && phases_failed == 0 {
            return String::new();
        }

        let mut note = format!(", files ↓{downloaded}/↑{uploaded}");
        if failed > 0 {
            let operations = if failed == 1 {
                "operation"
            } else {
                "operations"
            };
            note.push_str(&format!(", {failed} attachment file {operations} failed"));
        }
        if phases_failed > 0 {
            let steps = if phases_failed == 1 { "step" } else { "steps" };
            note.push_str(&format!(", {phases_failed} attachment sync {steps} failed"));
        }
        note
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;

    use zn_http_fetch::http_client::UreqHttpBackend;

    use super::*;

    #[test]
    fn a_connection_is_lost_after_three_failures_in_a_row() {
        struct Scripted(std::sync::Mutex<Vec<bool>>);
        impl HttpBackend for Scripted {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                if self.0.lock().unwrap().remove(0) {
                    return Ok(HttpResponse { status: 404, headers: Default::default(), body: Vec::new() });
                }
                Err(zn_base::error::CoreError::Io("timeout".to_owned()))
            }
        }
        let http = Scripted(std::sync::Mutex::new(vec![false, false, true, false, false, false]));
        let guard = ConnectionGuard::new(&http);
        // The first and third download are tried twice; the fourth is the third failure in a row.
        let lost: Vec<bool> = (0..4)
            .map(|_| {
                let _ = guard.send(HttpRequest {
                    method: "GET".to_owned(),
                    url: "https://dav.example.com/zotero/A.prop".to_owned(),
                    headers: Default::default(),
                    body: None,
                    timeout_ms: None,
                });
                guard.is_lost()
            })
            .collect();
        assert_eq!(lost, [false, false, false, true]);
        assert!(http.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_file_that_is_too_large_is_not_a_failed_connection() {
        struct TooLarge(AtomicUsize);
        impl HttpBackend for TooLarge {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(CoreError::Unsupported("the file is larger than 1024 MB".to_owned()))
            }
        }
        let http = TooLarge(AtomicUsize::new(0));
        let guard = ConnectionGuard::new(&http);
        for _ in 0..4 {
            assert!(guard.send(download("https://dav.example.com/zotero/A.zip")).is_err());
        }
        assert!(!guard.is_lost());
        assert_eq!(http.0.load(Ordering::Relaxed), 4, "no file is tried twice");
    }

    /// A server that stops halfway through the file on its first `dead` connections, without
    /// closing them, and sends the whole file on later ones. Returns its address and the number of
    /// connections so far.
    fn serve_with_dead_connections(dead: usize) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let url = format!("http://{}/A.zip", listener.local_addr().expect("address"));
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for socket in listener.incoming() {
                let mut socket = socket.expect("connection");
                let _ = socket.read(&mut [0; 4096]);
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nhalf");
                if count.fetch_add(1, Ordering::Relaxed) >= dead {
                    let _ = socket.write_all(b"half");
                }
                open.push(socket);
            }
        });
        (url, connections)
    }

    fn download(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers: Default::default(),
            body: None,
            timeout_ms: Some(60_000),
        }
    }

    /// What happened with a real library: the data stopped halfway through a file, while the server
    /// answered new connections at once.
    #[test]
    fn a_download_on_a_dead_connection_is_tried_again_on_a_new_one() {
        let (url, connections) = serve_with_dead_connections(1);
        let http = UreqHttpBackend::zotero_api().with_silence_limit(Duration::from_millis(500));
        let guard = ConnectionGuard::new(&http);
        assert_eq!(guard.send(download(&url)).expect("the file").body, b"halfhalf");
        assert_eq!(connections.load(Ordering::Relaxed), 2);
        assert!(!guard.is_lost());
    }

    #[test]
    fn a_server_that_stays_silent_is_given_up_after_three_connections() {
        let (url, connections) = serve_with_dead_connections(usize::MAX);
        let http = UreqHttpBackend::zotero_api().with_silence_limit(Duration::from_millis(500));
        let guard = ConnectionGuard::new(&http);
        assert!(guard.send(download(&url)).is_err());
        assert!(!guard.is_lost());
        assert!(guard.send(download(&url)).is_err());
        assert!(guard.is_lost());
        assert_eq!(connections.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_download_that_used_up_its_time_and_an_upload_are_not_tried_again() {
        let (url, connections) = serve_with_dead_connections(usize::MAX);
        let http = UreqHttpBackend::zotero_api();
        let guard = ConnectionGuard::new(&http);
        let request = HttpRequest { timeout_ms: Some(500), ..download(&url) };
        assert!(guard.send(request.clone()).is_err());
        assert_eq!(connections.load(Ordering::Relaxed), 1);
        let upload = HttpRequest { method: "PUT".to_owned(), body: Some(vec![0; 8]), ..request };
        assert!(guard.send(upload).is_err());
        assert_eq!(connections.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn aggregates_partial_results_from_all_steps() {
        let mut sync = AttachmentSync::default();
        sync.record(
            "Upload missing attachments",
            Ok::<_, &str>(FileCounts {
                uploaded: 1,
                failed: 2,
                ..Default::default()
            }),
        );
        sync.record(
            "Reconcile attachments",
            Ok::<_, &str>(FileCounts {
                uploaded: 3,
                downloaded: 4,
                failed: 5,
            }),
        );
        sync.record(
            "Download missing attachments",
            Ok::<_, &str>(FileCounts {
                downloaded: 6,
                failed: 7,
                ..Default::default()
            }),
        );

        assert_eq!(
            sync.message_suffix(),
            ", files ↓10/↑4, 14 attachment file operations failed"
        );
    }

    #[test]
    fn reports_both_kinds_of_failure_with_zero_transfers() {
        let mut sync = AttachmentSync::default();

        sync.record(
            "Reconcile attachments",
            Ok::<_, &str>(FileCounts {
                failed: 1,
                ..Default::default()
            }),
        );
        assert_eq!(
            sync.message_suffix(),
            ", files ↓0/↑0, 1 attachment file operation failed"
        );
        sync.record(
            "Upload missing attachments",
            Err::<FileCounts, _>("query failed"),
        );
        sync.record(
            "Download missing attachments",
            Err::<FileCounts, _>("cannot list files"),
        );
        assert_eq!(sync.counts.failed, 1);
        assert_eq!(
            sync.phase_errors,
            [
                "Upload missing attachments: query failed",
                "Download missing attachments: cannot list files",
            ]
        );
        assert_eq!(
            sync.message_suffix(),
            ", files ↓0/↑0, 1 attachment file operation failed, 2 attachment sync steps failed"
        );
    }
}
