use gpui::Context;
use serde_json::{json, Value};
use zn_db::db::annotations::{delete_annotations, get_annotations, upsert_annotations};
use zn_db::db::items::{create_item, CreateItemOptions};

use super::AppState;

impl AppState {
    /// Read the Zotero-format annotations stored for an attachment.
    pub fn reader_annotations(&self, attachment_key: &str) -> Result<Vec<Value>, String> {
        get_annotations(&*self.db, attachment_key).map_err(|error| error.to_string())
    }

    /// Save annotation changes for an attachment. The database enforces library writability.
    pub fn save_reader_annotations(
        &mut self,
        attachment_key: &str,
        upserts: &[Value],
        deletes: &[String],
    ) -> Result<(), String> {
        if !upserts.is_empty() {
            upsert_annotations(&*self.db, attachment_key, upserts)
                .map_err(|error| error.to_string())?;
        }
        if !deletes.is_empty() {
            delete_annotations(&*self.db, attachment_key, deletes)
                .map_err(|error| error.to_string())?;
        }
        if !upserts.is_empty() || !deletes.is_empty() {
            self.reindex_item(attachment_key);
            self.services.acknowledge_db_self_write();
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
        if !self.guard_writable(cx) {
            return Err("This library is read-only.".to_owned());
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
            Some(self.library_id),
            CreateItemOptions::default(),
        )
        .map_err(|error| error.to_string())?;
        self.reindex_item(parent_item_key);
        self.services.acknowledge_db_self_write();
        self.reload_items_sync();
        self.load_selected_detail_sync();
        Ok(())
    }
}
