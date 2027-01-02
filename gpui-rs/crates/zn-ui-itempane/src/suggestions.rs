//! What the Info section suggests while a creator, a journal or a publisher is typed.
//!
//! The pane is drawn again for every step of scrolling. So the library is read once, when the edit
//! begins, and the values are compared with the text only when the text changes.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, Context, Task};
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_ui_state::backend::item_fields::{
    CreatorSuggestion, FieldValueSuggestion, METADATA_SUGGESTION_LIMIT, is_autosuggest_field,
    rank_creator_suggestions, rank_field_suggestions, read_creators, read_field_values,
};

use crate::ItemPaneView;

/// `T` is [`FieldValueSuggestion`] or [`CreatorSuggestion`].
pub(crate) struct Suggestions<T> {
    /// The library and field that `values` belong to.
    source: Option<(i64, String)>,
    values: Vec<T>,
    /// The text of the last look and what matched it.
    matched: RefCell<Option<(String, String, Rc<[T]>)>>,
    _read: Option<Task<()>>,
}

impl<T> Default for Suggestions<T> {
    fn default() -> Self {
        Self { source: None, values: Vec::new(), matched: RefCell::new(None), _read: None }
    }
}

impl<T> Suggestions<T> {
    fn set(&mut self, values: Vec<T>) {
        self.values = values;
        *self.matched.borrow_mut() = None;
    }

    fn matching(&self, text: &str, more: &str, rank: impl FnOnce(&[T]) -> Vec<T>) -> Rc<[T]> {
        let mut matched = self.matched.borrow_mut();
        match &*matched {
            Some((t, m, found)) if t == text && m == more => found.clone(),
            _ => {
                let found: Rc<[T]> = rank(&self.values).into();
                *matched = Some((text.to_owned(), more.to_owned(), found.clone()));
                found
            }
        }
    }
}

impl ItemPaneView {
    /// Read what can be suggested for `field`, which is about to be edited.
    pub(crate) fn read_suggestions(&mut self, field: &str, cx: &mut Context<Self>) {
        let field = field.strip_prefix("header:").unwrap_or(field);
        if field.starts_with("creator:") {
            self.read_suggestions_into(
                |v| &mut v.creator_suggestions,
                "creators",
                |db, library, _| read_creators(db, library),
                cx,
            );
        } else if is_autosuggest_field(field) {
            self.read_suggestions_into(|v| &mut v.field_suggestions, field, read_field_values, cx);
        }
    }

    fn read_suggestions_into<T: Send + 'static>(
        &mut self,
        list: fn(&mut Self) -> &mut Suggestions<T>,
        field: &str,
        read: fn(&dyn zn_base::traits::SqlBackend, i64, &str) -> Vec<T>,
        cx: &mut Context<Self>,
    ) {
        let library = self.state.read(cx).library_id;
        #[cfg(not(target_arch = "wasm32"))]
        let path = self.state.read(cx).db_path_for_readonly();
        let source = (library, field.to_owned());
        let wanted = list(self);
        // The values from the last edit of the same field stay until the new ones are there.
        if wanted.source.as_ref() != Some(&source) {
            wanted.set(Vec::new());
            wanted.source = Some(source);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = path {
            let field = field.to_owned();
            let job = cx.background_executor().spawn(async move {
                RusqliteBackend::open_readonly(&path).ok().map(|db| read(&db, library, &field))
            });
            let task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                if let Some(values) = job.await {
                    let _ = this.update(cx, |this, cx| {
                        list(this).set(values);
                        cx.notify();
                    });
                }
            });
            list(self)._read = Some(task);
            return;
        }
        // Demo libraries, and the browser version, which has no threads.
        let values = read(self.state.read(cx).db(), library, field);
        list(self).set(values);
    }

    /// Library values matching what is typed in an auto-suggested metadata field (such as
    /// publication title, publisher, or place).
    pub(crate) fn field_suggestions(&self, field: &str, cx: &App) -> Rc<[FieldValueSuggestion]> {
        if self.field_suggestions.source.as_ref().is_none_or(|(_, f)| f != field) {
            return Rc::default();
        }
        let text = self.field_input.read(cx).text();
        self.field_suggestions.matching(text, "", |values| {
            rank_field_suggestions(values, text, METADATA_SUGGESTION_LIMIT)
        })
    }

    /// Creators in the open library matching what is typed in the last-name (`field_input`) and
    /// first-name (`creator_first_input`) boxes.
    pub(crate) fn creator_suggestions(&self, cx: &App) -> Rc<[CreatorSuggestion]> {
        let last = self.field_input.read(cx).text();
        let first = if self.creator_two_field {
            self.creator_first_input.read(cx).text()
        } else {
            ""
        };
        self.creator_suggestions.matching(last, first, |values| {
            rank_creator_suggestions(values, last, first, METADATA_SUGGESTION_LIMIT)
        })
    }
}
