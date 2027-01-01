//! Off-UI-thread PDF metadata retrieval for standalone PDF attachments.
//!
//! Reads cached full-text or extracts the PDF text layer off the UI thread, scans for
//! identifiers (DOI first, then ISBN, then arXiv ID), fetches bibliographic metadata through
//! `zn-connector` (with OpenAlex DOI fallback), creates the parent item in the same library
//! and collections, and moves the PDF attachment under it.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value, json};
use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlValue};
use zn_connector::additems::api::reparent_item;
use zn_connector::additems::identifiers::IdKind;
use zn_connector::additems::sources::{extract_pdf_identifiers, fetch_by_identifier};
use zn_connector::references::sources::{NetOptions, encode_uri_component};
use zn_db::db::attachments::get_attachment_with_base;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_db::db::libraries::USER_LIBRARY;

use crate::types::{PdfMetadataProgress, ToastKind};

use super::{AppState, locate_stored_attachment_file};

/// Stand-in for outbound HTTP requests when retrieving PDF metadata (tests only).
pub type MetadataHttpHook = Arc<dyn HttpBackend + Send + Sync>;

/// Browser WASM callback registered by `zn-gpui-web` to delegate PDF metadata retrieval through
/// the extension bridge / Desktop HTTP when sync Rust HTTP is unavailable in WASM.
#[cfg(target_arch = "wasm32")]
pub type WebRetrieveMetadataHook = fn(&[String]) -> bool;

#[cfg(target_arch = "wasm32")]
static WEB_RETRIEVE_METADATA_HOOK: std::sync::Mutex<Option<WebRetrieveMetadataHook>> =
    std::sync::Mutex::new(None);

/// Register the browser WASM metadata-retrieval delegate (called once by `zn-gpui-web`).
#[cfg(target_arch = "wasm32")]
pub fn register_web_retrieve_metadata_hook(hook: WebRetrieveMetadataHook) {
    *WEB_RETRIEVE_METADATA_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
}

#[cfg(target_arch = "wasm32")]
pub type WebRetrieveMetadataFromChildHook = fn(&str, &str) -> bool;

#[cfg(target_arch = "wasm32")]
static WEB_RETRIEVE_METADATA_FROM_CHILD_HOOK: std::sync::Mutex<
    Option<WebRetrieveMetadataFromChildHook>,
> = std::sync::Mutex::new(None);

/// Register the browser WASM delegate for retrieving metadata from a child PDF onto a sparse parent.
#[cfg(target_arch = "wasm32")]
pub fn register_web_retrieve_metadata_from_child_hook(hook: WebRetrieveMetadataFromChildHook) {
    *WEB_RETRIEVE_METADATA_FROM_CHILD_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
}

const PDF_HEAD_CHARS: usize = 20_000;

struct PdfRowInfo {
    library_id: i64,
    title: String,
    filename: Option<String>,
    has_non_regular_parent: bool,
}

pub(super) struct PdfLookupInput {
    pub(super) key: String,
    pub(super) title: String,
    pub(super) library_id: i64,
    pub(super) collections: Vec<String>,
    pub(super) cached_text: Option<String>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) file_path: Option<String>,
    pub(super) has_non_regular_parent: bool,
}

pub(super) struct PdfLookupOutput {
    pub(super) result: Result<Map<String, Value>, String>,
}

fn is_pdf_hint(content_type: &str, path: &str, filename: &str) -> bool {
    content_type.to_ascii_lowercase().contains("pdf")
        || path.to_ascii_lowercase().ends_with(".pdf")
        || filename.to_ascii_lowercase().ends_with(".pdf")
}

fn inspect_retrievable_pdf(db: &dyn SqlBackend, key: &str) -> Option<PdfRowInfo> {
    let rows = db
        .query_rows(
            "SELECT i.item_type, i.parent_key, i.library_id, i.title,
                    p.item_type AS parent_type, p.deleted AS parent_deleted,
                    a.content_type, a.path,
                    json_extract(i.data, '$.contentType') AS data_ct,
                    json_extract(i.data, '$.filename') AS filename
             FROM items i
             LEFT JOIN attachments a ON a.item_key = i.key
             LEFT JOIN items p ON p.key = i.parent_key
             WHERE i.key = ? AND i.deleted = 0",
            &[SqlValue::Text(key.to_owned())],
        )
        .ok()?;
    let row = rows.first()?;
    if row.get_str("item_type") != Some("attachment") {
        return None;
    }

    let parent_key = row
        .get_str("parent_key")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_non_regular_parent = if parent_key.is_some() {
        let parent_deleted = row.get_i64("parent_deleted").unwrap_or(0) != 0;
        let parent_is_regular = row.get_str("parent_type").is_some_and(|pt| {
            !parent_deleted && !matches!(pt, "attachment" | "note" | "annotation")
        });
        if parent_is_regular {
            return None;
        }
        true
    } else {
        false
    };

    let ct = row
        .get_str("content_type")
        .or_else(|| row.get_str("data_ct"))
        .unwrap_or("");
    let path = row.get_str("path").unwrap_or("");
    let filename = row
        .get_str("filename")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if !is_pdf_hint(ct, path, filename.as_deref().unwrap_or("")) {
        return None;
    }

    Some(PdfRowInfo {
        library_id: row.get_i64("library_id").unwrap_or(USER_LIBRARY),
        title: row.get_str("title").unwrap_or("").trim().to_owned(),
        filename,
        has_non_regular_parent,
    })
}

fn fetch_openalex_doi_fallback(
    http: &dyn HttpBackend,
    doi: &str,
    timeout_ms: u64,
) -> Option<Map<String, Value>> {
    let encoded = encode_uri_component(doi);
    let url = format!("https://api.openalex.org/works/https://doi.org/{encoded}");
    let mut headers = BTreeMap::new();
    headers.insert("Accept".to_owned(), "application/json".to_owned());
    let resp = http
        .send(HttpRequest {
            method: "GET".to_owned(),
            url,
            headers,
            body: None,
            timeout_ms: Some(timeout_ms),
        })
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let work: Value = serde_json::from_slice(&resp.body).ok()?;
    let title = work
        .get("display_name")
        .or_else(|| work.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let mut item = Map::new();
    let item_type = match work.get("type").and_then(Value::as_str).unwrap_or("") {
        "book" | "monograph" => "book",
        "book-chapter" => "bookSection",
        "proceedings-article" => "conferencePaper",
        "dissertation" => "thesis",
        "report" => "report",
        "preprint" => "preprint",
        "dataset" => "dataset",
        _ => "journalArticle",
    };
    item.insert("itemType".to_owned(), json!(item_type));
    item.insert("title".to_owned(), json!(title));
    item.insert("DOI".to_owned(), json!(doi));

    let mut creators = Vec::new();
    if let Some(authorships) = work.get("authorships").and_then(Value::as_array) {
        for auth in authorships {
            if let Some(name) = auth
                .pointer("/author/display_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some((first, last)) = name.rsplit_once(' ') {
                    creators.push(json!({
                        "creatorType": "author",
                        "firstName": first.trim(),
                        "lastName": last.trim(),
                    }));
                } else {
                    creators.push(json!({
                        "creatorType": "author",
                        "name": name,
                    }));
                }
            }
        }
    }
    if !creators.is_empty() {
        item.insert("creators".to_owned(), Value::Array(creators));
    }
    if let Some(date) = work.get("publication_date").and_then(Value::as_str) {
        item.insert("date".to_owned(), json!(date));
    } else if let Some(year) = work.get("publication_year").and_then(Value::as_i64) {
        item.insert("date".to_owned(), json!(year.to_string()));
    }
    if let Some(venue) = work
        .pointer("/primary_location/source/display_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        item.insert("publicationTitle".to_owned(), json!(venue));
    }
    Some(item)
}

/// The text layer of the PDF file on disk (its first `PDF_HEAD_CHARS` characters), or what to tell the user.
#[cfg(not(target_arch = "wasm32"))]
fn read_pdf_file_text(input: &PdfLookupInput) -> Result<String, String> {
    let Some(path) = input.file_path.as_deref().filter(|p| !p.trim().is_empty()) else {
        return Err("Could not find this PDF file on disk".to_owned());
    };
    let bytes = std::fs::read(path).map_err(|_| "Could not read this PDF file".to_owned())?;
    zn_search::extract::pdf_hayro::extract_pdf_text(&bytes, None, Some(PDF_HEAD_CHARS))
        .map(|res| res.text)
        .map_err(|error| {
            if error.to_string().to_ascii_lowercase().contains("encrypted") {
                "This PDF is password-protected".to_owned()
            } else {
                "Could not read text from this PDF".to_owned()
            }
        })
}

pub(super) fn lookup_one_pdf_off_ui(
    input: &PdfLookupInput,
    http: Option<&(dyn HttpBackend + Send + Sync)>,
    net: &NetOptions,
) -> PdfLookupOutput {
    let cached = input
        .cached_text
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let cached_has_identifier = cached.is_some_and(|text| {
        let head: String = text.chars().take(PDF_HEAD_CHARS).collect();
        !extract_pdf_identifiers(&head).is_empty()
    });
    let full_text = match cached {
        Some(cached) if cached_has_identifier => cached.to_owned(),
        // The saved text has no identifier: the file may say more (the saved text can be partial). When the
        // file cannot be read, the saved text is all there is.
        _ => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                match read_pdf_file_text(input) {
                    Ok(text) => text,
                    Err(message) => match cached {
                        Some(cached) => cached.to_owned(),
                        None => return PdfLookupOutput { result: Err(message) },
                    },
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                match cached {
                    Some(cached) => cached.to_owned(),
                    None => {
                        return PdfLookupOutput {
                            result: Err(
                                "Reading PDF files is not available in the browser version"
                                    .to_owned(),
                            ),
                        };
                    }
                }
            }
        }
    };

    let head: String = full_text.chars().take(PDF_HEAD_CHARS).collect();
    if head.trim().is_empty() {
        return PdfLookupOutput {
            result: Err("This PDF has no readable text".to_owned()),
        };
    }

    let candidates = extract_pdf_identifiers(&head);
    if candidates.is_empty() {
        return PdfLookupOutput {
            result: Err("No DOI or ISBN found in this PDF".to_owned()),
        };
    }

    let Some(http) = http else {
        return PdfLookupOutput {
            result: Err(
                "Online metadata lookup is not available in the browser version".to_owned(),
            ),
        };
    };

    let mut had_network_error = false;
    for cand in &candidates {
        match fetch_by_identifier(http, cand, None, net) {
            Ok(Some(item_map)) => {
                return PdfLookupOutput {
                    result: Ok(item_map),
                };
            }
            Ok(None) => {
                if cand.kind == IdKind::Doi {
                    if let Some(oa_item) =
                        fetch_openalex_doi_fallback(http, &cand.id, net.timeout_ms)
                    {
                        return PdfLookupOutput {
                            result: Ok(oa_item),
                        };
                    }
                }
            }
            Err(_) => {
                had_network_error = true;
            }
        }
    }

    let err = if had_network_error {
        "Could not reach the metadata lookup service".to_owned()
    } else {
        "No metadata found for the identifier in this PDF".to_owned()
    };
    PdfLookupOutput {
        result: Err(err),
    }
}

impl AppState {
    /// Returns `true` when `key` is a standalone PDF attachment (or a PDF attachment with no
    /// active regular parent item).
    pub fn is_retrievable_pdf_attachment(&self, key: &str) -> bool {
        inspect_retrievable_pdf(&*self.db, key).is_some()
    }

    /// Returns the first non-deleted child PDF attachment key when `key` is a sparse `document` or
    /// `webpage` (or untitled item) that has no DOI, ISBN, or creators yet, so users can retrieve
    /// full bibliographic metadata from its attached PDF in one click.
    pub fn retrievable_pdf_for_sparse_parent(&self, key: &str) -> Option<String> {
        let rows = self
            .db
            .query_rows(
                "SELECT item_type, title, data FROM items WHERE key = ? AND deleted = 0",
                &[SqlValue::Text(key.to_owned())],
            )
            .ok()?;
        let row = rows.first()?;
        let item_type = row.get_str("item_type").unwrap_or("");
        if matches!(item_type, "attachment" | "note" | "annotation") {
            return None;
        }
        let title = row.get_str("title").unwrap_or("").trim();
        let untitled = title.is_empty()
            || title.eq_ignore_ascii_case("(untitled)")
            || title.eq_ignore_ascii_case("untitled")
            || title.eq_ignore_ascii_case("pdf document");
        let is_sparse_type = matches!(item_type, "document" | "webpage");
        if !is_sparse_type && !untitled {
            return None;
        }
        let data_json = row.get_str("data").unwrap_or("{}");
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(data_json) {
            let has_doi = map
                .get("DOI")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_isbn = map
                .get("ISBN")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_creators = map
                .get("creators")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if !untitled && (has_doi || has_isbn || has_creators) {
                return None;
            }
        }
        let att_rows = self
            .db
            .query_rows(
                "SELECT i.key, a.content_type, a.path,
                        json_extract(i.data, '$.contentType') AS data_ct,
                        json_extract(i.data, '$.filename') AS filename
                 FROM items i
                 LEFT JOIN attachments a ON a.item_key = i.key
                 WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0
                 ORDER BY i.key",
                &[SqlValue::Text(key.to_owned())],
            )
            .ok()?;
        for att in att_rows {
            let ct = att
                .get_str("content_type")
                .or_else(|| att.get_str("data_ct"))
                .unwrap_or("");
            let path = att.get_str("path").unwrap_or("");
            let filename = att.get_str("filename").unwrap_or("");
            if is_pdf_hint(ct, path, filename)
                && let Some(att_key) = att.get_str("key").map(str::trim).filter(|s| !s.is_empty())
            {
                return Some(att_key.to_owned());
            }
        }
        None
    }

    /// Look up metadata from a child PDF attachment (`attachment_key`) and update its existing
    /// parent item (`parent_key`) in place.
    pub fn retrieve_metadata_from_child_pdf(
        &mut self,
        parent_key: String,
        attachment_key: String,
        cx: &mut Context<Self>,
    ) {
        // Before the write guard: in the extension's library tab this copy is read-only, and the
        // browser hook does the write in the real library.
        #[cfg(target_arch = "wasm32")]
        if self.metadata_http_hook.is_none() {
            let hook = *WEB_RETRIEVE_METADATA_FROM_CHILD_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(dispatch) = hook {
                if dispatch(&parent_key, &attachment_key) {
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastRetrievingPdfMeta).to_string(), None, ToastKind::Info, cx);
                    return;
                }
            }
        }
        if !self.guard_writable(cx) {
            return;
        }

        let cached_text = self
            .db
            .query_rows(
                "SELECT content FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(attachment_key.clone())],
            )
            .ok()
            .and_then(|rows| {
                rows.first()
                    .and_then(|r| r.get_str("content").map(str::to_owned))
            });
        let att_path = get_attachment_with_base(
            &*self.db,
            &attachment_key,
            self.attachments_base_dir.as_deref(),
        )
        .ok()
        .flatten()
        .and_then(|a| a.path)
        .filter(|p| !p.trim().is_empty());
        let file_path = att_path
            .filter(|p| std::path::Path::new(p).exists())
            .or_else(|| locate_stored_attachment_file(&self.db_path, &attachment_key, None));

        let input = PdfLookupInput {
            key: attachment_key,
            title: String::new(),
            library_id: USER_LIBRARY,
            collections: Vec::new(),
            cached_text,
            file_path,
            has_non_regular_parent: false,
        };
        let (http, net) = self.metadata_http_client();
        let progress_toast_id = self.upsert_toast(
            None,
            "Retrieving metadata from PDF…".to_owned(),
            None,
            ToastKind::Info,
            cx,
        );

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let job = cx.background_executor().spawn(async move {
                lookup_one_pdf_off_ui(&input, http.as_deref(), &net)
            });
            let output = job.await;
            let _ = this.update(cx, |st, cx| {
                match output.result {
                    Ok(mut item_map) => {
                        let resolved_title = item_map
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        item_map.remove("key");
                        item_map.remove("version");
                        item_map.remove("collections");
                        match zn_db::db::items::patch_item(&*st.db, &parent_key, &item_map) {
                            Ok(_) => {
                                st.reindex_item(&parent_key);
                                st.services.acknowledge_db_self_write();
                                st.record_cannot_undo(zn_i18n::MsgId::ItemMenuRetrieveMetadataFromPdf, std::slice::from_ref(&parent_key));
                                st.reload_all_sync();
                                st.upsert_toast(
                                    Some(progress_toast_id),
                                    "Retrieved metadata from PDF".to_owned(),
                                    resolved_title,
                                    ToastKind::Success,
                                    cx,
                                );
                            }
                            Err(e) => {
                                st.upsert_toast(
                                    Some(progress_toast_id),
                                    "Could not update item metadata".to_owned(),
                                    Some(e.to_string()),
                                    ToastKind::Error,
                                    cx,
                                );
                            }
                        }
                    }
                    Err(msg) => {
                        st.upsert_toast(
                            Some(progress_toast_id),
                            "Could not retrieve metadata from PDF".to_owned(),
                            Some(msg),
                            ToastKind::Info,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn collect_pdf_lookup_inputs(&self, keys: &[String]) -> Vec<PdfLookupInput> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for key in keys {
            if !seen.insert(key.clone()) {
                continue;
            }
            let Some(info) = inspect_retrievable_pdf(&*self.db, key) else {
                continue;
            };
            let collections: Vec<String> = self
                .db
                .query_rows(
                    "SELECT collection_key FROM collection_items WHERE item_key = ?",
                    &[SqlValue::Text(key.clone())],
                )
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
                .collect();
            let cached_text = self
                .db
                .query_rows(
                    "SELECT content FROM fulltext WHERE attachment_key = ?",
                    &[SqlValue::Text(key.clone())],
                )
                .ok()
                .and_then(|rows| {
                    rows.first()
                        .and_then(|r| r.get_str("content").map(str::to_owned))
                })
                .filter(|s| !s.trim().is_empty());

            let att =
                get_attachment_with_base(&*self.db, key, self.attachments_base_dir.as_deref())
                    .ok()
                    .flatten();
            let mut file_path = att
                .as_ref()
                .and_then(|a| a.path.clone())
                .filter(|p| !p.trim().is_empty());
            #[cfg(not(target_arch = "wasm32"))]
            let file_missing = file_path
                .as_deref()
                .is_none_or(|p| !std::path::Path::new(p).exists());
            #[cfg(target_arch = "wasm32")]
            let file_missing = file_path.is_none();
            if file_missing {
                if let Some(found) =
                    locate_stored_attachment_file(&self.db_path, key, info.filename.as_deref())
                {
                    file_path = Some(found);
                }
            }

            out.push(PdfLookupInput {
                key: key.clone(),
                title: info.title,
                library_id: info.library_id,
                collections,
                cached_text,
                file_path,
                has_non_regular_parent: info.has_non_regular_parent,
            });
        }
        out
    }

    pub(super) fn metadata_http_client(&self) -> (Option<MetadataHttpHook>, NetOptions) {
        let using_hook = self.metadata_http_hook.is_some();
        let http: Option<MetadataHttpHook> = if let Some(ref hook) = self.metadata_http_hook {
            Some(Arc::clone(hook))
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                Some(Arc::new(zn_http_fetch::UreqHttpBackend::web()))
            }
            #[cfg(target_arch = "wasm32")]
            {
                None
            }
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
        (http, net)
    }

    pub(super) fn apply_pdf_metadata_result(
        &mut self,
        input: &PdfLookupInput,
        output: PdfLookupOutput,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        cx: &mut Context<Self>,
    ) -> Result<(String, String), String> {
        let res = self.apply_pdf_metadata_result_sync(input, output)?;
        #[cfg(not(target_arch = "wasm32"))]
        self.queue_attachment_index(vec![input.key.clone()], cx);
        Ok(res)
    }

    pub(super) fn apply_pdf_metadata_result_sync(
        &mut self,
        input: &PdfLookupInput,
        output: PdfLookupOutput,
    ) -> Result<(String, String), String> {
        let mut data = output.result?;
        data.entry("itemType".to_owned())
            .or_insert_with(|| Value::String("journalArticle".to_owned()));
        // The work may already be in the library: the PDF then goes under that item.
        if let Some(existing) = self.attach_pdf_to_matching_item(
            &input.key,
            input.library_id,
            &input.collections,
            input.has_non_regular_parent,
            &data,
        ) {
            return Ok(existing);
        }
        if !self.auto_tag {
            data.remove("tags");
        }
        if !input.collections.is_empty() {
            data.insert(
                "collections".to_owned(),
                Value::Array(
                    input
                        .collections
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }

        let created = create_item(
            &*self.db,
            &data,
            Some(input.library_id),
            CreateItemOptions::default(),
        )
        .map_err(|_| "Could not save the new item".to_owned())?;
        let parent_key = created
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if parent_key.is_empty() {
            return Err("Could not save the new item".to_owned());
        }
        let parent_title = created
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();

        if input.has_non_regular_parent {
            let _ = self.db.execute(
                "UPDATE items SET parent_key = NULL WHERE key = ?",
                &[SqlValue::Text(input.key.clone())],
            );
        }
        if let Err(err) = reparent_item(&*self.db, &input.key, &parent_key, None) {
            return Err(format!("Could not move PDF under new item: {err}"));
        }
        self.reindex_item(&input.key);
        self.services.acknowledge_db_self_write();
        self.items_changed([&parent_key, &input.key]);
        Ok((parent_key, parent_title))
    }

    /// Look up metadata for one or more standalone PDF attachments off the UI thread, creating
    /// parent items in the same library and collections and moving each PDF under its parent.
    pub fn retrieve_metadata_for_pdfs(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        // Before the write guard: in the extension's library tab this copy is read-only, and the
        // browser hook does the write in the real library.
        #[cfg(target_arch = "wasm32")]
        if self.metadata_http_hook.is_none() {
            let hook = *WEB_RETRIEVE_METADATA_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(dispatch) = hook {
                let att_keys: Vec<String> = self
                    .collect_pdf_lookup_inputs(&keys)
                    .into_iter()
                    .map(|i| i.key)
                    .collect();
                if !att_keys.is_empty() && dispatch(&att_keys) {
                    let title = if att_keys.len() == 1 {
                        "Retrieving metadata for PDF…".to_owned()
                    } else {
                        format!("Retrieving metadata for {} PDFs…", att_keys.len())
                    };
                    self.toast(title, None, ToastKind::Info, cx);
                    return;
                }
            }
        }
        if !self.guard_writable(cx) {
            return;
        }
        let inputs = self.collect_pdf_lookup_inputs(&keys);
        if inputs.is_empty() {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastNoStandalonePdfs).to_string(), None, ToastKind::Info, cx);
            return;
        }

        let total = inputs.len();
        let (http, net) = self.metadata_http_client();

        let first_title = inputs[0].title.clone();
        self.pdf_metadata_progress = PdfMetadataProgress {
            active: true,
            total,
            completed: 0,
            found: 0,
            failed: 0,
            current_title: first_title.clone(),
        };
        let progress_title = if total == 1 {
            "Retrieving metadata for PDF…".to_owned()
        } else {
            format!("Retrieving metadata (1 of {total} PDFs)…")
        };
        let progress_desc = (!first_title.is_empty()).then_some(first_title);
        let progress_toast_id =
            self.upsert_toast(None, progress_title, progress_desc, ToastKind::Info, cx);

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut found = 0usize;
            let mut failed = 0usize;
            let mut first_error: Option<String> = None;
            let mut last_parent: Option<(String, String, String)> = None;

            for (idx, input) in inputs.into_iter().enumerate() {
                if total > 1 {
                    let step_title = format!("Retrieving metadata ({} of {total} PDFs)…", idx + 1);
                    let step_desc = (!input.title.is_empty()).then_some(input.title.clone());
                    let cur_title = input.title.clone();
                    let _ = this.update(cx, |st, cx| {
                        st.pdf_metadata_progress.current_title = cur_title;
                        st.upsert_toast(
                            Some(progress_toast_id),
                            step_title,
                            step_desc,
                            ToastKind::Info,
                            cx,
                        );
                    });
                }

                let http_bg = http.clone();
                let net_bg = net.clone();
                let job = cx.background_executor().spawn(async move {
                    let out = lookup_one_pdf_off_ui(&input, http_bg.as_deref(), &net_bg);
                    (input, out)
                });
                let (input, output) = job.await;

                let mut applied_res: Result<(String, String), String> =
                    Err("Metadata lookup cancelled".to_owned());
                let updated = this.update(cx, |st, cx| {
                    applied_res = st.apply_pdf_metadata_result(&input, output, cx);
                    st.pdf_metadata_progress.completed += 1;
                    match &applied_res {
                        Ok((parent_key, _)) => {
                            st.record_cannot_undo(zn_i18n::MsgId::ItemMenuRetrieveMetadata, std::slice::from_ref(parent_key));
                            st.pdf_metadata_progress.found += 1;
                            st.reload_all_sync();
                            if st.primary_selected.as_deref() == Some(input.key.as_str()) {
                                st.selected_keys = vec![parent_key.clone()];
                                st.primary_selected = Some(parent_key.clone());
                                st.load_selected_detail_sync();
                            }
                        }
                        Err(_) => {
                            st.pdf_metadata_progress.failed += 1;
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }

                match applied_res {
                    Ok((parent_key, parent_title)) => {
                        found += 1;
                        last_parent = Some((input.key, parent_key, parent_title));
                    }
                    Err(err) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }

            let _ = this.update(cx, |st, cx| {
                st.pdf_metadata_progress.active = false;
                st.pdf_metadata_progress.current_title.clear();
                // The finished progress row leaves the tray too; the summary toast below replaces it.
                st.dismiss_notification(progress_toast_id, cx);

                if found > 0 {
                    if let Some((_att_key, parent_key, parent_title)) = last_parent {
                        if total == 1 {
                            st.selected_keys = vec![parent_key.clone()];
                            st.primary_selected = Some(parent_key);
                            st.load_selected_detail_sync();
                            let desc = (!parent_title.is_empty()).then_some(parent_title);
                            st.toast(zn_i18n::t(zn_i18n::MsgId::ToastFoundPdfMeta).to_string(), desc, ToastKind::Success, cx);
                        } else {
                            let desc = if failed > 0 { first_error } else { None };
                            st.toast(
                                zn_i18n::tf(zn_i18n::MsgId::ToastFoundPdfMetaOfTotal, &[("found", zn_i18n::Arg::Int(found as i64)), ("total", zn_i18n::Arg::Int(total as i64))]),
                                desc,
                                ToastKind::Success,
                                cx,
                            );
                        }
                    }
                } else {
                    let reason = first_error
                        .unwrap_or_else(|| "No DOI or ISBN found in this PDF".to_owned());
                    if total == 1 {
                        st.toast(reason, None, ToastKind::Info, cx);
                    } else {
                        st.toast(
                            zn_i18n::tf(zn_i18n::MsgId::ToastFoundPdfMetaZeroOfTotal, &[("total", zn_i18n::Arg::Int(total as i64))]),
                            Some(reason),
                            ToastKind::Info,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }
}
