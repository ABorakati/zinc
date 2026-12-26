use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};

/// Connections that may fail in a row before the remaining files are left for the next sync.
const MAX_FAILED_CONNECTIONS: usize = 3;

/// Counts connections that failed in a row. Any answer, also an error status, starts again.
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

impl HttpBackend for ConnectionGuard<'_> {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let result = self.inner.send(req);
        if result.is_ok() {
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
        let lost: Vec<bool> = (0..6)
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
        assert_eq!(lost, [false, false, false, false, false, true]);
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
