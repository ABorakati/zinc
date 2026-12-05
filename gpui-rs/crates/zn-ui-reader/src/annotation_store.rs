//! Debounced persistence for the reader's Zotero-format annotations.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{App, AppContext, AsyncApp, Context, Entity};
use serde_json::Value;
use zn_ui_state::AppState;

use crate::annotation_model;
use crate::pdf_engine::ReaderAnnotation;

#[derive(Default)]
struct StoreState {
    stored: HashMap<String, Value>,
    pending_upserts: HashMap<String, Value>,
    pending_deletes: HashSet<String>,
    generation: u64,
}

/// Tracks the library baseline and the latest unsaved changes for one attachment.
#[derive(Clone, Default)]
pub struct AnnotationStore {
    state: Arc<Mutex<StoreState>>,
}

impl AnnotationStore {
    /// Merge database annotations over annotations embedded in the PDF.
    pub fn load(
        &self,
        pdf_annotations: &[ReaderAnnotation],
        stored_annotations: &[Value],
        page_sizes: &[(f32, f32)],
    ) -> Vec<ReaderAnnotation> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.stored.clear();
        state.pending_upserts.clear();
        state.pending_deletes.clear();
        for row in stored_annotations {
            if let Some(id) = row.get("id").and_then(Value::as_str) {
                state.stored.insert(id.to_owned(), row.clone());
            }
        }

        let mut annotations = pdf_annotations.to_vec();
        let mut indexes: HashMap<String, usize> = annotations
            .iter()
            .enumerate()
            .map(|(index, annotation)| (annotation.id.clone(), index))
            .collect();
        for row in stored_annotations {
            let Some(annotation) = annotation_model::from_storage(row, page_sizes) else {
                continue;
            };
            if let Some(index) = indexes.get(&annotation.id).copied() {
                annotations[index] = annotation;
            } else {
                indexes.insert(annotation.id.clone(), annotations.len());
                annotations.push(annotation);
            }
        }
        annotations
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
        let (generation, upserts, deletes) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let current_ids: HashSet<&str> = annotations
                .iter()
                .map(|annotation| annotation.id.as_str())
                .collect();
            for annotation in annotations {
                let old = state
                    .pending_upserts
                    .get(&annotation.id)
                    .or_else(|| state.stored.get(&annotation.id));
                let value = annotation_model::to_storage(annotation, old, page_sizes);
                if state.stored.get(&annotation.id) == Some(&value) {
                    state.pending_upserts.remove(&annotation.id);
                } else {
                    state.pending_upserts.insert(annotation.id.clone(), value);
                }
                state.pending_deletes.remove(&annotation.id);
            }
            let removed_upserts: Vec<String> = state
                .pending_upserts
                .keys()
                .filter(|id| !current_ids.contains(id.as_str()))
                .cloned()
                .collect();
            for id in removed_upserts {
                state.pending_upserts.remove(&id);
                if state.stored.contains_key(&id) {
                    state.pending_deletes.insert(id);
                }
            }
            let removed: Vec<String> = state
                .stored
                .keys()
                .filter(|id| !current_ids.contains(id.as_str()))
                .cloned()
                .collect();
            for id in removed {
                state.pending_upserts.remove(&id);
                state.pending_deletes.insert(id);
            }
            if state.pending_upserts.is_empty() && state.pending_deletes.is_empty() {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            (
                state.generation,
                state.pending_upserts.values().cloned().collect::<Vec<_>>(),
                state.pending_deletes.iter().cloned().collect::<Vec<_>>(),
            )
        };

        let store_state = Arc::clone(&self.state);
        cx.spawn(async move |_view, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            {
                let state = store_state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if state.generation != generation {
                    return;
                }
            }
            let result = app_state.update(cx, |state, cx| {
                let result = state.save_reader_annotations(&attachment_key, &upserts, &deletes);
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
                let mut state = store_state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if state.generation == generation {
                    for row in &upserts {
                        if let Some(id) = row.get("id").and_then(Value::as_str) {
                            state.stored.insert(id.to_owned(), row.clone());
                            state.pending_upserts.remove(id);
                        }
                    }
                    for id in &deletes {
                        state.stored.remove(id);
                        state.pending_deletes.remove(id);
                    }
                }
            }
        })
        .detach();
    }

    /// Flush pending annotation changes when the reader entity is released.
    pub fn flush(
        &self,
        app_state: &Entity<AppState>,
        attachment_key: &str,
        cx: &mut App,
    ) {
        let (generation, upserts, deletes) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if state.pending_upserts.is_empty() && state.pending_deletes.is_empty() {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            (
                state.generation,
                state.pending_upserts.values().cloned().collect::<Vec<_>>(),
                state.pending_deletes.iter().cloned().collect::<Vec<_>>(),
            )
        };

        let result = app_state.update(cx, |state, cx| {
            let result = state.save_reader_annotations(attachment_key, &upserts, &deletes);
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
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if state.generation == generation {
                for row in &upserts {
                    if let Some(id) = row.get("id").and_then(Value::as_str) {
                        state.stored.insert(id.to_owned(), row.clone());
                        state.pending_upserts.remove(id);
                    }
                }
                for id in &deletes {
                    state.stored.remove(id);
                    state.pending_deletes.remove(id);
                }
            }
        }
    }
}
