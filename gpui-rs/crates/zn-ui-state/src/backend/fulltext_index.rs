//! Attachment extraction and search-index maintenance.

use gpui::Context;
use zn_search::extract::limits::{self, IndexingLimits};
use zn_search::search::fts::rebuild_search_index;

use super::AppState;
use crate::types::{ToastAction, ToastKind};

impl AppState {
    pub(in crate::backend) fn reindex_item(&self, key: &str) {
        if let Err(error) = zn_search::search::fts::index_item(&*self.db, key) {
            eprintln!("Could not update search for {key}: {error}");
        }
    }

    pub(super) fn reindex_items(&self, keys: &[String]) {
        let keys: Vec<_> = keys.iter().map(String::as_str).collect();
        if let Err(error) = zn_search::search::fts::index_items(&*self.db, &keys) {
            eprintln!("Could not update search: {error}");
        }
    }

    pub fn fulltext_index_limits(&self) -> (usize, usize) {
        let limits = limits::read(&*self.db).unwrap_or_default();
        (limits.pdf_pages, limits.characters)
    }

    pub fn set_fulltext_index_limits(
        &mut self,
        pdf_pages: usize,
        characters: usize,
        cx: &mut Context<Self>,
    ) {
        let limits = IndexingLimits { pdf_pages, characters };
        match limits::write(&*self.db, limits) {
            Ok(()) => {
                self.services.acknowledge_db_self_write();
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastSavedIndexingLimits).to_string(),
                    Some(zn_i18n::t(zn_i18n::MsgId::ToastRebuildIndexApplyLimits).to_string().into()),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(error) => self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSaveIndexingLimitsErr).to_string(),
                Some(error.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    pub(super) fn maintain_search_index(&mut self, rebuild: bool, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.db_path.is_empty() && self.db_path != ":memory:" {
            self.start_index_maintenance(rebuild, cx);
            return;
        }

        if rebuild {
            match rebuild_search_index(&*self.db) {
                Ok(()) => {
                    self.reload_items_sync();
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexRebuilt).to_string(), None, ToastKind::Success, cx);
                }
                Err(error) => self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastRebuildSearchIndexErr).to_string(),
                    Some(error.to_string()),
                    ToastKind::Error,
                    cx,
                ),
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{IndexProgress, index_attachment};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui::{AsyncApp, WeakEntity};
    use zn_base::error::{CoreError, CoreResult};
    use zn_base::traits::SqlBackend;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_search::extract::service::{ExtractErrorCode, ExtractOptions, extract_fulltext};

    use super::*;

    static INDEX_WRITES: Mutex<()> = Mutex::new(());

    #[derive(Default)]
    pub(in crate::backend) struct IndexProgress {
        processed: AtomicUsize,
        total: AtomicUsize,
        stop: AtomicBool,
        message: AtomicU64,
    }

    impl IndexProgress {
        fn stopped(&self) -> bool {
            self.stop.load(Ordering::Relaxed)
        }

        /// Whether the files are not all read yet, so that a stop leaves some of them out.
        fn can_stop(&self) -> bool {
            let total = self.total.load(Ordering::Relaxed);
            !self.stopped() && (total == 0 || self.processed.load(Ordering::Relaxed) < total)
        }
    }

    #[derive(Default)]
    struct IndexReport {
        indexed: usize,
        without_file: usize,
        locked: usize,
        failed: usize,
        stopped: bool,
    }

    impl IndexReport {
        fn summary(&self) -> String {
            zn_i18n::tf(
                zn_i18n::MsgId::StateFulltextIndexSummary,
                &[
                    ("indexed", zn_i18n::Arg::Int(self.indexed as i64)),
                    ("unavailable", zn_i18n::Arg::Int(self.without_file as i64)),
                    ("locked", zn_i18n::Arg::Int(self.locked as i64)),
                    ("failed", zn_i18n::Arg::Int(self.failed as i64)),
                ],
            )
        }
    }

    pub(in crate::backend) fn index_attachment(db: &dyn SqlBackend, db_path: &str, key: &str) {
        let _lock = INDEX_WRITES.lock().unwrap_or_else(|error| error.into_inner());
        if let Err(error) = extract_fulltext(db, Some(db_path), key, ExtractOptions::default()) {
            eprintln!("Could not index attachment {key}: {error}");
        }
    }

    fn scan_files(
        db: &dyn SqlBackend,
        db_path: &str,
        rebuild: bool,
        progress: &IndexProgress,
    ) -> CoreResult<IndexReport> {
        use zn_search::extract::service::ExtractSkip;

        {
            // Annotation edits a killed Zinc never got to index.
            let _lock = INDEX_WRITES.lock().unwrap_or_else(|error| error.into_inner());
            crate::backend::reader_annotations::index_stale_annotations(db)?;
        }
        let rows = db.query_rows(
            "SELECT a.item_key FROM attachments a JOIN items i ON i.key = a.item_key
             WHERE a.path IS NOT NULL AND a.path <> '' AND i.deleted = 0
               AND (? OR NOT EXISTS (SELECT 1 FROM fulltext f WHERE f.attachment_key = a.item_key))
             ORDER BY a.item_key",
            &[zn_base::traits::SqlValue::Integer(rebuild as i64)],
        )?;
        progress.total.store(rows.len(), Ordering::Relaxed);
        let mut report = IndexReport::default();
        for row in rows {
            if progress.stopped() {
                break;
            }
            let key = row.get_str("item_key").ok_or_else(|| CoreError::Sql("Missing attachment key".into()))?;
            let _lock = INDEX_WRITES.lock().unwrap_or_else(|error| error.into_inner());
            match extract_fulltext(db, Some(db_path), key, ExtractOptions { force: rebuild }) {
                Ok(result) => match result.skipped {
                    None => report.indexed += 1,
                    Some(ExtractSkip::NoFile) => report.without_file += 1,
                    _ => {}
                },
                Err(error) if error.code == ExtractErrorCode::Encrypted => report.locked += 1,
                Err(error) => {
                    eprintln!("Could not index attachment {key}: {error}");
                    report.failed += 1;
                }
            }
            progress.processed.fetch_add(1, Ordering::Relaxed);
        }
        // Also when the stop came during the last file.
        report.stopped = progress.stopped();
        if rebuild && !report.stopped {
            let _lock = INDEX_WRITES.lock().unwrap_or_else(|error| error.into_inner());
            rebuild_search_index(db)?;
        }
        Ok(report)
    }

    impl AppState {
        /// How much of the search index is done, in percent, while it is updated.
        pub fn fulltext_index_percent(&self) -> Option<usize> {
            let progress = self.fulltext_index_progress.as_ref()?;
            let total = progress.total.load(Ordering::Relaxed).max(1);
            Some(progress.processed.load(Ordering::Relaxed) * 100 / total)
        }

        pub fn can_stop_search_index(&self) -> bool {
            self.fulltext_index_progress.as_ref().is_some_and(|progress| progress.can_stop())
        }

        /// Stop after the file that is being read. What is indexed until then stays, and so does the old text of the others.
        /// Until Zinc is closed, the missing files are then read only when the user asks for it.
        pub fn stop_search_index(&mut self, cx: &mut Context<Self>) {
            if let Some(progress) = &self.fulltext_index_progress {
                progress.stop.store(true, Ordering::Relaxed);
                self.search_index_stopped = true;
                cx.notify();
            }
        }

        pub(in crate::backend) fn is_search_index_message(&self, toast: u64) -> bool {
            self.fulltext_index_progress.as_ref().is_some_and(|progress| progress.message.load(Ordering::Relaxed) == toast)
        }

        /// Show the progress in its message, until the user closes the message.
        fn show_index_progress(&mut self, toast: u64, title: &str, status: String, cx: &mut Context<Self>) {
            if self.notifications.iter().any(|entry| entry.id == toast) {
                self.upsert_toast(Some(toast), title, Some(status), ToastKind::Info, cx);
                let action = self.can_stop_search_index().then_some(ToastAction::StopSearchIndex);
                if let Some(toast) = self.toasts.iter_mut().find(|shown| shown.id == toast) {
                    toast.action = action;
                }
            }
            cx.notify();
        }

        pub fn fulltext_index_status(&self) -> Option<String> {
            let progress = self.fulltext_index_progress.as_ref()?;
            let total = progress.total.load(Ordering::Relaxed);
            let processed = progress.processed.load(Ordering::Relaxed);
            if progress.stopped() {
                Some(zn_i18n::t(zn_i18n::MsgId::ChatStatusStopping).to_string())
            } else if total == 0 {
                Some("Preparing the search index…".into())
            } else if processed >= total {
                Some("Finishing the search index…".into())
            } else {
                Some(format!("Checking files {processed} of {total}…"))
            }
        }

        pub(in crate::backend) fn queue_attachment_index(
            &self,
            keys: Vec<String>,
            cx: &mut Context<Self>,
        ) {
            if keys.is_empty() || self.db_path.is_empty() || self.db_path == ":memory:" {
                return;
            }
            let db_path = self.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                let db = RusqliteBackend::open_existing(&db_path)?;
                for key in keys {
                    index_attachment(&db, &db_path, &key);
                }
                drop(db);
                Ok::<_, CoreError>(())
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                if job.await.is_ok() {
                    let _ = this.update(cx, |state, cx| {
                        state.services.acknowledge_db_self_write();
                        state.reload_all_async(cx);
                    });
                }
            }).detach();
        }

        /// After a restore from a backup without cache data, reads the text of the files again. When
        /// Zinc is closed meanwhile, the next start goes on.
        pub fn read_files_after_restore(&mut self, cx: &mut Context<Self>) {
            match zn_db::library_backup::has_files_to_read(&*self.db) {
                Ok(true) => self.start_index_maintenance(false, cx),
                Ok(false) => {}
                Err(e) => eprintln!("Could not find out whether files have to be read again: {e}"),
            }
        }

        /// Read the files that came with an import or from another program. It has no message, but the status bar and
        /// Settings > Files show it, and it can be stopped there.
        pub(in crate::backend) fn queue_missing_file_index(&mut self, cx: &mut Context<Self>) {
            if self.search_index_stopped || self.fulltext_index_progress.is_some() || self.db_path.is_empty() || self.db_path == ":memory:" {
                return;
            }
            self.run_index_job(false, None, cx);
        }

        pub(in crate::backend) fn start_index_maintenance(
            &mut self,
            rebuild: bool,
            cx: &mut Context<Self>,
        ) {
            if self.fulltext_index_progress.is_some() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexAlreadyUpdating).to_string(), self.fulltext_index_status(), ToastKind::Info, cx);
                return;
            }
            self.search_index_stopped = false;
            let title = if rebuild { "Rebuilding search index" } else { "Indexing missing files" };
            let toast = self.upsert_toast(
                None,
                title,
                Some("You can keep using the library while files are checked.".into()),
                ToastKind::Info,
                cx,
            );
            if let Some(shown) = self.toasts.iter_mut().find(|shown| shown.id == toast) {
                shown.action = Some(ToastAction::StopSearchIndex);
            }
            self.run_index_job(rebuild, Some((toast, title)), cx);
        }

        /// `message`: the message that shows the progress, and its title.
        fn run_index_job(&mut self, rebuild: bool, message: Option<(u64, &'static str)>, cx: &mut Context<Self>) {
            let progress = Arc::new(IndexProgress::default());
            if let Some((toast, _)) = message {
                progress.message.store(toast, Ordering::Relaxed);
            }
            self.fulltext_index_progress = Some(progress.clone());
            let displayed_progress = progress.clone();
            let db_path = self.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                let db = RusqliteBackend::open_existing(&db_path)?;
                let report = scan_files(&db, &db_path, rebuild, &progress)?;
                if !report.stopped {
                    zn_db::library_backup::files_are_read(&db)?;
                }
                drop(db);
                Ok::<_, CoreError>(report)
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut last_status = None;
                loop {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    if !this.update(cx, |state, cx| {
                        zn_ui_theme::hot_call(|| {
                            if !state.fulltext_index_progress.as_ref()
                                .is_some_and(|active| Arc::ptr_eq(active, &displayed_progress))
                            {
                                return false;
                            }
                            let Some(status) = state.fulltext_index_status() else {
                                return false;
                            };
                            if last_status.as_ref() != Some(&status) {
                                last_status = Some(status.clone());
                                match message {
                                    Some((toast, title)) => state.show_index_progress(toast, title, status, cx),
                                    None => cx.notify(),
                                }
                            }
                            true
                        })
                    }).unwrap_or(false) {
                        break;
                    }
                }
            }).detach();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let _ = this.update(cx, |state, cx| {
                    state.fulltext_index_progress = None;
                    state.services.acknowledge_db_self_write();
                    state.reload_all_async(cx);
                    if let Some((toast, _)) = message {
                        state.dismiss_notification(toast, cx);
                    }
                    match result {
                        Ok(report) if message.is_none() && !report.stopped => {}
                        Err(error) if message.is_none() => eprintln!("Could not index missing files: {error}"),
                        Ok(report) => state.toast(
                            if report.stopped { zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexStopped).to_string() } else if rebuild { zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexRebuilt).to_string() } else { zn_i18n::t(zn_i18n::MsgId::ToastFinishedIndexingMissing).to_string() },
                            Some(report.summary()),
                            if report.failed == 0 && report.locked == 0 && !report.stopped { ToastKind::Success } else { ToastKind::Info },
                            cx,
                        ),
                        Err(error) => state.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastUpdateSearchIndexErr).to_string(),
                            Some(error.to_string()),
                            ToastKind::Error,
                            cx,
                        ),
                    };
                });
            }).detach();
        }
    }

    #[cfg(test)]
    mod tests {
        use gpui::AppContext as _;

        use super::*;

        #[gpui::test]
        fn files_of_an_import_are_read_visibly_and_not_after_a_stop(cx: &mut gpui::TestAppContext) {
            let fixture = zn_test_fixtures::TempLibraryFixture::empty("import-index").unwrap();
            let path = fixture.db_path_str().unwrap().to_owned();
            let state = cx.update(|cx| cx.new(|_| AppState::open(Some(path), false).unwrap()));
            state.update(cx, |st, cx| {
                st.queue_missing_file_index(cx);
                assert!(st.can_stop_search_index() && st.fulltext_index_status().is_some());
            });
            cx.run_until_parked();
            state.update(cx, |st, cx| {
                assert!(st.fulltext_index_progress.is_none() && st.toasts.is_empty(), "it ends without a message");
                st.queue_missing_file_index(cx);
                st.stop_search_index(cx);
            });
            cx.run_until_parked();
            state.update(cx, |st, cx| {
                st.queue_missing_file_index(cx);
                assert!(st.fulltext_index_progress.is_none(), "the user stopped it");
                st.start_index_maintenance(true, cx);
                assert!(st.toasts.iter().any(|shown| shown.action == Some(ToastAction::StopSearchIndex)), "at once");
                // No file is left to read: a stop still counts.
                st.stop_search_index(cx);
            });
            cx.run_until_parked();
            state.update(cx, |st, cx| {
                let shown: Vec<_> = st.toasts.iter().map(|shown| shown.title.to_string()).collect();
                assert!(shown.contains(&zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexStopped).to_string()), "{shown:?}");
                assert!(!shown.contains(&zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexRebuilt).to_string()));
                st.start_index_maintenance(false, cx);
            });
            cx.run_until_parked();
            state.update(cx, |st, cx| {
                st.queue_missing_file_index(cx);
                assert!(st.fulltext_index_progress.is_some(), "the user started it again");
            });
            cx.run_until_parked();
        }

        #[gpui::test]
        fn a_closed_message_stays_closed_while_the_index_goes_on(cx: &mut gpui::TestAppContext) {
            let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
            state.update(cx, |st, cx| {
                let progress = Arc::new(IndexProgress::default());
                st.fulltext_index_progress = Some(progress.clone());
                let toast = st.upsert_toast(None, "Indexing", None, ToastKind::Info, cx);
                progress.message.store(toast, Ordering::Relaxed);
                assert!(st.can_stop_search_index(), "also before the files are counted");

                progress.total.store(4, Ordering::Relaxed);
                progress.processed.store(1, Ordering::Relaxed);
                assert_eq!(st.fulltext_index_percent(), Some(25));
                st.show_index_progress(toast, "Indexing", "1 of 4".into(), cx);
                let shown = st.toasts.iter().find(|shown| shown.id == toast).expect("the message");
                assert_eq!((shown.description.as_deref(), &shown.action), (Some("1 of 4"), &Some(ToastAction::StopSearchIndex)));

                // It hides by itself when one file takes long, and comes back with the next one.
                st.toasts.clear();
                st.show_index_progress(toast, "Indexing", "2 of 4".into(), cx);
                assert_eq!(st.toasts.len(), 1);

                st.dismiss_toast(toast, cx);
                st.show_index_progress(toast, "Indexing", "3 of 4".into(), cx);
                assert!(st.toasts.is_empty() && !st.notifications.iter().any(|entry| entry.id == toast));
                assert!(st.can_stop_search_index(), "the index goes on");

                st.stop_search_index(cx);
                assert!(!st.can_stop_search_index());
                assert_eq!(st.fulltext_index_status().as_deref(), Some("Stopping…"));
            });
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl AppState {
    pub fn fulltext_index_status(&self) -> Option<String> {
        None
    }

    pub fn fulltext_index_percent(&self) -> Option<usize> {
        None
    }

    pub fn can_stop_search_index(&self) -> bool {
        false
    }

    pub fn stop_search_index(&mut self, _: &mut Context<Self>) {}

    pub(super) fn is_search_index_message(&self, _: u64) -> bool {
        false
    }
}
