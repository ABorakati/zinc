//! Debounced persistence for the reader's Zotero-format annotations.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui::{App, AsyncApp, Context, Entity};
use serde_json::Value;
use zn_ui_state::AppState;

use crate::annotation_model;
use crate::pdf_engine::ReaderAnnotation;

#[derive(Default)]
struct StoreState {
    stored: HashMap<String, Value>,
    /// Stored rows the reader could not turn into an annotation (a newer schema, a bad page
    /// index). The reader never shows them, so no edit made in the reader may delete them.
    undisplayed: HashSet<String>,
    pending_upserts: HashMap<String, Value>,
    pending_deletes: HashSet<String>,
    generation: u64,
}

/// One write to the library: what to save and delete, and the generation that owns it.
struct SavePlan {
    generation: u64,
    upserts: Vec<Value>,
    deletes: Vec<String>,
}

impl StoreState {
    fn load(
        &mut self,
        pdf_annotations: &[ReaderAnnotation],
        stored_annotations: &[Value],
        page_sizes: &[(f32, f32)],
    ) -> Vec<ReaderAnnotation> {
        self.stored.clear();
        self.undisplayed.clear();
        self.pending_upserts.clear();
        self.pending_deletes.clear();
        // A timer scheduled for the previous attachment state must not write after a reload.
        self.generation = self.generation.wrapping_add(1);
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
            let Some(annotation) = annotation_model::from_storage(row, page_sizes) else {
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
        annotations
    }

    /// Diff the annotations on screen against the library and the unsaved changes. Always
    /// advances the generation, so a timer started for an older diff can never write it.
    fn reconcile(
        &mut self,
        annotations: &[ReaderAnnotation],
        page_sizes: &[(f32, f32)],
    ) -> Option<SavePlan> {
        let current_ids: HashSet<&str> = annotations
            .iter()
            .map(|annotation| annotation.id.as_str())
            .collect();
        for annotation in annotations {
            let old = self
                .pending_upserts
                .get(&annotation.id)
                .or_else(|| self.stored.get(&annotation.id));
            let value = annotation_model::to_storage(annotation, old, page_sizes);
            if self.stored.get(&annotation.id) == Some(&value) {
                self.pending_upserts.remove(&annotation.id);
            } else {
                self.pending_upserts.insert(annotation.id.clone(), value);
            }
            self.pending_deletes.remove(&annotation.id);
        }
        let removed_upserts: Vec<String> = self
            .pending_upserts
            .keys()
            .filter(|id| !current_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in removed_upserts {
            self.pending_upserts.remove(&id);
            if self.stored.contains_key(&id) {
                self.pending_deletes.insert(id);
            }
        }
        // Only annotations the reader showed can have been removed by the user.
        let removed: Vec<String> = self
            .stored
            .keys()
            .filter(|id| !current_ids.contains(id.as_str()) && !self.undisplayed.contains(*id))
            .cloned()
            .collect();
        for id in removed {
            self.pending_upserts.remove(&id);
            self.pending_deletes.insert(id);
        }
        self.take_pending()
    }

    /// Start a new generation and return the pending changes, if there are any.
    fn take_pending(&mut self) -> Option<SavePlan> {
        self.generation = self.generation.wrapping_add(1);
        if self.pending_upserts.is_empty() && self.pending_deletes.is_empty() {
            return None;
        }
        Some(SavePlan {
            generation: self.generation,
            upserts: self.pending_upserts.values().cloned().collect(),
            deletes: self.pending_deletes.iter().cloned().collect(),
        })
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Record a successful write as the new library baseline (unless a newer plan replaced it).
    fn commit(&mut self, plan: &SavePlan) {
        if !self.is_current(plan.generation) {
            return;
        }
        for row in &plan.upserts {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                self.stored.insert(id.to_owned(), row.clone());
                self.pending_upserts.remove(id);
            }
        }
        for id in &plan.deletes {
            self.stored.remove(id);
            self.pending_deletes.remove(id);
        }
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

    /// Merge database annotations over annotations embedded in the PDF.
    pub fn load(
        &self,
        pdf_annotations: &[ReaderAnnotation],
        stored_annotations: &[Value],
        page_sizes: &[(f32, f32)],
    ) -> Vec<ReaderAnnotation> {
        self.lock()
            .load(pdf_annotations, stored_annotations, page_sizes)
    }

    /// Queue a complete debounced write for the current annotation state.
    pub fn schedule<T: 'static>(
        &self,
        cx: &mut Context<T>,
        app_state: Entity<AppState>,
        attachment_key: String,
        annotations: &[ReaderAnnotation],
        page_sizes: &[(f32, f32)],
    ) {
        let Some(plan) = self.lock().reconcile(annotations, page_sizes) else {
            return;
        };

        let store = self.clone();
        cx.spawn(async move |_view, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            if !store.lock().is_current(plan.generation) {
                return;
            }
            let result = app_state.update(cx, |state, cx| {
                let result =
                    state.save_reader_annotations(&attachment_key, &plan.upserts, &plan.deletes);
                if let Err(error) = &result {
                    state.toast(
                        "Could not save annotations",
                        Some(error.clone()),
                        zn_ui_state::ToastKind::Error,
                        cx,
                    );
                }
                result
            });
            if result.is_ok() {
                store.lock().commit(&plan);
            }
        })
        .detach();
    }

    /// Flush pending annotation changes when the reader entity is released.
    pub fn flush(&self, app_state: &Entity<AppState>, attachment_key: &str, cx: &mut App) {
        let Some(plan) = self.lock().take_pending() else {
            return;
        };

        let result = app_state.update(cx, |state, cx| {
            let result =
                state.save_reader_annotations(attachment_key, &plan.upserts, &plan.deletes);
            if let Err(error) = &result {
                state.toast(
                    "Could not save annotations",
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
    use serde_json::json;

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

    #[test]
    fn unrelated_edit_keeps_a_stored_annotation_the_reader_cannot_show() {
        let unreadable = json!({
            "id": "FUTURE01",
            "type": "highlight",
            "position": {"pageIndex": "3", "rects": []},
            "newerSchemaField": {"kept": true},
        });
        let store = AnnotationStore::default();
        let mut shown = store.load(&[], &[stored_row("KEEP0001"), unreadable.clone()], &[]);
        assert_eq!(shown.len(), 1, "only the readable annotation is displayed");

        shown.push(highlight("NEW00001"));
        let plan = store
            .lock()
            .reconcile(&shown, &[])
            .expect("the new highlight needs a write");
        assert!(plan.deletes.is_empty(), "deletes: {:?}", plan.deletes);
        assert!(plan.upserts.iter().any(|row| row["id"] == "NEW00001"));
        store.lock().commit(&plan);
        assert_eq!(store.lock().stored.get("FUTURE01"), Some(&unreadable));

        // Annotations the reader did show are still deleted when the user removes them.
        shown.retain(|annotation| annotation.id != "KEEP0001");
        let plan = store
            .lock()
            .reconcile(&shown, &[])
            .expect("the removed highlight needs a write");
        assert_eq!(plan.deletes, vec!["KEEP0001".to_owned()]);
    }

    #[test]
    fn a_highlight_deleted_before_the_autosave_cancels_the_pending_write() {
        let store = AnnotationStore::default();
        store.load(&[], &[], &[]);

        let created = store
            .lock()
            .reconcile(&[highlight("QUICK001")], &[])
            .expect("the new highlight is queued");
        assert!(store.lock().is_current(created.generation));

        // Deleted within the debounce window: nothing is left to write, yet the timer
        // started for `created` must no longer be allowed to write.
        let deleted = store.lock().reconcile(&[], &[]);
        assert!(deleted.is_none());
        assert!(
            !store.lock().is_current(created.generation),
            "the stale timer's generation must be invalidated"
        );

        // Even if the stale write's bookkeeping ran, it would change nothing.
        store.lock().commit(&created);
        let state = store.lock();
        assert!(state.stored.is_empty());
        assert!(state.pending_upserts.is_empty());
        assert!(state.pending_deletes.is_empty());
    }
}
