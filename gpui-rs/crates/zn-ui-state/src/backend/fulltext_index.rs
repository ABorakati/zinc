//! Attachment extraction and search-index maintenance.

use gpui::Context;
use zn_search::extract::limits::{self, IndexingLimits};
use zn_search::search::fts::rebuild_search_index;

use super::AppState;
use crate::types::ToastKind;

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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui::{AsyncApp, WeakEntity};
    use zn_base::error::{CoreError, CoreResult};
    use zn_base::traits::SqlBackend;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_search::extract::service::{ExtractErrorCode, ExtractOptions, extract_fulltext};

    use super::*;

    static INDEX_WRITES: Mutex<()> = Mutex::new(());

    struct ResetFlagGuard(Arc<AtomicBool>);

    impl Drop for ResetFlagGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    #[derive(Default)]
    pub(in crate::backend) struct IndexProgress {
        processed: AtomicUsize,
        total: AtomicUsize,
    }

    #[derive(Default)]
    struct IndexReport {
        indexed: usize,
        without_file: usize,
        locked: usize,
        failed: usize,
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
        if rebuild {
            let _lock = INDEX_WRITES.lock().unwrap_or_else(|error| error.into_inner());
            rebuild_search_index(db)?;
        }
        Ok(report)
    }

    impl AppState {
        pub fn fulltext_index_status(&self) -> Option<String> {
            let progress = self.fulltext_index_progress.as_ref()?;
            let total = progress.total.load(Ordering::Relaxed);
            let processed = progress.processed.load(Ordering::Relaxed);
            if total == 0 {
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
            if !keys.is_empty() {
                self.queue_file_index(Some(keys), None, cx);
            }
        }

        pub(in crate::backend) fn queue_missing_file_index(&self, cx: &mut Context<Self>) {
            if self.db_path.is_empty() || self.db_path == ":memory:" {
                return;
            }
            if self.fulltext_index_progress.is_some() {
                return;
            }
            if self
                .fulltext_missing_scan_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
            let guard = ResetFlagGuard(Arc::clone(&self.fulltext_missing_scan_in_flight));
            self.queue_file_index(None, Some(guard), cx);
        }

        fn queue_file_index(
            &self,
            keys: Option<Vec<String>>,
            in_flight_guard: Option<ResetFlagGuard>,
            cx: &mut Context<Self>,
        ) {
            if self.db_path.is_empty() || self.db_path == ":memory:" {
                return;
            }
            let db_path = self.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _in_flight_guard = in_flight_guard;
                let _db_guard = db_guard;
                let db = RusqliteBackend::open_existing(&db_path)?;
                if let Some(keys) = keys {
                    for key in keys {
                        index_attachment(&db, &db_path, &key);
                    }
                } else {
                    scan_files(&db, &db_path, false, &IndexProgress::default())?;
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

        pub(in crate::backend) fn start_index_maintenance(
            &mut self,
            rebuild: bool,
            cx: &mut Context<Self>,
        ) {
            if self.fulltext_index_progress.is_some() {
                self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexAlreadyUpdating).to_string(), self.fulltext_index_status(), ToastKind::Info, cx);
                return;
            }
            let progress = Arc::new(IndexProgress::default());
            self.fulltext_index_progress = Some(progress.clone());
            let displayed_progress = progress.clone();
            let db_path = self.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                let db = RusqliteBackend::open_existing(&db_path)?;
                let report = scan_files(&db, &db_path, rebuild, &progress)?;
                drop(db);
                Ok::<_, CoreError>(report)
            });
            let title = if rebuild { "Rebuilding search index" } else { "Indexing missing files" };
            let toast = self.upsert_toast(
                None,
                title,
                Some("You can keep using the library while files are checked.".into()),
                ToastKind::Info,
                cx,
            );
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
                                state.upsert_toast(Some(toast), title, Some(status), ToastKind::Info, cx);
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
                    state.dismiss_notification(toast, cx);
                    match result {
                        Ok(report) => state.toast(
                            if rebuild { zn_i18n::t(zn_i18n::MsgId::ToastSearchIndexRebuilt).to_string() } else { zn_i18n::t(zn_i18n::MsgId::ToastFinishedIndexingMissing).to_string() },
                            Some(report.summary()),
                            if report.failed == 0 && report.locked == 0 { ToastKind::Success } else { ToastKind::Info },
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
}

#[cfg(target_arch = "wasm32")]
impl AppState {
    pub fn fulltext_index_status(&self) -> Option<String> {
        None
    }
}
