use gpui::Context;
use serde_json::{json, Value};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::CoreResult;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::annotations::{
    delete_annotations, embedded_annotation_key, get_annotations, move_annotations, new_annotation_key,
    upsert_annotations,
};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::keys::generate_key;
use zn_db::db::view_state::{get_hidden_annotations, set_hidden_annotations};
#[cfg(not(target_arch = "wasm32"))]
use zn_search::search::fts::index_item;

use super::AppState;

/// The `meta` rows naming attachments whose annotations changed after search last read them.
/// A row outlives a killed Zinc, so the next index check can repair what was missed.
#[cfg(not(target_arch = "wasm32"))]
const STALE_PREFIX: &str = "search-stale-annotations:";

/// Index the attachment again if it is marked stale. The mark stays when another edit came in
/// meanwhile.
#[cfg(not(target_arch = "wasm32"))]
fn index_stale_attachment(db: &dyn SqlBackend, attachment_key: &str) -> CoreResult<()> {
    let name = SqlValue::Text(format!("{STALE_PREFIX}{attachment_key}"));
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        std::slice::from_ref(&name),
    )?;
    let Some(mark) = rows.first().and_then(|row| row.get_str("value")) else {
        return Ok(());
    };
    index_item(db, attachment_key)?;
    db.execute(
        "DELETE FROM meta WHERE name = ? AND value = ?",
        &[name, SqlValue::Text(mark.to_owned())],
    )?;
    Ok(())
}

/// Index every attachment still marked stale: part of each index check.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn index_stale_annotations(db: &dyn SqlBackend) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT name FROM meta WHERE name LIKE ?",
        &[SqlValue::Text(format!("{STALE_PREFIX}%"))],
    )?;
    for row in &rows {
        if let Some(key) = row
            .get_str("name")
            .and_then(|name| name.strip_prefix(STALE_PREFIX))
        {
            index_stale_attachment(db, key)?;
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
mod later {
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    use gpui::{App, AsyncApp, Context, EntityId, Global, WeakEntity};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    use super::{index_stale_attachment, AppState};

    /// How long annotation edits must pause before their attachment is indexed again.
    const REINDEX_DELAY: Duration = Duration::from_secs(1);

    struct Waiting {
        /// The number of the latest edit.
        change: u64,
        /// A background job is indexing that edit.
        started: bool,
    }

    /// Attachments edited in a reader and not yet indexed.
    #[derive(Default)]
    struct PendingAnnotationIndex {
        waiting: HashMap<String, Waiting>,
        changes: u64,
        /// The states that already index what is waiting when Zinc quits.
        quit_hooked: HashSet<EntityId>,
        runs: u64,
    }

    impl Global for PendingAnnotationIndex {}

    impl AppState {
        /// Index the attachment once its edits have paused.
        pub(super) fn index_annotations_later(
            &mut self,
            attachment_key: &str,
            cx: &mut Context<Self>,
        ) {
            let id = cx.entity_id();
            if cx
                .default_global::<PendingAnnotationIndex>()
                .quit_hooked
                .insert(id)
            {
                cx.on_app_quit(|state, cx| {
                    state.index_waiting_annotations(cx);
                    async {}
                })
                .detach();
            }
            let queue = cx.default_global::<PendingAnnotationIndex>();
            queue.changes += 1;
            let change = queue.changes;
            queue.waiting.insert(
                attachment_key.to_owned(),
                Waiting {
                    change,
                    started: false,
                },
            );
            let key = attachment_key.to_owned();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(REINDEX_DELAY).await;
                let _ = this.update(cx, |state, cx| {
                    state.start_annotation_index(key, Some(change), cx);
                });
            })
            .detach();
        }

        /// Index the attachment on the background executor if it is waiting and, when `change`
        /// is given, no later edit came in.
        pub(super) fn start_annotation_index(
            &mut self,
            key: String,
            change: Option<u64>,
            cx: &mut Context<Self>,
        ) {
            let queue = cx.default_global::<PendingAnnotationIndex>();
            let Some(waiting) = queue.waiting.get_mut(&key) else {
                return;
            };
            if waiting.started || change.is_some_and(|change| change != waiting.change) {
                return;
            }
            waiting.started = true;
            let started = waiting.change;
            queue.runs += 1;

            let db_path = self.db_path.clone();
            let db_guard = self.services.begin_db_self_write();
            let job_key = key.clone();
            let job = cx.background_executor().spawn(async move {
                let _db_guard = db_guard;
                let db = RusqliteBackend::open_existing(&db_path)?;
                index_stale_attachment(&db, &job_key)
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = job.await;
                let _ = this.update(cx, |state, cx| {
                    state.services.acknowledge_db_self_write();
                    match result {
                        Ok(()) => {
                            let queue = cx.default_global::<PendingAnnotationIndex>();
                            if queue.waiting.get(&key).is_some_and(|w| w.change == started) {
                                queue.waiting.remove(&key);
                            }
                        }
                        // The mark stays, for the next edit, quit or index check.
                        Err(error) => eprintln!("Could not update search for {key}: {error}"),
                    }
                });
            })
            .detach();
        }

        /// Index everything still waiting, here and now: Zinc is quitting.
        fn index_waiting_annotations(&mut self, cx: &mut Context<Self>) {
            let waiting =
                std::mem::take(&mut cx.default_global::<PendingAnnotationIndex>().waiting);
            for key in waiting.keys() {
                if let Err(error) = index_stale_attachment(&*self.db, key) {
                    eprintln!("Could not update search for {key}: {error}");
                }
            }
        }

        /// Test hook: how many background index jobs annotation edits have started.
        #[doc(hidden)]
        pub fn annotation_index_runs_for_test(cx: &App) -> u64 {
            cx.try_global::<PendingAnnotationIndex>()
                .map_or(0, |queue| queue.runs)
        }
    }
}

impl AppState {
    /// Read the Zotero-format annotations stored for an attachment.
    pub fn reader_annotations(&self, attachment_key: &str) -> Result<Vec<Value>, String> {
        get_annotations(&*self.db, attachment_key).map_err(|error| error.to_string())
    }

    /// The key for a new annotation.
    pub fn new_reader_annotation_key(&self) -> String {
        // If the library cannot be read, saving reports it; the key itself is still random.
        new_annotation_key(&*self.db).unwrap_or_else(|_| generate_key())
    }

    /// The library key of an annotation the attachment's PDF file carries under `file_id`
    /// (see [`embedded_annotation_key`]).
    pub fn embedded_reader_annotation_key(
        &self,
        attachment_key: &str,
        file_id: &str,
        made_up: bool,
    ) -> String {
        embedded_annotation_key(&*self.db, attachment_key, file_id, made_up)
            .unwrap_or_else(|_| file_id.to_owned())
    }

    /// Why the annotations of `attachment_key` may not be changed, `None` when they may. The
    /// attachment's own library decides, not the one on screen.
    pub fn reader_annotations_lock(&self, attachment_key: &str) -> Option<String> {
        self.is_library_readonly(self.owning_library(attachment_key))
            .then(|| self.read_only_message())
    }

    /// The ids of annotations removed from the attachment that its PDF file may still carry.
    pub fn hidden_reader_annotations(&self, attachment_key: &str) -> Vec<String> {
        // An unreadable list only shows a removed annotation again.
        get_hidden_annotations(&*self.db, attachment_key).unwrap_or_default()
    }

    /// Remember the removed annotations of an attachment. This is reading state on this
    /// computer, not a change to the library.
    pub fn set_hidden_reader_annotations(
        &mut self,
        attachment_key: &str,
        ids: &[String],
    ) -> Result<(), String> {
        set_hidden_annotations(&*self.db, attachment_key, ids)
            .map_err(|error| error.to_string())?;
        self.services.acknowledge_db_self_write();
        Ok(())
    }

    /// Save annotation changes for an attachment and bring search up to date at once.
    pub fn save_reader_annotations(
        &mut self,
        attachment_key: &str,
        upserts: &[Value],
        deletes: &[String],
    ) -> Result<(), String> {
        self.save_and_index_annotations(attachment_key, upserts, deletes, false)
    }

    fn save_and_index_annotations(
        &mut self,
        attachment_key: &str,
        upserts: &[Value],
        deletes: &[String],
        pages_moved: bool,
    ) -> Result<(), String> {
        if upserts.is_empty() && deletes.is_empty() {
            return Ok(());
        }
        self.write_reader_annotations(attachment_key, upserts, deletes, pages_moved)?;
        self.reindex_item(attachment_key);
        self.services.acknowledge_db_self_write();
        Ok(())
    }

    /// The reader's save: the rows are written at once, search follows when the edits pause.
    /// `pages_moved`: pages were removed or renumbered, which moves the PDF's own annotations too.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub fn autosave_reader_annotations(
        &mut self,
        attachment_key: &str,
        upserts: &[Value],
        deletes: &[String],
        pages_moved: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // An in-memory library has no second connection to index with.
        #[cfg(not(target_arch = "wasm32"))]
        if !(upserts.is_empty() && deletes.is_empty())
            && !self.db_path.is_empty()
            && self.db_path != ":memory:"
        {
            // Marked first: a kill between the two writes must not lose the repair.
            self.db
                .execute(
                    "INSERT OR REPLACE INTO meta(name, value) VALUES(?, ?)",
                    &[
                        SqlValue::Text(format!("{STALE_PREFIX}{attachment_key}")),
                        SqlValue::Text(generate_key()),
                    ],
                )
                .map_err(|error| error.to_string())?;
            self.write_reader_annotations(attachment_key, upserts, deletes, pages_moved)?;
            self.services.acknowledge_db_self_write();
            self.index_annotations_later(attachment_key, cx);
            return Ok(());
        }
        self.save_and_index_annotations(attachment_key, upserts, deletes, pages_moved)
    }

    /// Index the attachment now if edits are still waiting, as when its reader closes.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub fn index_reader_annotations_now(&mut self, attachment_key: &str, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.start_annotation_index(attachment_key.to_owned(), None, cx);
    }

    /// Write the rows, unless the attachment's library is read-only.
    fn write_reader_annotations(
        &mut self,
        attachment_key: &str,
        upserts: &[Value],
        deletes: &[String],
        pages_moved: bool,
    ) -> Result<(), String> {
        if self.reader_annotations_lock(attachment_key).is_some() {
            return Err(self.read_only_save_error());
        }
        if pages_moved {
            return move_annotations(&*self.db, attachment_key, upserts, deletes)
                .map_err(|error| error.to_string());
        }
        if !upserts.is_empty() {
            upsert_annotations(&*self.db, attachment_key, upserts)
                .map_err(|error| error.to_string())?;
        }
        if !deletes.is_empty() {
            delete_annotations(&*self.db, attachment_key, deletes)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Create one Zotero-compatible child note from the supplied annotation HTML.
    pub fn create_reader_annotation_note(
        &mut self,
        parent_item_key: &str,
        note_html: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // The note goes beside its parent, so the parent's library decides.
        let library_id = self.owning_library(parent_item_key);
        if self.is_library_readonly(library_id) {
            return Err(self.read_only_message());
        }
        let data = json!({
            "itemType": "note",
            "parentItem": parent_item_key,
            "note": note_html,
        });
        let Some(data) = data.as_object() else {
            return Err("Could not build the note.".to_owned());
        };
        create_item(
            &*self.db,
            data,
            Some(library_id),
            CreateItemOptions::default(),
        )
        .map_err(|error| error.to_string())?;
        self.reindex_item(parent_item_key);
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(zn_i18n::MsgId::ReaderAddNoteFromAnnotations, std::slice::from_ref(&parent_item_key.to_owned()));
        self.reload_items_sync();
        self.load_selected_detail_sync();
        cx.notify();
        Ok(())
    }
}
