//! Background metadata lookup for identifiers entered in the dialog or pasted in the item list.

use std::collections::HashSet;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value, json};
use zn_connector::additems::identifiers::{ParsedId, parse_identifiers};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_search::search::fts::index_item;
use zn_wasm_runtime::is_safe_public_url;
#[cfg(not(target_arch = "wasm32"))]
use zn_wasm_runtime::{
    TranslatorCatalog, resolve_identifier_online, translator_js::translate_public_page,
};

use super::{AppState, add_items_full::AddItemsRun};
use crate::types::{LibraryView, ToastKind};

enum Identifier {
    Bibliographic(ParsedId),
    WebPage(String),
}

impl Identifier {
    fn value(&self) -> &str {
        match self {
            Self::Bibliographic(parsed) => &parsed.id,
            Self::WebPage(url) => url,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Bibliographic(parsed) => parsed.raw,
            Self::WebPage(url) => url,
        }
    }
}

fn parse_input(text: &str) -> (Vec<Identifier>, Vec<String>) {
    let parsed = parse_identifiers(text);
    let mut identifiers: Vec<_> = parsed
        .ids
        .into_iter()
        .map(Identifier::Bibliographic)
        .collect();
    let mut unknown = parsed.unknown;
    let mut urls = HashSet::new();
    unknown.retain(|token| {
        let url = token
            .trim_start_matches(['<', '"', '\''])
            .trim_end_matches(['>', '"', '\'']);
        if !is_safe_public_url(url) {
            return true;
        }
        if urls.insert(url.to_owned()) {
            identifiers.push(Identifier::WebPage(url.to_owned()));
        }
        false
    });
    (identifiers, unknown)
}

type ItemData = Map<String, Value>;

enum Lookup {
    Found(Vec<ItemData>),
    NotFound,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    UnsupportedUrl,
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_online(catalog: &TranslatorCatalog, identifier: &Identifier) -> Lookup {
    match identifier {
        Identifier::Bibliographic(parsed) => match resolve_identifier_online(&parsed.raw) {
            Ok(Value::Object(item)) => Lookup::Found(vec![item]),
            _ => Lookup::NotFound,
        },
        Identifier::WebPage(url) => match translate_public_page(catalog, url) {
            Ok(result) => {
                let items: Vec<_> = result
                    .items
                    .into_iter()
                    .filter_map(|value| match value {
                        // The translator's attachments stay on the item: `add_items_full` saves them with it.
                        Value::Object(item) => Some(item),
                        _ => None,
                    })
                    .collect();
                if items.is_empty() {
                    Lookup::UnsupportedUrl
                } else {
                    Lookup::Found(items)
                }
            }
            Err(_) => Lookup::NotFound,
        },
    }
}

impl AppState {
    /// Whether the input contains a recognized bibliographic identifier or public web address.
    pub fn has_addable_identifiers(text: &str) -> bool {
        !parse_input(text).0.is_empty()
    }

    #[doc(hidden)]
    pub fn parse_add_identifiers(text: &str) -> Vec<String> {
        parse_input(text)
            .0
            .into_iter()
            .map(|identifier| match identifier {
                Identifier::Bibliographic(parsed) => parsed.id,
                Identifier::WebPage(url) => url,
            })
            .collect()
    }

    /// Returns (completed, total) while a batch is active.
    pub fn add_identifier_progress(&self) -> Option<(usize, usize)> {
        self.add_identifier_progress
    }

    pub fn add_by_identifier_live(&mut self, identifier: &str, cx: &mut Context<Self>) {
        let (identifiers, mut unknown) = parse_input(identifier);
        if identifiers.is_empty() {
            let identifier = identifier.trim();
            if identifier.is_empty() {
                return;
            }
            if unknown.is_empty() {
                unknown.push(identifier.to_owned());
            }
        }
        self.add_identifiers_live(identifiers, unknown, cx);
    }

    /// Ignore prose in the clipboard. The list consumes paste only when a lookup can start.
    pub fn paste_identifiers(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let (identifiers, _) = parse_input(text);
        if identifiers.is_empty() {
            return false;
        }
        self.add_identifiers_live(identifiers, Vec::new(), cx);
        true
    }

    fn add_identifiers_live(
        &mut self,
        identifiers: Vec<Identifier>,
        unknown: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let catalog = self.translators.clone();
            self.start_identifier_lookup(
                identifiers,
                unknown,
                move |id| resolve_online(&catalog, id),
                Self::find_and_attach_pdf_quiet,
                cx,
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (identifiers, unknown);
            self.toast(
                "Online identifier lookup is not available in the browser app",
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Like `add_by_identifier_with`, for a lookup that can return several items (a page that lists results).
    #[doc(hidden)]
    pub fn add_by_identifier_with_many(
        &mut self,
        text: &str,
        mut resolve: impl FnMut(&str) -> Option<Vec<ItemData>> + Send + 'static,
        attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (identifiers, unknown) = parse_input(text);
        self.start_identifier_lookup(
            identifiers,
            unknown,
            move |id| match resolve(id.value()) {
                Some(items) => Lookup::Found(items),
                None => Lookup::NotFound,
            },
            attach_pdf,
            cx,
        );
    }

    /// Runs the same save and attachment flow with local test doubles instead of network access.
    #[doc(hidden)]
    pub fn add_by_identifier_with(
        &mut self,
        text: &str,
        mut resolve: impl FnMut(&str) -> Option<ItemData> + Send + 'static,
        attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (identifiers, unknown) = parse_input(text);
        self.start_identifier_lookup(
            identifiers,
            unknown,
            move |id| match resolve(id.value()) {
                Some(item) => Lookup::Found(vec![item]),
                None => Lookup::NotFound,
            },
            attach_pdf,
            cx,
        );
    }

    fn start_identifier_lookup(
        &mut self,
        identifiers: Vec<Identifier>,
        mut not_found: Vec<String>,
        mut resolve: impl FnMut(&Identifier) -> Lookup + Send + 'static,
        mut attach_pdf: impl FnMut(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.add_identifier_progress.is_some() || !self.guard_writable(cx) {
            return;
        }
        if identifiers.is_empty() {
            if !not_found.is_empty() {
                self.toast(
                    "No items added",
                    Some(format!("Not found: {}", not_found.join(", "))),
                    ToastKind::Info,
                    cx,
                );
            }
            return;
        }

        let library_id = self.library_id;
        let collection = match &self.view {
            LibraryView::Collection(key) => Some(key.clone()),
            _ => None,
        };
        let total = identifiers.len();
        self.add_identifier_progress = Some((0, total));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut unsupported = Vec::new();
            let mut run = AddItemsRun::default();
            let mut not_saved = Vec::new();
            let mut added = Vec::new();
            for (index, identifier) in identifiers.into_iter().enumerate() {
                let (identifier, result, next_resolver) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = resolve(&identifier);
                        (identifier, result, resolve)
                    })
                    .await;
                resolve = next_resolver;

                if this
                    .update(cx, |st, cx| {
                        let previous_count = added.len();
                        match result {
                            Lookup::Found(items) => {
                                let mut missing_title = false;
                                let mut save_failed = false;
                                let items = st.screen_found_items(
                                    items,
                                    library_id,
                                    collection.as_deref(),
                                    &mut run,
                                );
                                for mut item in items {
                                    let info = run.begin_item(&mut item);
                                    match st.save_identifier_item(
                                        item,
                                        library_id,
                                        collection.as_deref(),
                                    ) {
                                        Ok(key) => {
                                            run.item_saved(&key, info);
                                            added.push(key);
                                        }
                                        Err(SaveError::MissingTitle) => missing_title = true,
                                        Err(SaveError::Database) => save_failed = true,
                                    }
                                }
                                if save_failed {
                                    not_saved.push(identifier.label());
                                } else if missing_title {
                                    not_found.push(identifier.label());
                                }
                            }
                            Lookup::NotFound => not_found.push(identifier.label()),
                            Lookup::UnsupportedUrl => unsupported.push(identifier.label()),
                        }
                        if added.len() > previous_count {
                            st.services.acknowledge_db_self_write();
                        }
                        st.add_identifier_progress = Some((index + 1, total));
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }

            let _ = this.update(cx, |st, cx| {
                st.add_identifier_progress = None;
                let count = added.len();
                if count > 0 {
                    st.reload_all_sync();
                    if st.auto_attach_pdfs {
                        for key in added {
                            // A PDF the page itself offered is saved with the item; no need to search for one.
                            if !run.offers_pdf(&key) {
                                attach_pdf(st, key, cx);
                            }
                        }
                    }
                }
                let title = match count {
                    0 => "No items added".to_owned(),
                    1 => "Added 1 item".to_owned(),
                    _ => format!("Added {count} items"),
                };
                let details = [
                    ("Not found", not_found),
                    ("Unsupported web address", unsupported),
                    ("Could not save", not_saved),
                ]
                .into_iter()
                .filter(|(_, items)| !items.is_empty())
                .map(|(label, items)| format!("{label}: {}", items.join(", ")))
                .collect::<Vec<_>>()
                .join(". ");
                let kind = if count == 0 {
                    ToastKind::Info
                } else {
                    ToastKind::Success
                };
                // Questions waiting for the user say what happens next; "No items added" would contradict them.
                if !(count == 0 && details.is_empty() && run.has_prompts()) {
                    st.toast(title, (!details.is_empty()).then_some(details), kind, cx);
                }
                st.finish_add_items(run, cx);
            });
        })
        .detach();
    }

    fn save_identifier_item(
        &self,
        mut item: ItemData,
        library_id: i64,
        collection: Option<&str>,
    ) -> Result<String, SaveError> {
        if item
            .get("title")
            .and_then(Value::as_str)
            .is_none_or(|title| title.trim().is_empty())
        {
            return Err(SaveError::MissingTitle);
        }
        if !self.auto_tag {
            item.remove("tags");
        }
        if let Some(key) = collection {
            item.insert("collections".to_owned(), json!([key]));
        } else {
            item.remove("collections");
        }
        let detail = create_item(
            &*self.db,
            &item,
            Some(library_id),
            CreateItemOptions::default(),
        )
        .map_err(|_| SaveError::Database)?;
        let key = detail.data["key"]
            .as_str()
            .expect("a created item always has a key");
        let _ = index_item(&*self.db, key);
        Ok(key.to_owned())
    }
}

enum SaveError {
    MissingTitle,
    Database,
}
