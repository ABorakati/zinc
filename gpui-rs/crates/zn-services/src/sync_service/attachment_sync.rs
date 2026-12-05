use std::fmt::Display;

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
