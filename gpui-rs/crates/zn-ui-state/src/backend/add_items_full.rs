//! Adding items, the parts around the lookups themselves (`gpui-ui/src/features/additems`, `core/src/additems`):
//! the check for an item that is already in the library, the chooser for a lookup that returns several items,
//! attachments that a web page translator offers (a PDF, a snapshot), "Duplicate Item", "Create Parent Item", and
//! reuse of a matching library item when metadata is retrieved for a PDF.
//!
//! Questions the user must answer wait in `ActiveDialog::AddItems`: the batch that found the items never blocks on
//! them, it finishes first and then asks, one question at a time.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use gpui::Context;
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use serde_json::{Map, Value};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::HttpRequest;
use zn_base::traits::{HttpBackend, SqlBackend, SqlValue};
use zn_connector::additems::api::{AddLinkRequest, add_link, reparent_item};
use zn_connector::additems::identifiers::{IdKind, ParsedId, parse_identifiers};
use zn_connector::additems::sources::{
    KnownIdentifiers, fetch_by_identifier, identifiers_of, register_known,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_connector::connector::attachments::{StoreOpts, store_web_attachment_with};
use zn_connector::references::sources::NetOptions;
use zn_db::db::collections::add_items_to_collection;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::{USER_LIBRARY, library_of_item};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{FilesConfig, NativeFs, storage_view_with};
use zn_search::search::fts::index_item;
use zn_wasm_runtime::is_safe_public_url;

use super::{AppState, MetadataHttpHook};
use crate::types::{ActiveDialog, ToastKind};

type ItemData = Map<String, Value>;

/// Titles shorter than this (letters and digits only) are too generic to count as the same work.
const MIN_TITLE_CHARS: usize = 8;

// ---------------------------------------------------------------------------------------------------------------
// What the dialog shows
// ---------------------------------------------------------------------------------------------------------------

/// A library item that an item about to be added matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingMatch {
    pub key: String,
    pub title: String,
    /// What matched, for the question: "DOI", "ISBN", "PMID", "PMCID", "arXiv ID", "web address" or "title".
    pub matched_on: &'static str,
}

/// A file or page that a web page translator offered with an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatorAttachment {
    pub title: String,
    pub url: String,
    /// Lower-case content type; empty when the translator gave none.
    pub mime: String,
    /// Whether a page ("snapshot") is saved as a file. A link-only page keeps just its address.
    pub snapshot: bool,
}

impl TranslatorAttachment {
    fn is_pdf(&self) -> bool {
        self.mime == "application/pdf"
            || (self.mime.is_empty()
                && self
                    .url
                    .split(['?', '#'])
                    .next()
                    .is_some_and(|path| path.to_ascii_lowercase().ends_with(".pdf")))
    }

    fn is_page(&self) -> bool {
        self.mime.starts_with("text/html") || self.mime.starts_with("application/xhtml")
    }

    /// PDFs are always saved as files; pages only when the translator asked for a snapshot.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    fn wants_download(&self) -> bool {
        self.is_pdf() || (self.is_page() && self.snapshot)
    }
}

/// The new item matches one that is already in the library.
#[derive(Debug, Clone)]
pub struct DuplicatePrompt {
    /// The item that was found, ready to save.
    pub item: ItemData,
    pub attachments: Vec<TranslatorAttachment>,
    pub title: String,
    pub existing: ExistingMatch,
    pub library_id: i64,
    pub collection: Option<String>,
}

/// One item a lookup returned, in the chooser.
#[derive(Debug, Clone)]
pub struct AddItemChoice {
    pub item: ItemData,
    pub attachments: Vec<TranslatorAttachment>,
    pub title: String,
    /// Creator, year and publication, one line.
    pub detail: String,
    /// Set when the library already holds a match; such a row starts unticked.
    pub existing: Option<ExistingMatch>,
    pub selected: bool,
}

/// A lookup returned several items: the user picks which to add.
#[derive(Debug, Clone)]
pub struct ChoosePrompt {
    pub choices: Vec<AddItemChoice>,
    pub library_id: i64,
    pub collection: Option<String>,
}

impl ChoosePrompt {
    pub fn selected_count(&self) -> usize {
        self.choices.iter().filter(|c| c.selected).count()
    }
}

/// "Create Parent Item…" for a standalone attachment or note.
#[derive(Debug, Clone)]
pub struct CreateParentPrompt {
    pub item_key: String,
    /// The attachment or note, as the list shows it.
    pub title: String,
}

#[derive(Debug, Clone)]
pub enum AddItemsPrompt {
    Duplicate(DuplicatePrompt),
    Choose(ChoosePrompt),
    CreateParent(CreateParentPrompt),
}

impl AddItemsPrompt {
    /// Changes whenever the dialog must start from scratch (inputs cleared, focus moved).
    pub fn identity(&self) -> String {
        match self {
            Self::Duplicate(p) => format!("duplicate:{}:{}", p.existing.key, p.title),
            Self::Choose(p) => format!(
                "choose:{}:{}",
                p.choices.len(),
                p.choices.first().map(|c| c.title.as_str()).unwrap_or("")
            ),
            Self::CreateParent(p) => format!("parent:{}", p.item_key),
        }
    }
}

/// The question on screen, and the ones that follow it.
#[derive(Debug, Clone)]
pub struct AddItemsDialog {
    pub prompt: AddItemsPrompt,
    pub rest: Vec<AddItemsPrompt>,
}

impl AddItemsDialog {
    /// How many more questions follow this one.
    pub fn waiting(&self) -> usize {
        self.rest.len()
    }
}

/// The three answers to "this item is already in your library".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateChoice {
    /// Show the item that is already there.
    OpenExisting,
    /// Save the new item as well.
    AddAnyway,
    /// Leave it out.
    Skip,
}

// ---------------------------------------------------------------------------------------------------------------
// Finding the item a new one matches
// ---------------------------------------------------------------------------------------------------------------

fn text<'a>(data: &'a ItemData, field: &str) -> &'a str {
    data.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn normalize_title(title: &str) -> Option<String> {
    let norm = alnum_lower(title);
    (norm.chars().count() >= MIN_TITLE_CHARS).then_some(norm)
}

/// The four-digit year in an item's date, in any date format.
fn year_of(data: &ItemData) -> Option<String> {
    let date = text(data, "date");
    let bytes = date.as_bytes();
    (0..bytes.len().saturating_sub(3)).find_map(|i| {
        let digits = bytes[i..i + 4].iter().all(u8::is_ascii_digit);
        let alone = (i == 0 || !bytes[i - 1].is_ascii_digit())
            && bytes.get(i + 4).is_none_or(|b| !b.is_ascii_digit());
        (digits && alone).then(|| date[i..i + 4].to_owned())
    })
}

fn first_creator(data: &ItemData) -> Option<String> {
    let creator = data
        .get("creators")?
        .as_array()?
        .first()?
        .as_object()?;
    let name = creator
        .get("lastName")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| creator.get("name").and_then(Value::as_str))?;
    let norm = alnum_lower(name);
    (!norm.is_empty()).then_some(norm)
}

/// A web address without scheme, `www.`, fragment or trailing slash, for comparing.
fn normalize_url(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let rest = rest.split('#').next().unwrap_or(rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest).trim_end_matches('/');
    (rest.contains('.') && !rest.starts_with('.')).then(|| rest.to_owned())
}

struct TitleEntry {
    key: String,
    year: Option<String>,
    creator: Option<String>,
}

/// The top-level items of one library, indexed by what makes two records the same work.
#[derive(Default)]
struct ItemIndex {
    known: KnownIdentifiers,
    titles: HashMap<String, Vec<TitleEntry>>,
    urls: HashMap<String, String>,
    title_of: HashMap<String, String>,
}

impl ItemIndex {
    fn load(db: &dyn SqlBackend, library_id: i64) -> Self {
        let mut index = Self::default();
        let rows = db
            .query_rows(
                "SELECT key, data FROM items
                 WHERE parent_key IS NULL AND deleted = 0 AND library_id = ?
                   AND item_type NOT IN ('attachment','note','annotation')",
                &[SqlValue::Integer(library_id)],
            )
            .unwrap_or_default();
        for row in rows {
            let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else {
                continue;
            };
            if let Ok(data) = serde_json::from_str::<ItemData>(raw) {
                index.register(key, &data);
            }
        }
        index
    }

    fn register(&mut self, key: &str, data: &ItemData) {
        register_known(&mut self.known, key, data);
        self.title_of
            .insert(key.to_owned(), text(data, "title").to_owned());
        if let Some(norm) = normalize_title(text(data, "title")) {
            self.titles.entry(norm).or_default().push(TitleEntry {
                key: key.to_owned(),
                year: year_of(data),
                creator: first_creator(data),
            });
        }
        if let Some(url) = normalize_url(text(data, "url")) {
            self.urls.entry(url).or_insert_with(|| key.to_owned());
        }
    }

    fn matched(&self, key: &str, matched_on: &'static str) -> ExistingMatch {
        ExistingMatch {
            key: key.to_owned(),
            title: self.title_of.get(key).cloned().unwrap_or_default(),
            matched_on,
        }
    }

    /// An identifier first (DOI, PMID, PMCID, ISBN, arXiv ID), then the web address, then the title. A title counts
    /// only when the year and the first creator do not disagree.
    fn find(&self, data: &ItemData) -> Option<ExistingMatch> {
        let ids = identifiers_of(data);
        let by_identifier = ids
            .doi
            .as_deref()
            .and_then(|v| self.known.doi.get(v))
            .map(|k| (k, "DOI"))
            .or_else(|| {
                ids.pmid
                    .as_deref()
                    .and_then(|v| self.known.pmid.get(v))
                    .map(|k| (k, "PMID"))
            })
            .or_else(|| {
                ids.pmcid
                    .as_deref()
                    .and_then(|v| self.known.pmcid.get(v))
                    .map(|k| (k, "PMCID"))
            })
            .or_else(|| {
                ids.isbns
                    .iter()
                    .find_map(|v| self.known.isbn.get(v))
                    .map(|k| (k, "ISBN"))
            })
            .or_else(|| {
                ids.arxiv
                    .as_deref()
                    .and_then(|v| self.known.arxiv.get(v))
                    .map(|k| (k, "arXiv ID"))
            });
        if let Some((key, on)) = by_identifier {
            return Some(self.matched(key, on));
        }
        if let Some(key) = normalize_url(text(data, "url")).and_then(|u| self.urls.get(&u)) {
            return Some(self.matched(key, "web address"));
        }
        let entries = self.titles.get(&normalize_title(text(data, "title"))?)?;
        let (year, creator) = (year_of(data), first_creator(data));
        let agrees = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        entries
            .iter()
            .find(|e| agrees(&year, &e.year) && agrees(&creator, &e.creator))
            .map(|e| self.matched(&e.key, "title"))
    }
}

/// The translator's attachments of an item, removed from it. Only web addresses to public hosts are kept.
fn take_attachments(item: &mut ItemData) -> Vec<TranslatorAttachment> {
    let Some(Value::Array(list)) = item.remove("attachments") else {
        return Vec::new();
    };
    let mut out: Vec<TranslatorAttachment> = Vec::new();
    for entry in list {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let url = entry
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !is_safe_public_url(url) || out.iter().any(|a| a.url == url) {
            continue;
        }
        let mime = entry
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut attachment = TranslatorAttachment {
            title: entry
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned(),
            url: url.to_owned(),
            mime,
            snapshot: entry
                .get("snapshot")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        if attachment.title.is_empty() {
            attachment.title = if attachment.is_pdf() {
                "Full Text PDF"
            } else if attachment.is_page() {
                "Snapshot"
            } else {
                "Attachment"
            }
            .to_owned();
        }
        out.push(attachment);
    }
    out
}

fn choice_detail(item: &ItemData) -> String {
    let mut parts = Vec::new();
    if let Some(creator) = item
        .get("creators")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(Value::as_object)
    {
        let name = creator
            .get("lastName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| creator.get("name").and_then(Value::as_str));
        if let Some(name) = name {
            parts.push(name.trim().to_owned());
        }
    }
    if let Some(year) = year_of(item) {
        parts.push(year);
    }
    for field in ["publicationTitle", "websiteTitle", "publisher"] {
        let value = text(item, field);
        if !value.is_empty() {
            parts.push(value.to_owned());
            break;
        }
    }
    parts.join(" · ")
}

fn kind_label(kind: IdKind) -> &'static str {
    match kind {
        IdKind::Doi => "DOI",
        IdKind::Pmid => "PMID",
        IdKind::Pmcid => "PMCID",
        IdKind::Arxiv => "arXiv ID",
        IdKind::Isbn => "ISBN",
    }
}

// ---------------------------------------------------------------------------------------------------------------
// One batch of lookups
// ---------------------------------------------------------------------------------------------------------------

/// What one batch of identifier lookups collects while it runs: the library index (loaded on first use), the
/// questions to ask when it is over, and the attachments to save once their items exist.
#[derive(Default)]
pub(super) struct AddItemsRun {
    index: Option<ItemIndex>,
    prompts: Vec<AddItemsPrompt>,
    downloads: Vec<(String, Vec<TranslatorAttachment>)>,
}

/// An item about to be saved, as far as the batch needs it afterwards.
pub(super) struct SavedItemInfo {
    snapshot: ItemData,
    attachments: Vec<TranslatorAttachment>,
}

impl AddItemsRun {
    pub(super) fn has_prompts(&self) -> bool {
        !self.prompts.is_empty()
    }

    /// Whether the web page offered a PDF for this saved item.
    pub(super) fn offers_pdf(&self, key: &str) -> bool {
        self.downloads
            .iter()
            .any(|(k, list)| k == key && list.iter().any(TranslatorAttachment::is_pdf))
    }

    /// Take the translator's attachments off an item before it is saved.
    pub(super) fn begin_item(&mut self, item: &mut ItemData) -> SavedItemInfo {
        let attachments = take_attachments(item);
        SavedItemInfo {
            snapshot: item.clone(),
            attachments,
        }
    }

    /// The item is in the library: later items of the batch are checked against it, and its attachments are queued.
    pub(super) fn item_saved(&mut self, key: &str, info: SavedItemInfo) {
        if let Some(index) = self.index.as_mut() {
            index.register(key, &info.snapshot);
        }
        if !info.attachments.is_empty() {
            self.downloads.push((key.to_owned(), info.attachments));
        }
    }
}

impl AppState {
    /// The dialog's question, when one is open.
    pub fn add_items_dialog(&self) -> Option<&AddItemsDialog> {
        match &self.open_dialog {
            Some(ActiveDialog::AddItems(dialog)) => Some(dialog),
            _ => None,
        }
    }

    /// The item of this library that `data` matches (identifier, web address or title), if any.
    pub fn find_matching_item(&self, data: &Map<String, Value>) -> Option<ExistingMatch> {
        ItemIndex::load(&*self.db, self.library_id).find(data)
    }

    /// Of the items a lookup found, the ones to save right away. An item the library already holds, and a lookup
    /// that returned several items, wait in the batch for the user's answer instead.
    pub(super) fn screen_found_items(
        &mut self,
        items: Vec<ItemData>,
        library_id: i64,
        collection: Option<&str>,
        run: &mut AddItemsRun,
    ) -> Vec<ItemData> {
        let index = run
            .index
            .get_or_insert_with(|| ItemIndex::load(&*self.db, library_id));
        if items.len() > 1 {
            let choices: Vec<AddItemChoice> = items
                .into_iter()
                .filter_map(|mut item| {
                    let title = text(&item, "title").to_owned();
                    if title.is_empty() {
                        return None;
                    }
                    let attachments = take_attachments(&mut item);
                    let existing = index.find(&item);
                    Some(AddItemChoice {
                        detail: choice_detail(&item),
                        selected: existing.is_none(),
                        item,
                        attachments,
                        title,
                        existing,
                    })
                })
                .collect();
            if !choices.is_empty() {
                run.prompts.push(AddItemsPrompt::Choose(ChoosePrompt {
                    choices,
                    library_id,
                    collection: collection.map(str::to_owned),
                }));
            }
            return Vec::new();
        }
        let mut save_now = Vec::new();
        for mut item in items {
            match index.find(&item) {
                Some(existing) => {
                    let attachments = take_attachments(&mut item);
                    run.prompts.push(AddItemsPrompt::Duplicate(DuplicatePrompt {
                        title: text(&item, "title").to_owned(),
                        item,
                        attachments,
                        existing,
                        library_id,
                        collection: collection.map(str::to_owned),
                    }));
                }
                None => save_now.push(item),
            }
        }
        save_now
    }

    /// The batch is over: save the translator attachments of its items and ask the questions it collected.
    pub(super) fn finish_add_items(&mut self, run: AddItemsRun, cx: &mut Context<Self>) {
        let AddItemsRun {
            prompts, downloads, ..
        } = run;
        self.start_attachment_downloads(downloads, cx);
        self.show_add_prompts(prompts, cx);
    }

    fn show_add_prompts(&mut self, mut prompts: Vec<AddItemsPrompt>, cx: &mut Context<Self>) {
        if prompts.is_empty() {
            cx.notify();
            return;
        }
        let prompt = prompts.remove(0);
        self.open_dialog = Some(ActiveDialog::AddItems(AddItemsDialog {
            prompt,
            rest: prompts,
        }));
        cx.notify();
    }

    fn take_add_dialog(&mut self) -> Option<AddItemsDialog> {
        match self.open_dialog.take() {
            Some(ActiveDialog::AddItems(dialog)) => Some(dialog),
            other => {
                self.open_dialog = other;
                None
            }
        }
    }

    fn restore_add_dialog(&mut self, prompt: AddItemsPrompt, rest: Vec<AddItemsPrompt>) {
        self.open_dialog = Some(ActiveDialog::AddItems(AddItemsDialog { prompt, rest }));
    }

    /// "Cancel" on the question on screen: leave that item out and go on to the next question.
    pub fn skip_add_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(AddItemsDialog { rest, .. }) = self.take_add_dialog() {
            self.show_add_prompts(rest, cx);
        }
    }

    /// The answer to "this item is already in your library".
    pub fn answer_duplicate_prompt(&mut self, choice: DuplicateChoice, cx: &mut Context<Self>) {
        let Some(AddItemsDialog { prompt, rest }) = self.take_add_dialog() else {
            return;
        };
        let p = match prompt {
            AddItemsPrompt::Duplicate(p) => p,
            other => {
                self.restore_add_dialog(other, rest);
                return;
            }
        };
        match choice {
            DuplicateChoice::OpenExisting => {
                if !self.reveal_item_sync(&p.existing.key) {
                    self.toast(
                        "Could not find that item",
                        Some(p.existing.title.clone()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
            DuplicateChoice::AddAnyway => {
                self.save_prompt_items(
                    vec![(p.item, p.attachments)],
                    p.library_id,
                    p.collection.as_deref(),
                    cx,
                );
            }
            DuplicateChoice::Skip => {}
        }
        self.show_add_prompts(rest, cx);
    }

    /// Tick or untick one row of the chooser.
    pub fn toggle_add_choice(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(ActiveDialog::AddItems(AddItemsDialog {
            prompt: AddItemsPrompt::Choose(p),
            ..
        })) = &mut self.open_dialog
            && let Some(choice) = p.choices.get_mut(index)
        {
            choice.selected = !choice.selected;
            cx.notify();
        }
    }

    /// "Select all" / "Select none" in the chooser.
    pub fn select_all_add_choices(&mut self, selected: bool, cx: &mut Context<Self>) {
        if let Some(ActiveDialog::AddItems(AddItemsDialog {
            prompt: AddItemsPrompt::Choose(p),
            ..
        })) = &mut self.open_dialog
        {
            for choice in &mut p.choices {
                choice.selected = selected;
            }
            cx.notify();
        }
    }

    /// "Add" in the chooser: save the ticked rows.
    pub fn confirm_add_choices(&mut self, cx: &mut Context<Self>) {
        let Some(AddItemsDialog { prompt, rest }) = self.take_add_dialog() else {
            return;
        };
        let p = match prompt {
            AddItemsPrompt::Choose(p) => p,
            other => {
                self.restore_add_dialog(other, rest);
                return;
            }
        };
        let picked: Vec<(ItemData, Vec<TranslatorAttachment>)> = p
            .choices
            .into_iter()
            .filter(|c| c.selected)
            .map(|c| (c.item, c.attachments))
            .collect();
        self.save_prompt_items(picked, p.library_id, p.collection.as_deref(), cx);
        self.show_add_prompts(rest, cx);
    }

    /// Save a found item. `None` when it has no title or the library refuses it.
    fn save_new_item(
        &self,
        mut item: ItemData,
        library_id: i64,
        collection: Option<&str>,
    ) -> Option<String> {
        if text(&item, "title").is_empty() {
            return None;
        }
        if !self.auto_tag {
            item.remove("tags");
        }
        match collection {
            Some(key) => {
                item.insert("collections".to_owned(), Value::from(vec![key.to_owned()]));
            }
            None => {
                item.remove("collections");
            }
        }
        let detail = create_item(
            &*self.db,
            &item,
            Some(library_id),
            CreateItemOptions::default(),
        )
        .ok()?;
        let key = detail.data.get("key")?.as_str()?.to_owned();
        let _ = index_item(&*self.db, &key);
        Some(key)
    }

    /// Save the items the user agreed to, with their attachments, and report once. Nothing ticked reports
    /// "No items added", since the batch's own summary waited for this answer.
    fn save_prompt_items(
        &mut self,
        items: Vec<(ItemData, Vec<TranslatorAttachment>)>,
        library_id: i64,
        collection: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_library_writable(library_id, cx) {
            return;
        }
        let mut added = Vec::new();
        let mut downloads = Vec::new();
        let mut not_saved = 0usize;
        for (item, attachments) in items {
            match self.save_new_item(item, library_id, collection) {
                Some(key) => {
                    if !attachments.is_empty() {
                        downloads.push((key.clone(), attachments));
                    }
                    added.push(key);
                }
                None => not_saved += 1,
            }
        }
        if !added.is_empty() {
            self.services.acknowledge_db_self_write();
            self.reload_all_sync();
        }
        let title = match added.len() {
            0 => "No items added".to_owned(),
            1 => "Added 1 item".to_owned(),
            n => format!("Added {n} items"),
        };
        let details = (not_saved > 0).then(|| format!("Could not save: {not_saved}"));
        let kind = if added.is_empty() {
            ToastKind::Info
        } else {
            ToastKind::Success
        };
        self.toast(title, details, kind, cx);

        // A PDF the page itself offered replaces the search for one.
        let has_page_pdf: Vec<String> = downloads
            .iter()
            .filter(|job| job.1.iter().any(TranslatorAttachment::is_pdf))
            .map(|job| job.0.clone())
            .collect();
        if self.auto_attach_pdfs {
            let search_for: Vec<String> = added
                .iter()
                .filter(|key| !has_page_pdf.contains(key))
                .cloned()
                .collect();
            for key in search_for {
                self.find_and_attach_pdf_quiet(key, cx);
            }
        }
        self.start_attachment_downloads(downloads, cx);
    }

    // -----------------------------------------------------------------------------------------------------------
    // Translator attachments
    // -----------------------------------------------------------------------------------------------------------

    fn start_attachment_downloads(
        &mut self,
        jobs: Vec<(String, Vec<TranslatorAttachment>)>,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let http: MetadataHttpHook = self
                .metadata_http_hook
                .clone()
                .unwrap_or_else(|| Arc::new(zn_http_fetch::UreqHttpBackend::web()));
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                for (parent_key, attachments) in jobs {
                    for attachment in attachments {
                        let bytes = if attachment.wants_download() {
                            let http = http.clone();
                            let wanted = attachment.clone();
                            cx.background_executor()
                                .spawn(async move { download_attachment(&*http, &wanted) })
                                .await
                        } else {
                            None
                        };
                        if this
                            .update(cx, |st, cx| {
                                st.store_translator_attachment(&parent_key, &attachment, bytes, cx)
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        for (parent_key, attachments) in jobs {
            for attachment in attachments {
                self.store_translator_attachment(&parent_key, &attachment, None, cx);
            }
        }
    }

    /// Store a downloaded file under its item; when there is no file (not downloaded, or the download failed) keep
    /// the address as a link, so nothing the page offered is lost.
    fn store_translator_attachment(
        &mut self,
        parent_key: &str,
        attachment: &TranslatorAttachment,
        bytes: Option<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let stored = bytes
            .as_deref()
            .filter(|b| !b.is_empty())
            .and_then(|b| self.store_downloaded_attachment(parent_key, attachment, b));
        #[cfg(target_arch = "wasm32")]
        let stored: Option<String> = {
            let _ = bytes;
            None
        };
        if stored.is_none() {
            let _ = add_link(
                &*self.db,
                &AddLinkRequest {
                    parent_key: Some(parent_key.to_owned()),
                    url: Some(attachment.url.clone()),
                    title: Some(attachment.title.clone()),
                    ..Default::default()
                },
                None,
            );
        }
        self.services.acknowledge_db_self_write();
        if self.item_children.contains_key(parent_key)
            && let Ok(Some(detail)) = get_item_detail(&*self.db, parent_key)
        {
            self.set_item_children(parent_key, detail.children);
        }
        if self.primary_selected.as_deref() == Some(parent_key) {
            self.load_selected_detail_sync();
        }
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn store_downloaded_attachment(
        &self,
        parent_key: &str,
        attachment: &TranslatorAttachment,
        bytes: &[u8],
    ) -> Option<String> {
        let content_type = if attachment.is_pdf() {
            "application/pdf"
        } else {
            "text/html"
        };
        let db_file = Some(self.db_path.as_str());
        // Downloaded files stay in the library's own storage folder, not in a linked folder.
        let files_config = FilesConfig::default();
        let storage = storage_view_with(&files_config, db_file, None);
        let key = store_web_attachment_with(
            &*self.db,
            &NativeFs,
            db_file,
            Some(&files_config),
            Some(&storage),
            None,
            &StoreOpts {
                parent_key: Some(parent_key),
                collection_key: None,
                bytes,
                url: &attachment.url,
                title: Some(&attachment.title),
                content_type,
                filename: None,
            },
            None,
        )
        .ok()?;
        if attachment.is_pdf() {
            super::fulltext_index::index_attachment(&*self.db, &self.db_path, &key);
        }
        Some(key)
    }

    // -----------------------------------------------------------------------------------------------------------
    // Duplicate Item
    // -----------------------------------------------------------------------------------------------------------

    /// "Duplicate Item": a copy of each top-level item (fields, creators, tags, collections, relations; no
    /// attachments, notes or annotations). The copies are selected afterwards.
    pub fn duplicate_items(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let mut copies: Vec<String> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for key in &keys {
            match zn_connector::additems::duplicate::duplicate_item(
                &*self.db,
                Some(&self.db_path),
                key,
            ) {
                Ok(detail) => {
                    if let Some(copy) = detail.data.get("key").and_then(Value::as_str) {
                        copies.push(copy.to_owned());
                    }
                }
                Err(error) => problems.push(super::core_error_message(&error)),
            }
        }
        if !copies.is_empty() {
            self.services.acknowledge_db_self_write();
            self.reload_all_sync();
            self.reveal_item_sync(&copies[0]);
            if copies.len() > 1 {
                self.selected_keys = copies.clone();
                self.primary_selected = Some(copies[0].clone());
                self.load_selected_detail_sync();
            } else {
                // One copy: its title opens for editing, as in Zotero.
                self.pending_title_edit = Some(copies[0].clone());
            }
        }
        if !problems.is_empty() {
            let title = if keys.len() > 1 {
                "Some items could not be duplicated"
            } else {
                "Could not duplicate the item"
            };
            self.toast(title, Some(problems.join("\n")), ToastKind::Error, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------------------------
    // Create Parent Item
    // -----------------------------------------------------------------------------------------------------------

    /// "Create Parent Item…" on a standalone attachment or note.
    pub fn open_create_parent_dialog(&mut self, item_key: String, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let rows = self
            .db
            .query_rows(
                "SELECT item_type, parent_key, title FROM items WHERE key = ? AND deleted = 0",
                &[SqlValue::Text(item_key.clone())],
            )
            .unwrap_or_default();
        let standalone = rows.first().filter(|row| {
            matches!(row.get_str("item_type"), Some("attachment" | "note"))
                && row.get_str("parent_key").is_none_or(str::is_empty)
        });
        let Some(row) = standalone else {
            self.toast(
                "Only a standalone attachment or note can get a parent item",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        };
        let title = row.get_str("title").unwrap_or("").trim().to_owned();
        self.restore_add_dialog(
            AddItemsPrompt::CreateParent(CreateParentPrompt { item_key, title }),
            Vec::new(),
        );
        cx.notify();
    }

    /// Create the parent from an identifier (DOI, ISBN, PMID, PMCID or arXiv ID) and move the attachment or note
    /// under it. A work that is already in the library becomes the parent instead of a second copy.
    pub fn create_parent_from_identifier(
        &mut self,
        item_key: String,
        text_input: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let parsed = parse_identifiers(text_input);
        let Some(id) = parsed.ids.first().cloned() else {
            self.toast(
                "Not a recognised identifier",
                Some("Enter a DOI, ISBN, PMID, PMCID or arXiv ID.".to_owned()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        if parsed.ids.len() > 1 {
            self.toast("Enter one identifier", None, ToastKind::Error, cx);
            return;
        }
        let using_hook = self.metadata_http_hook.is_some();
        let http: Option<MetadataHttpHook> = self.metadata_http_hook.clone().or_else(|| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                Some(Arc::new(zn_http_fetch::UreqHttpBackend::web()) as MetadataHttpHook)
            }
            #[cfg(target_arch = "wasm32")]
            {
                None
            }
        });
        let Some(http) = http else {
            self.toast(
                "Online lookup is not available in the browser version",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        };
        let net = if using_hook {
            NetOptions {
                timeout_ms: 5_000,
                retries: 0,
                backoff_ms: 0,
            }
        } else {
            NetOptions {
                timeout_ms: 15_000,
                retries: 1,
                backoff_ms: 400,
            }
        };
        if matches!(self.open_dialog, Some(ActiveDialog::AddItems(_))) {
            self.open_dialog = None;
        }
        let progress = self.upsert_toast(None, "Looking up the item…", None, ToastKind::Info, cx);
        let label = format!("{} {}", kind_label(id.kind), id.raw);
        #[cfg(not(target_arch = "wasm32"))]
        {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let lookup = cx
                    .background_executor()
                    .spawn(async move { lookup_identifier(&*http, &id, &net) })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.dismiss_notification(progress, cx);
                    st.finish_parent_lookup(&item_key, &label, lookup, cx);
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let lookup = lookup_identifier(&*http, &id, &net);
            self.dismiss_notification(progress, cx);
            self.finish_parent_lookup(&item_key, &label, lookup, cx);
        }
    }

    fn finish_parent_lookup(
        &mut self,
        item_key: &str,
        label: &str,
        lookup: Result<Option<ItemData>, String>,
        cx: &mut Context<Self>,
    ) {
        match lookup {
            Ok(Some(data)) => match self.adopt_into_new_parent(item_key, data) {
                Ok(_) => {}
                Err(message) => self.toast(
                    "Could not create the parent item",
                    Some(message),
                    ToastKind::Error,
                    cx,
                ),
            },
            Ok(None) => self.toast(
                "No record found",
                Some(format!("Nothing was found for {label}.")),
                ToastKind::Error,
                cx,
            ),
            Err(message) => self.toast(
                "Could not reach the metadata lookup service",
                Some(message),
                ToastKind::Error,
                cx,
            ),
        }
        cx.notify();
    }

    /// Create an empty parent of the chosen item type and move the attachment or note under it.
    pub fn create_parent_of_type(
        &mut self,
        item_key: String,
        item_type: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        if matches!(item_type, "" | "attachment" | "note" | "annotation") {
            self.toast(
                "Choose a regular item type for the parent",
                None,
                ToastKind::Error,
                cx,
            );
            return;
        }
        let mut data = ItemData::new();
        data.insert("itemType".to_owned(), Value::String(item_type.to_owned()));
        if matches!(self.open_dialog, Some(ActiveDialog::AddItems(_))) {
            self.open_dialog = None;
        }
        if let Err(message) = self.adopt_into_new_parent(&item_key, data) {
            self.toast(
                "Could not create the parent item",
                Some(message),
                ToastKind::Error,
                cx,
            );
        }
        cx.notify();
    }

    /// Make `data` the parent of a standalone attachment or note: a library item that matches it is used when there
    /// is one, else a new item is created in the child's library and collections. Returns the parent's key.
    fn adopt_into_new_parent(&mut self, item_key: &str, mut data: ItemData) -> Result<String, String> {
        let library_id = library_of_item(&*self.db, item_key)
            .ok()
            .flatten()
            .unwrap_or(USER_LIBRARY);
        let collections: Vec<String> = self
            .db
            .query_rows(
                "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
                &[SqlValue::Text(item_key.to_owned())],
            )
            .unwrap_or_default()
            .iter()
            .filter_map(|row| row.get_str("collection_key").map(str::to_owned))
            .collect();

        let existing = ItemIndex::load(&*self.db, library_id).find(&data);
        let created = existing.is_none();
        let parent_key = match existing {
            Some(found) => {
                // The child leaves its collections, so the parent joins them: the work stays where it was filed.
                for collection in &collections {
                    let _ = add_items_to_collection(
                        &*self.db,
                        collection,
                        std::slice::from_ref(&found.key),
                    );
                }
                found.key
            }
            None => {
                if !self.auto_tag {
                    data.remove("tags");
                }
                data.insert(
                    "collections".to_owned(),
                    Value::from(collections.clone()),
                );
                let detail = create_item(
                    &*self.db,
                    &data,
                    Some(library_id),
                    CreateItemOptions::default(),
                )
                .map_err(|e| super::core_error_message(&e))?;
                let key = detail
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "The new item has no key".to_owned())?
                    .to_owned();
                let _ = index_item(&*self.db, &key);
                key
            }
        };
        reparent_item(&*self.db, item_key, &parent_key, None)
            .map_err(|e| super::core_error_message(&e))?;
        let _ = index_item(&*self.db, &parent_key);
        self.services.acknowledge_db_self_write();
        self.reload_all_sync();
        self.reveal_item_sync(&parent_key);
        if created {
            // A parent made from scratch opens its title for editing, as in Zotero.
            self.pending_title_edit = Some(parent_key.clone());
        }
        Ok(parent_key)
    }

    // -----------------------------------------------------------------------------------------------------------
    // Retrieve Metadata for PDF
    // -----------------------------------------------------------------------------------------------------------

    /// When the work a PDF was recognised as is already in the library, put the PDF under that item instead of
    /// creating a second one. Returns the item's key and title, or `None` when nothing matches.
    pub(super) fn attach_pdf_to_matching_item(
        &mut self,
        pdf_key: &str,
        library_id: i64,
        collections: &[String],
        has_non_regular_parent: bool,
        data: &ItemData,
    ) -> Option<(String, String)> {
        let found = ItemIndex::load(&*self.db, library_id).find(data)?;
        if found.key == pdf_key {
            return None;
        }
        if has_non_regular_parent {
            let _ = self.db.execute(
                "UPDATE items SET parent_key = NULL WHERE key = ?",
                &[SqlValue::Text(pdf_key.to_owned())],
            );
        }
        reparent_item(&*self.db, pdf_key, &found.key, None).ok()?;
        for collection in collections {
            let _ = add_items_to_collection(&*self.db, collection, std::slice::from_ref(&found.key));
        }
        let _ = index_item(&*self.db, &found.key);
        self.services.acknowledge_db_self_write();
        Some((found.key, found.title))
    }
}

fn lookup_identifier(
    http: &dyn HttpBackend,
    id: &ParsedId,
    net: &NetOptions,
) -> Result<Option<ItemData>, String> {
    fetch_by_identifier(http, id, None, net).map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn download_attachment(http: &dyn HttpBackend, attachment: &TranslatorAttachment) -> Option<Vec<u8>> {
    let accept = if attachment.is_pdf() {
        "application/pdf"
    } else {
        "text/html,application/xhtml+xml"
    };
    // The web client enforces its response size limit while it reads the body.
    let response = http
        .send(HttpRequest {
            method: "GET".to_owned(),
            url: attachment.url.clone(),
            headers: BTreeMap::from([("Accept".to_owned(), accept.to_owned())]),
            body: None,
            timeout_ms: None,
        })
        .ok()?;
    if response.status != 200 || response.body.is_empty() {
        return None;
    }
    if attachment.is_pdf() && !response.body.starts_with(b"%PDF-") {
        return None;
    }
    Some(response.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(value: Value) -> ItemData {
        value.as_object().expect("an object").clone()
    }

    fn index_with(items: &[(&str, Value)]) -> ItemIndex {
        let mut index = ItemIndex::default();
        for (key, value) in items {
            index.register(key, &item(value.clone()));
        }
        index
    }

    #[test]
    fn years_are_found_in_any_date_format_and_not_inside_longer_numbers() {
        let year = |date: &str| year_of(&item(json!({ "date": date })));
        assert_eq!(year("2021-03-04").as_deref(), Some("2021"));
        assert_eq!(year("March 4, 2021").as_deref(), Some("2021"));
        assert_eq!(year("4/3/1999").as_deref(), Some("1999"));
        assert_eq!(year("12345"), None);
        assert_eq!(year(""), None);
    }

    #[test]
    fn web_addresses_compare_without_scheme_www_fragment_or_trailing_slash() {
        assert_eq!(
            normalize_url("HTTPS://www.Example.org/a/b/#top"),
            normalize_url("http://example.org/a/b")
        );
        assert_eq!(normalize_url("doi.org/10.1/x"), None);
        assert_eq!(normalize_url("https://localhost"), None);
    }

    #[test]
    fn an_identifier_beats_the_title_and_names_what_matched() {
        let index = index_with(&[(
            "AAAA1111",
            json!({ "itemType": "journalArticle", "title": "Deep Residual Learning", "DOI": "10.1109/cvpr.2016.90",
                    "date": "2016" }),
        )]);
        let found = index
            .find(&item(json!({ "title": "A different title entirely", "DOI": "https://doi.org/10.1109/CVPR.2016.90" })))
            .expect("the DOI matches");
        assert_eq!((found.key.as_str(), found.matched_on), ("AAAA1111", "DOI"));
        assert_eq!(found.title, "Deep Residual Learning");

        let book = index_with(&[("BBBB2222", json!({ "itemType": "book", "title": "Some Book", "ISBN": "9780134685991" }))]);
        let by_isbn = book
            .find(&item(json!({ "title": "Other", "ISBN": "978-0-13-468599-1" })))
            .expect("the ISBN matches");
        assert_eq!(by_isbn.matched_on, "ISBN");
    }

    #[test]
    fn a_title_matches_only_when_year_and_first_creator_do_not_disagree() {
        let index = index_with(&[(
            "CCCC3333",
            json!({ "itemType": "journalArticle", "title": "Attention Is All You Need", "date": "2017-06-12",
                    "creators": [{ "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" }] }),
        )]);
        let candidate = |title: &str, date: &str, last: &str| {
            item(json!({ "title": title, "date": date,
                         "creators": [{ "creatorType": "author", "firstName": "X", "lastName": last }] }))
        };
        // Case, punctuation and spacing do not matter.
        let found = index
            .find(&candidate("attention is all you need.", "2017", "Vaswani"))
            .expect("same title, year and creator");
        assert_eq!(found.matched_on, "title");
        // Another year or another first author is another work.
        assert!(index.find(&candidate("Attention Is All You Need", "2019", "Vaswani")).is_none());
        assert!(index.find(&candidate("Attention Is All You Need", "2017", "Smith")).is_none());
        // A missing year or creator does not rule a match out.
        assert!(index.find(&item(json!({ "title": "Attention Is All You Need" }))).is_some());
        // Short titles are too generic to match on.
        let short = index_with(&[("DDDD4444", json!({ "itemType": "webpage", "title": "Home" }))]);
        assert!(short.find(&item(json!({ "title": "Home" }))).is_none());
    }

    #[test]
    fn the_same_web_address_is_the_same_page() {
        let index = index_with(&[(
            "EEEE5555",
            json!({ "itemType": "webpage", "title": "Rust Blog", "url": "https://blog.rust-lang.org/" }),
        )]);
        let found = index
            .find(&item(json!({ "title": "Another title", "url": "http://www.blog.rust-lang.org" })))
            .expect("the address matches");
        assert_eq!(found.matched_on, "web address");
    }

    #[test]
    fn translator_attachments_are_taken_off_the_item_and_unsafe_addresses_are_dropped() {
        let mut data = item(json!({
            "title": "A page",
            "attachments": [
                { "title": "", "url": "https://example.org/paper.pdf", "mimeType": "application/pdf; charset=binary" },
                { "title": "Page", "url": "https://example.org/", "mimeType": "text/html", "snapshot": false },
                { "title": "Dup", "url": "https://example.org/paper.pdf", "mimeType": "application/pdf" },
                { "title": "Local", "url": "http://127.0.0.1/secret.pdf", "mimeType": "application/pdf" },
                { "title": "Script", "url": "javascript:alert(1)" }
            ]
        }));
        let attachments = take_attachments(&mut data);
        assert!(!data.contains_key("attachments"));
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].title, "Full Text PDF");
        assert_eq!(attachments[0].mime, "application/pdf");
        assert!(attachments[0].wants_download());
        // A page whose translator said "no snapshot" keeps only its address.
        assert!(!attachments[1].wants_download());
    }

    #[test]
    fn a_pdf_is_recognised_by_its_address_when_the_translator_gave_no_content_type() {
        let attachment = TranslatorAttachment {
            title: "x".into(),
            url: "https://example.org/files/Paper.PDF?download=1".into(),
            mime: String::new(),
            snapshot: true,
        };
        assert!(attachment.is_pdf());
    }
}
