//! Persistence for the reader's Zotero-format annotations.
//!
//! Only what the user created or changed is written. Library rows and the annotations embedded
//! in the PDF are the baseline: an annotation that still looks the way it was loaded is left
//! alone, and an embedded one reaches the library only once the user changes it. A removed one
//! is remembered by id, so the file's copy does not bring it back.
//!
//! Changes are written as they are made, so the library and the undo history always agree.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use gpui::{App, Entity};
use serde_json::{Value, json};
use zn_base::annotation::is_pdf_mark;
use zn_ui_state::AppState;

use crate::annotation_model::{self, PageSpace};
use crate::ink_and_area::writable_annotation_type;
use crate::pdf_engine::ReaderAnnotation;

#[derive(Default)]
struct StoreState {
    /// How each page's stored coordinates map to the page as shown.
    pages: Vec<PageSpace>,
    /// Printed page labels from the PDF's `/PageLabels`, indexed by raw page.
    page_labels: Vec<Option<String>>,
    /// The library's rows.
    stored: HashMap<String, Value>,
    /// Stored rows the reader could not turn into an annotation (a newer schema, a bad page
    /// index). The reader never shows them, so no edit made in the reader may delete them.
    undisplayed: HashSet<String>,
    /// What the reader showed for an id when it was loaded or last saved. An annotation equal
    /// to this is unchanged.
    shown: HashMap<String, ReaderAnnotation>,
    /// The annotations the PDF file itself carries, as library rows. Read-only.
    embedded: HashMap<String, Value>,
    /// Library id to the file's own id, for the embedded annotations where the two differ.
    file_ids: HashMap<String, String>,
    /// Ids the user removed (the library's and the file's), kept while the file may hold them.
    hidden: HashSet<String>,
    hidden_changed: bool,
    pending_upserts: HashMap<String, (Value, ReaderAnnotation)>,
    pending_deletes: HashSet<String>,
    /// Pages were removed or renumbered since the last save, and the annotations move with them.
    pages_moved: bool,
}

/// One write to the library: what to save and delete, and the hidden ids when they changed.
struct SavePlan {
    upserts: Vec<Value>,
    deletes: Vec<String>,
    hidden: Option<Vec<String>>,
    pages_moved: bool,
}

/// Keep reading order after annotations were added to the list.
fn sort_by_page(annotations: &mut [ReaderAnnotation]) {
    annotations.sort_by_key(|annotation| annotation.page_index);
}

impl StoreState {
    fn load(
        &mut self,
        pdf_annotations: &[ReaderAnnotation],
        stored_annotations: &[Value],
        hidden: Vec<String>,
        pages: Vec<PageSpace>,
    ) -> Vec<ReaderAnnotation> {
        *self = Self {
            pages,
            hidden: hidden.into_iter().collect(),
            ..Self::default()
        };
        for row in stored_annotations {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                self.stored.insert(id.to_owned(), row.clone());
            }
        }

        let mut annotations = pdf_annotations.to_vec();
        let mut indexes: HashMap<String, usize> = annotations
            .iter()
            .enumerate()
            .map(|(index, annotation)| (annotation.id.clone(), index))
            .collect();
        let mut unreadable = Vec::new();
        for row in stored_annotations {
            let Some(annotation) = annotation_model::from_storage(row, &self.pages) else {
                if let Some(id) = row.get("id").and_then(Value::as_str) {
                    unreadable.push(id.to_owned());
                }
                continue;
            };
            if let Some(index) = indexes.get(&annotation.id).copied() {
                annotations[index] = annotation;
            } else {
                indexes.insert(annotation.id.clone(), annotations.len());
                annotations.push(annotation);
            }
        }
        // A row whose id the reader shows anyway (from the PDF) is an ordinary annotation.
        self.undisplayed = unreadable
            .into_iter()
            .filter(|id| !indexes.contains_key(id))
            .collect();
        self.shown = annotations
            .iter()
            .map(|annotation| (annotation.id.clone(), annotation.clone()))
            .collect();
        annotations
    }

    /// Remember that `id` was removed, under the file's name for it too.
    fn hide(&mut self, id: &str) {
        let file_id = self.file_ids.get(id).cloned();
        for name in std::iter::once(id.to_owned()).chain(file_id) {
            self.hidden_changed |= self.hidden.insert(name);
        }
    }

    fn unhide(&mut self, id: &str) {
        self.hidden_changed |= self.hidden.remove(id);
        if let Some(file_id) = self.file_ids.get(id) {
            self.hidden_changed |= self.hidden.remove(file_id);
        }
    }

    /// Add the PDF's own annotations to the ones on screen. Unsaved changes stay as they are,
    /// removed ones stay away, and the library's version of an annotation wins over the file's.
    /// `rows` must be everything the file holds: hidden ids it no longer has are forgotten.
    fn merge_embedded(
        &mut self,
        rows: Vec<Value>,
        library_id: impl Fn(&str) -> String,
        annotations: &mut Vec<ReaderAnnotation>,
    ) {
        let mut present: HashSet<String> = annotations.iter().map(|a| a.id.clone()).collect();
        let mut in_file = HashSet::new();
        let mut added = false;
        for mut row in rows {
            let Some(file_id) = row.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            let id = library_id(&file_id);
            in_file.insert(file_id.clone());
            in_file.insert(id.clone());
            row["id"] = json!(id);
            let Some(annotation) = annotation_model::from_storage(&row, &self.pages) else {
                continue;
            };
            let removed = self.hidden.contains(&id) || self.hidden.contains(&file_id);
            if id != file_id {
                self.file_ids.insert(id.clone(), file_id);
            }
            self.embedded.insert(id.clone(), row);
            self.undisplayed.remove(&id);
            if present.contains(&id) {
                self.unhide(&id);
            } else if removed {
                self.hide(&id);
            } else {
                present.insert(id.clone());
                self.shown.insert(id, annotation.clone());
                annotations.push(annotation);
                added = true;
            }
        }
        let before = self.hidden.len();
        self.hidden.retain(|id| in_file.contains(id));
        self.hidden_changed |= self.hidden.len() != before;
        if added {
            sort_by_page(annotations);
        }
    }

    /// Take over what changed in the library behind the reader (undo and redo). Rows that did
    /// not change keep their unsaved edits. Returns whether the hidden ids still need writing.
    fn refresh(&mut self, rows: &[Value], annotations: &mut Vec<ReaderAnnotation>) -> bool {
        let rows: HashMap<&str, &Value> = rows
            .iter()
            .filter_map(|row| Some((row.get("id")?.as_str()?, row)))
            .collect();
        let gone: Vec<String> = self
            .stored
            .keys()
            .filter(|id| !rows.contains_key(id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            self.stored.remove(&id);
            self.shown.remove(&id);
            self.pending_upserts.remove(&id);
            self.pending_deletes.remove(&id);
            // A row the reader never showed was not removed by the user.
            if !self.undisplayed.remove(&id) {
                annotations.retain(|annotation| annotation.id != id);
                self.hide(&id);
            }
        }
        let mut added = false;
        for (id, row) in rows {
            if self.stored.get(id) == Some(row) {
                continue;
            }
            self.stored.insert(id.to_owned(), row.clone());
            self.pending_upserts.remove(id);
            self.pending_deletes.remove(id);
            self.unhide(id);
            let index = annotations.iter().position(|annotation| annotation.id == id);
            let Some(annotation) = annotation_model::from_storage(row, &self.pages) else {
                self.undisplayed.insert(id.to_owned());
                self.shown.remove(id);
                if let Some(index) = index {
                    annotations.remove(index);
                }
                continue;
            };
            self.shown.insert(id.to_owned(), annotation.clone());
            match index {
                Some(index) => annotations[index] = annotation,
                None => {
                    annotations.push(annotation);
                    added = true;
                }
            }
        }
        if added {
            sort_by_page(annotations);
        }
        self.hidden_changed
    }

    /// The row the library should hold for `annotation`.
    fn row_for(&self, annotation: &ReaderAnnotation) -> Value {
        let id = &annotation.id;
        let old = self
            .pending_upserts
            .get(id)
            .map(|(row, _)| row)
            .or_else(|| self.stored.get(id))
            .or_else(|| self.embedded.get(id));
        annotation_model::to_storage_with_labels(annotation, old, &self.pages, &self.page_labels)
    }

    /// Diff the annotations on screen against the baseline and the unsaved changes, and return
    /// what is left to write.
    fn reconcile(&mut self, annotations: &[ReaderAnnotation]) -> Option<SavePlan> {
        let current_ids: HashSet<&str> = annotations
            .iter()
            .map(|annotation| annotation.id.as_str())
            .collect();
        for annotation in annotations {
            let id = &annotation.id;
            self.pending_deletes.remove(id);
            self.unhide(id);
            if self.shown.get(id) == Some(annotation) {
                self.pending_upserts.remove(id);
                continue;
            }
            let row = self.row_for(annotation);
            if self.stored.get(id) == Some(&row) {
                self.pending_upserts.remove(id);
            } else {
                self.pending_upserts
                    .insert(id.clone(), (row, annotation.clone()));
            }
        }
        // Only annotations the reader showed can have been removed by the user.
        let removed: Vec<String> = self
            .shown
            .keys()
            .chain(self.stored.keys())
            .chain(self.pending_upserts.keys())
            .filter(|id| !current_ids.contains(id.as_str()) && !self.undisplayed.contains(*id))
            .cloned()
            .collect();
        for id in removed {
            self.pending_upserts.remove(&id);
            if self.stored.contains_key(&id) {
                self.pending_deletes.insert(id.clone());
            }
            self.hide(&id);
        }
        self.plan()
    }

    /// The changes not yet written, if there are any.
    fn plan(&self) -> Option<SavePlan> {
        if self.pending_upserts.is_empty()
            && self.pending_deletes.is_empty()
            && !self.hidden_changed
        {
            return None;
        }
        Some(SavePlan {
            upserts: self
                .pending_upserts
                .values()
                .map(|(row, _)| row.clone())
                .collect(),
            deletes: self.pending_deletes.iter().cloned().collect(),
            hidden: self
                .hidden_changed
                .then(|| self.hidden.iter().cloned().collect()),
            pages_moved: self.pages_moved,
        })
    }

    /// Record a successful write as the new baseline.
    fn commit(&mut self, plan: &SavePlan) {
        for row in &plan.upserts {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                self.stored.insert(id.to_owned(), row.clone());
                if let Some((_, annotation)) = self.pending_upserts.remove(id) {
                    self.shown.insert(id.to_owned(), annotation);
                }
            }
        }
        for id in &plan.deletes {
            self.stored.remove(id);
            self.shown.remove(id);
            self.pending_deletes.remove(id);
        }
        if plan.hidden.is_some() {
            self.hidden_changed = false;
        }
        self.pages_moved = false;
    }

    /// Carry the annotations over to a rewritten file. Stored positions are in each page's own
    /// coordinates, so rotating changes only what is shown; removing pages also renumbers them.
    /// `mapping` gives each old page its new index (`None` once removed); empty means unchanged.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    fn repage(
        &mut self,
        mapping: &[Option<usize>],
        pages: Vec<PageSpace>,
        annotations: &mut Vec<ReaderAnnotation>,
    ) {
        let new_page = |old: usize| {
            if mapping.is_empty() {
                Some(old)
            } else {
                mapping.get(old).copied().flatten()
            }
        };
        // Rows are built against the old pages, so unsaved changes are kept.
        let rows: Vec<(Value, bool)> = annotations
            .iter()
            .map(|annotation| {
                let unchanged = self.shown.get(&annotation.id) == Some(annotation);
                (self.row_for(annotation), unchanged)
            })
            .collect();
        self.pages = pages;
        self.pages_moved = true;
        self.embedded.retain(|_, row| {
            let Some(page) = annotation_model::row_page(row).and_then(new_page) else {
                return false;
            };
            annotation_model::set_row_page(row, page);
            true
        });
        annotations.clear();
        for (mut row, unchanged) in rows {
            let Some(old_page) = annotation_model::row_page(&row) else {
                continue;
            };
            // An annotation on a removed page is left out; the next diff deletes its row.
            let Some(page) = new_page(old_page) else {
                continue;
            };
            if page != old_page {
                annotation_model::set_row_page(&mut row, page);
            }
            let Some(annotation) = annotation_model::from_storage(&row, &self.pages) else {
                continue;
            };
            let id = annotation.id.clone();
            if !unchanged || (page != old_page && self.stored.contains_key(&id)) {
                self.pending_upserts.insert(id, (row, annotation.clone()));
            } else {
                self.shown.insert(id, annotation.clone());
            }
            annotations.push(annotation);
        }
    }

    /// Whether Zotero lists `id` as an annotation of the PDF file itself.
    fn is_pdf_mark(&self, id: &str) -> bool {
        self.stored.get(id).and_then(Value::as_object).is_some_and(is_pdf_mark)
    }

    /// What saving into the PDF file has to do: the annotations that differ from what the file
    /// holds, and the ids of the file's annotations to remove.
    fn pdf_changes(
        &self,
        annotations: &[ReaderAnnotation],
    ) -> (Vec<ReaderAnnotation>, Vec<String>) {
        let changed: Vec<ReaderAnnotation> = annotations
            .iter()
            .filter(|annotation| !self.is_pdf_mark(&annotation.id))
            .filter(|annotation| {
                self.embedded
                    .get(&annotation.id)
                    .and_then(|row| annotation_model::from_storage(row, &self.pages))
                    .as_ref()
                    != Some(*annotation)
            })
            .cloned()
            .collect();
        // A rewritten annotation replaces the file's own copy, which may carry another id. One
        // that cannot be written keeps the copy it has.
        let replaced = changed
            .iter()
            .filter(|a| writable_annotation_type(&a.annotation_type).is_some())
            .filter_map(|a| self.file_ids.get(&a.id));
        let removed = self
            .hidden
            .iter()
            .filter(|id| !annotations.iter().any(|a| &a.id == *id));
        let remove = replaced.chain(removed).cloned().collect();
        (changed, remove)
    }
}

/// Tracks the library baseline and the latest unsaved changes for one attachment.
#[derive(Clone, Default)]
pub struct AnnotationStore {
    state: Arc<Mutex<StoreState>>,
}

impl AnnotationStore {
    fn lock(&self) -> MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Start over with the library's annotations (and any the document already came with).
    pub(crate) fn load(
        &self,
        pdf_annotations: &[ReaderAnnotation],
        stored_annotations: &[Value],
        hidden: Vec<String>,
        pages: Vec<PageSpace>,
    ) -> Vec<ReaderAnnotation> {
        self.lock()
            .load(pdf_annotations, stored_annotations, hidden, pages)
    }

    /// Record the document's printed `/PageLabels` so newly created annotations store
    /// the printed page label rather than the raw 1-based file page number.
    pub(crate) fn set_page_labels(&self, page_labels: Vec<Option<String>>) {
        self.lock().page_labels = page_labels;
    }

    /// Return the stored `pageLabel` for `id`, if one exists in pending, stored, or embedded rows.
    pub(crate) fn stored_page_label(&self, id: &str) -> Option<String> {
        let guard = self.lock();
        let row = guard
            .pending_upserts
            .get(id)
            .map(|(row, _)| row)
            .or_else(|| guard.stored.get(id))
            .or_else(|| guard.embedded.get(id))?;
        row.get("pageLabel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// Return stored `pageLabel` values for every id in `ids` that has one.
    pub(crate) fn stored_page_labels(&self, ids: &[String]) -> HashMap<String, String> {
        let guard = self.lock();
        let mut out = HashMap::new();
        for id in ids {
            let row = guard
                .pending_upserts
                .get(id)
                .map(|(row, _)| row)
                .or_else(|| guard.stored.get(id))
                .or_else(|| guard.embedded.get(id));
            if let Some(label) = row
                .and_then(|r| r.get("pageLabel"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.insert(id.clone(), label.to_owned());
            }
        }
        out
    }

    /// See [`StoreState::merge_embedded`]. `library_id` names the library key for a file's
    /// annotation id. Save afterwards, for the hidden ids it forgets.
    pub(crate) fn merge_embedded(
        &self,
        rows: Vec<Value>,
        library_id: impl Fn(&str) -> String,
        annotations: &mut Vec<ReaderAnnotation>,
    ) {
        self.lock().merge_embedded(rows, library_id, annotations);
    }

    /// See [`StoreState::refresh`].
    pub(crate) fn refresh(&self, rows: &[Value], annotations: &mut Vec<ReaderAnnotation>) -> bool {
        self.lock().refresh(rows, annotations)
    }

    /// The row the library should hold for `annotation`.
    pub(crate) fn row_for(&self, annotation: &ReaderAnnotation) -> Value {
        self.lock().row_for(annotation)
    }

    /// See [`StoreState::is_pdf_mark`].
    pub(crate) fn is_pdf_mark(&self, id: &str) -> bool {
        self.lock().is_pdf_mark(id)
    }

    /// See [`StoreState::repage`]. Save afterwards.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn repage(
        &self,
        mapping: &[Option<usize>],
        pages: Vec<PageSpace>,
        annotations: &mut Vec<ReaderAnnotation>,
    ) {
        self.lock().repage(mapping, pages, annotations);
    }

    /// See [`StoreState::pdf_changes`].
    pub(crate) fn pdf_changes(
        &self,
        annotations: &[ReaderAnnotation],
    ) -> (Vec<ReaderAnnotation>, Vec<String>) {
        self.lock().pdf_changes(annotations)
    }

    /// Note what changed without writing it yet, for a drag that changes many times a second.
    /// [`Self::flush`] writes it.
    pub(crate) fn note(&self, annotations: &[ReaderAnnotation]) {
        self.lock().reconcile(annotations);
    }

    /// Write what changed.
    pub(crate) fn save(
        &self,
        app_state: &Entity<AppState>,
        attachment_key: &str,
        annotations: &[ReaderAnnotation],
        cx: &mut App,
    ) {
        self.note(annotations);
        self.flush(app_state, attachment_key, cx);
    }

    /// Write the changes noted so far. A failed write stays pending for the next one.
    pub(crate) fn flush(&self, app_state: &Entity<AppState>, attachment_key: &str, cx: &mut App) {
        let Some(plan) = self.lock().plan() else {
            return;
        };

        let result = app_state.update(cx, |state, cx| {
            let result = state
                .autosave_reader_annotations(attachment_key, &plan.upserts, &plan.deletes, plan.pages_moved, cx)
                .and_then(|()| match &plan.hidden {
                    Some(ids) => state.set_hidden_reader_annotations(attachment_key, ids),
                    None => Ok(()),
                });
            if let Err(error) = &result {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastSaveAnnotsErr),
                    Some(error.clone()),
                    zn_ui_state::ToastKind::Error,
                    cx,
                );
            }
            result
        });
        if result.is_ok() {
            self.lock().commit(&plan);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_engine::NormalizedRect;

    fn highlight(id: &str) -> ReaderAnnotation {
        ReaderAnnotation {
            id: id.to_owned(),
            annotation_type: "highlight".to_owned(),
            text: Some("text".to_owned()),
            comment: String::new(),
            color: "#ffd400".to_owned(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.02,
            }],
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        }
    }

    fn stored_row(id: &str) -> Value {
        annotation_model::to_storage(&highlight(id), None, &[])
    }

    /// A row as Zotero writes it: whole and three-decimal numbers, a printed page label.
    fn zotero_row(id: &str) -> Value {
        json!({
            "id": id,
            "type": "highlight",
            "color": "#ff6666",
            "comment": "",
            "pageLabel": "iv",
            "sortIndex": "00000|000412|00172",
            "position": {"pageIndex": 0, "rects": [[72, 604.123, 301.457, 616.891]]},
            "dateModified": "2026-03-01T09:30:00Z",
        })
    }

    fn open(
        stored: &[Value],
        hidden: &[&str],
    ) -> (AnnotationStore, Vec<ReaderAnnotation>) {
        let store = AnnotationStore::default();
        let hidden = hidden.iter().map(|id| (*id).to_owned()).collect();
        let shown = store.load(&[], stored, hidden, Vec::new());
        (store, shown)
    }

    fn ids(annotations: &[ReaderAnnotation]) -> Vec<&str> {
        annotations.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn editing_one_annotation_leaves_the_others_and_their_position_alone() {
        let rows = [zotero_row("ZOTERO01"), zotero_row("ZOTERO02")];
        let (store, mut shown) = open(&rows, &[]);

        shown[0].comment = "mine".to_owned();
        let plan = store.lock().reconcile(&shown).expect("one edit to write");

        assert_eq!(plan.upserts.len(), 1, "only the edited row: {:?}", plan.upserts);
        assert!(plan.deletes.is_empty());
        let row = &plan.upserts[0];
        assert_eq!(row["id"], "ZOTERO01");
        assert_eq!(row["comment"], "mine");
        for field in ["position", "sortIndex", "pageLabel"] {
            assert_eq!(row[field], rows[0][field], "{field}");
        }
    }

    #[test]
    fn embedded_annotations_are_written_only_once_the_user_changes_them() {
        let (store, mut shown) = open(&[], &[]);
        store.merge_embedded(
            vec![zotero_row("zn-pdf-1"), zotero_row("zn-pdf-2")],
            |file_id| format!("LIB-{file_id}"),
            &mut shown,
        );
        assert_eq!(shown.len(), 2);

        shown.push(highlight("NEW00001"));
        let plan = store.lock().reconcile(&shown).expect("the new highlight");
        assert_eq!(plan.upserts.len(), 1, "embedded stay in the file: {:?}", plan.upserts);
        assert_eq!(plan.upserts[0]["id"], "NEW00001");
        store.lock().commit(&plan);

        shown.retain(|a| a.id != "LIB-zn-pdf-2");
        shown[0].color = "#2ea8e5".to_owned();
        let plan = store.lock().reconcile(&shown).expect("the recolored one");
        assert_eq!(plan.upserts.len(), 1);
        assert_eq!(plan.upserts[0]["id"], "LIB-zn-pdf-1");
        assert!(plan.deletes.is_empty(), "the library never held the other one");
        let mut hidden = plan.hidden.expect("the removal is remembered");
        hidden.sort();
        assert_eq!(hidden, ["LIB-zn-pdf-2", "zn-pdf-2"]);

        // Saving into the file rewrites what changed and removes the originals.
        let (changed, mut remove) = store.pdf_changes(&shown);
        assert_eq!(ids(&changed), ["LIB-zn-pdf-1", "NEW00001"]);
        remove.sort();
        assert_eq!(remove, ["LIB-zn-pdf-2", "zn-pdf-1", "zn-pdf-2"]);
    }

    #[test]
    fn a_removed_annotation_stays_away_until_the_file_drops_it() {
        let (store, mut shown) = open(&[], &["FILE0001", "GONE0001"]);
        store.merge_embedded(
            vec![zotero_row("FILE0001"), zotero_row("FILE0002")],
            str::to_owned,
            &mut shown,
        );

        assert_eq!(ids(&shown), ["FILE0002"]);
        let plan = store.lock().reconcile(&shown).expect("the list got shorter");
        assert_eq!(plan.hidden.expect("new list"), ["FILE0001"]);
        assert!(plan.upserts.is_empty() && plan.deletes.is_empty());
    }

    #[test]
    fn annotations_from_the_file_arrive_without_reverting_an_unsaved_edit() {
        let (store, mut shown) = open(&[zotero_row("ZOTERO01")], &[]);
        shown[0].comment = "typed while the paper was analyzed".to_owned();
        store.note(&shown);

        store.merge_embedded(
            vec![zotero_row("ZOTERO01"), zotero_row("FILEONLY")],
            str::to_owned,
            &mut shown,
        );

        assert_eq!(shown.len(), 2);
        let edited = shown.iter().find(|a| a.id == "ZOTERO01").unwrap();
        assert_eq!(edited.comment, "typed while the paper was analyzed");
        let plan = store.lock().plan().expect("the edit is still to be written");
        assert_eq!(plan.upserts.len(), 1);
    }

    #[test]
    fn an_undo_is_taken_over_and_other_unsaved_edits_stay() {
        let mut edited = zotero_row("EDITED01");
        edited["comment"] = json!("after the edit");
        let rows = [edited, zotero_row("OTHER001"), zotero_row("CREATED1")];
        let (store, mut shown) = open(&rows, &[]);
        shown[1].comment = "not written yet".to_owned();
        store.note(&shown);

        // Undo took back the edit of one row and the creation of another.
        store.refresh(
            &[zotero_row("EDITED01"), zotero_row("OTHER001")],
            &mut shown,
        );

        assert_eq!(ids(&shown), ["EDITED01", "OTHER001"]);
        assert_eq!(shown[0].comment, "");
        assert_eq!(shown[1].comment, "not written yet");
        let plan = store.lock().reconcile(&shown).expect("the unsaved edit");
        assert_eq!(plan.upserts.len(), 1, "{:?}", plan.upserts);
        assert_eq!(plan.upserts[0]["id"], "OTHER001");
        assert!(plan.deletes.is_empty());
    }

    #[test]
    fn removing_a_page_keeps_coordinates_and_renumbers_the_rows() {
        let store = AnnotationStore::default();
        let mut second = zotero_row("PAGETWO1");
        second["position"]["pageIndex"] = json!(1);
        second["sortIndex"] = json!("00001|000412|00172");
        let pages = vec![PageSpace::upright(612.0, 792.0), PageSpace::upright(300.0, 700.0)];
        let mut shown = store.load(
            &[],
            &[zotero_row("PAGEONE1"), second.clone()],
            Vec::new(),
            pages,
        );

        store.repage(&[None, Some(0)], vec![PageSpace::upright(300.0, 700.0)], &mut shown);
        let plan = store.lock().reconcile(&shown).expect("a move and a delete");

        assert_eq!(plan.deletes, ["PAGEONE1"]);
        assert_eq!(plan.upserts.len(), 1);
        let row = &plan.upserts[0];
        assert_eq!(row["position"]["pageIndex"], 0);
        assert_eq!(row["position"]["rects"], second["position"]["rects"]);
        assert_eq!(row["sortIndex"], "00000|000412|00172");
        assert_eq!(row["pageLabel"], "iv");
    }

    #[test]
    fn unrelated_edit_keeps_a_stored_annotation_the_reader_cannot_show() {
        let unreadable = json!({
            "id": "FUTURE01",
            "type": "highlight",
            "position": {"pageIndex": "3", "rects": []},
            "newerSchemaField": {"kept": true},
        });
        let (store, mut shown) = open(&[stored_row("KEEP0001"), unreadable.clone()], &[]);
        assert_eq!(shown.len(), 1, "only the readable annotation is displayed");

        shown.push(highlight("NEW00001"));
        let plan = store
            .lock()
            .reconcile(&shown)
            .expect("the new highlight needs a write");
        assert!(plan.deletes.is_empty(), "deletes: {:?}", plan.deletes);
        assert!(plan.upserts.iter().any(|row| row["id"] == "NEW00001"));
        store.lock().commit(&plan);
        assert_eq!(store.lock().stored.get("FUTURE01"), Some(&unreadable));

        // Annotations the reader did show are still deleted when the user removes them.
        shown.retain(|annotation| annotation.id != "KEEP0001");
        let plan = store
            .lock()
            .reconcile(&shown)
            .expect("the removed highlight needs a write");
        assert_eq!(plan.deletes, vec!["KEEP0001".to_owned()]);
    }

    #[test]
    fn a_mark_of_the_pdf_moves_with_its_pages_and_is_not_written_into_the_file_again() {
        let mut mark = zotero_row("PDFMARK1");
        mark["isExternal"] = json!(true);
        mark["position"]["pageIndex"] = json!(1);
        let (store, mut shown) = open(&[mark], &[]);
        assert!(store.pdf_changes(&shown).0.is_empty());

        store.repage(&[None, Some(0)], Vec::new(), &mut shown);
        store.note(&shown);
        let plan = store.lock().plan().expect("the mark moved");
        assert!(plan.pages_moved);
        assert_eq!(plan.upserts[0]["position"]["pageIndex"], 0);
        assert_eq!(plan.upserts[0]["isExternal"], true);
        store.lock().commit(&plan);
        shown[0].comment = "mine".to_owned();
        assert!(!store.lock().reconcile(&shown).expect("an edit").pages_moved);
    }

    #[test]
    fn set_page_labels_populates_new_highlights_without_overwriting_stored_labels() {
        let mut existing = zotero_row("EXIST001");
        existing["pageLabel"] = json!("327");
        let (store, mut shown) = open(&[existing], &[]);
        store.set_page_labels(vec![Some("ii".to_owned()), Some("iii".to_owned())]);

        // Editing an existing highlight keeps its custom stored pageLabel ("327").
        shown[0].comment = "updated comment".to_owned();
        // Adding a new highlight on page 0 picks up the PDF's printed pageLabel ("ii").
        shown.push(highlight("FRESH001"));

        let plan = store.lock().reconcile(&shown).expect("both changes saved");
        let exist_row = plan
            .upserts
            .iter()
            .find(|r| r["id"] == "EXIST001")
            .expect("existing highlight upserted");
        let fresh_row = plan
            .upserts
            .iter()
            .find(|r| r["id"] == "FRESH001")
            .expect("new highlight upserted");
        assert_eq!(exist_row["pageLabel"], "327");
        assert_eq!(fresh_row["pageLabel"], "ii");
        assert_eq!(store.stored_page_label("EXIST001").as_deref(), Some("327"));
        assert_eq!(store.stored_page_label("FRESH001").as_deref(), Some("ii"));
    }
}
