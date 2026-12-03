//! Find and store open-access PDFs as children of library items.

use gpui::Context;

use super::AppState;

impl AppState {
    pub fn find_and_attach_pdf(&mut self, parent_key: String, cx: &mut Context<Self>) {
        self.find_and_attach_pdfs(vec![parent_key], true, cx);
    }

    /// Attach a PDF without showing a toast. The caller owns any summary.
    pub fn find_and_attach_pdf_quiet(&mut self, parent_key: String, cx: &mut Context<Self>) {
        self.find_and_attach_pdfs(vec![parent_key], false, cx);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn find_and_attach_pdfs(
        &mut self,
        _keys: Vec<String>,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if show_toast {
            self.toast(
                "Find Full Text is not available in the browser version",
                None,
                crate::types::ToastKind::Info,
                cx,
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::FullTextPdfFinder;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlRow, SqlValue};
    use zn_connector::connector::attachments::{StoreOpts, store_web_attachment_with};
    use zn_db::db::items::get_item_detail;
    use zn_db::db::libraries::get_library;
    use zn_db::files::storage::{FilesConfig, NativeFs, storage_view_with};
    use zn_services::{FullTextMatch, UreqHttpBackend, find_open_access_pdf_with};

    use crate::types::ToastKind;

    use super::AppState;

    /// Replaces only lookup. The PDF still downloads through the native HTTP client.
    pub type FullTextPdfFinder = Arc<
        dyn Fn(Option<&str>, &str, Option<&str>) -> anyhow::Result<FullTextMatch> + Send + Sync,
    >;

    const PDF_MIME: &str = "application/pdf";
    const ALREADY_ATTACHED: &str = "This item already has a PDF attachment";
    type AttachError = (&'static str, ToastKind);

    // Read the actual parent's permissions and children. Repeat after the download because
    // another action can add a PDF, move the item, or remove access while we wait.
    fn inspect_parent(db: &dyn SqlBackend, key: &str) -> Result<Option<SqlRow>, AttachError> {
        let item_error = ("Could not read the item", ToastKind::Error);
        let parent = db
            .query_rows(
                "SELECT p.library_id, p.title, json_extract(p.data, '$.DOI') AS doi,
                        json_extract(p.data, '$.url') AS url,
                        EXISTS (
                            SELECT 1 FROM items i LEFT JOIN attachments a ON a.item_key = i.key
                            WHERE i.parent_key = p.key AND i.deleted = 0 AND i.item_type = 'attachment'
                              AND (lower(a.content_type) = 'application/pdf'
                                   OR lower(json_extract(i.data, '$.contentType')) = 'application/pdf'
                                   OR lower(a.path) LIKE '%.pdf'
                                   OR lower(json_extract(i.data, '$.filename')) LIKE '%.pdf')
                        ) AS has_pdf
                 FROM items p
                 WHERE p.key = ? AND p.deleted = 0 AND coalesce(p.parent_key, '') = ''
                   AND p.item_type NOT IN ('attachment', 'note', 'annotation')",
                &[SqlValue::Text(key.to_owned())],
            )
            .map_err(|_| ("Could not read the item", ToastKind::Error))?
            .into_iter()
            .next()
            .ok_or(("This item is not available for PDF attachments", ToastKind::Info))?;
        let library_id = parent.get_i64("library_id").ok_or(item_error)?;
        let library = get_library(db, library_id)
            .map_err(|_| ("Could not read the library", ToastKind::Error))?
            .ok_or(("This library is no longer available", ToastKind::Error))?;
        if !library.editable || library.removed {
            return Err(("This library is read-only", ToastKind::Error));
        }
        if !library.files_editable {
            return Err(("This library does not allow file changes", ToastKind::Error));
        }
        Ok((parent.get_i64("has_pdf") == Some(0)).then_some(parent))
    }

    fn download_pdf(
        http: &UreqHttpBackend,
        finder: Option<&FullTextPdfFinder>,
        item: &SqlRow,
    ) -> Result<(String, Vec<u8>), AttachError> {
        let doi = item.get_str("doi");
        let title = item.get_str("title").unwrap_or("");
        let url = item.get_str("url");
        let found = match finder {
            Some(find) => find(doi, title, url),
            None => find_open_access_pdf_with(http, doi, title, url),
        }
        .map_err(|_| ("Could not look up an open-access PDF", ToastKind::Error))?;
        let url = found
            .pdf_url
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            .ok_or(("No open-access PDF found", ToastKind::Info))?;

        // The web client enforces its 64 MiB response limit while reading the body.
        let response = http
            .send(HttpRequest {
                method: "GET".to_owned(),
                url: url.clone(),
                headers: BTreeMap::from([("Accept".to_owned(), PDF_MIME.to_owned())]),
                body: None,
                timeout_ms: None,
            })
            .map_err(|_| ("Could not download the PDF", ToastKind::Error))?;
        if response.status != 200 {
            return Err(("The website did not send the full PDF", ToastKind::Error));
        }
        if !response.body.starts_with(b"%PDF-") {
            return Err(("The downloaded file is not a PDF", ToastKind::Error));
        }
        Ok((url, response.body))
    }

    impl AppState {
        fn store_fulltext_pdf(
            &mut self,
            parent_key: &str,
            url: &str,
            bytes: &[u8],
        ) -> Result<bool, AttachError> {
            if inspect_parent(&*self.db, parent_key)?.is_none() {
                return Ok(false);
            }

            let db_file = Some(self.db_path.as_str());
            // Keep downloaded PDFs in the library's own storage, not in a linked folder.
            let files_config = FilesConfig::default();
            let storage = storage_view_with(&files_config, db_file, None);
            store_web_attachment_with(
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
                    url,
                    title: Some("Full Text PDF"),
                    content_type: PDF_MIME,
                    filename: None,
                },
                None,
            )
            .map_err(|_| ("Could not save the PDF in this library", ToastKind::Error))?;
            self.services.acknowledge_db_self_write();
            if let Some(children) = self.item_children.get_mut(parent_key)
                && let Ok(Some(detail)) = get_item_detail(&*self.db, parent_key)
            {
                *children = detail.children;
            }
            Ok(true)
        }

        pub(in crate::backend) fn find_and_attach_pdfs(
            &mut self,
            keys: Vec<String>,
            show_toast: bool,
            cx: &mut Context<Self>,
        ) {
            if show_toast {
                cx.notify();
            }
            let finder = self.fulltext_pdf_finder.clone();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let http = UreqHttpBackend::web();
                let total = keys.len();
                let mut added = 0;
                let mut first_issue = None;
                for key in keys {
                    let Ok(parent) = this.update(cx, |st, _| inspect_parent(&*st.db, &key)) else {
                        return;
                    };
                    let result = match parent {
                        Ok(Some(parent)) => {
                            let http = http.clone();
                            let finder = finder.clone();
                            let downloaded = cx
                                .background_executor()
                                .spawn(async move { download_pdf(&http, finder.as_ref(), &parent) })
                                .await;
                            match downloaded {
                                Ok((url, bytes)) => {
                                    let Ok(saved) = this.update(cx, |st, _| {
                                        st.store_fulltext_pdf(&key, &url, &bytes)
                                    }) else {
                                        return;
                                    };
                                    saved
                                }
                                Err(err) => Err(err),
                            }
                        }
                        Ok(None) => Ok(false),
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(true) => added += 1,
                        Ok(false) => {
                            first_issue.get_or_insert((ALREADY_ATTACHED, ToastKind::Info));
                        }
                        Err(err) => {
                            first_issue.get_or_insert(err);
                        }
                    }
                }

                let _ = this.update(cx, |st, cx| {
                    if added > 0 {
                        st.reload_items_sync();
                        st.load_selected_detail_sync();
                        cx.notify();
                    }
                    if show_toast {
                        let (issue, kind) =
                            first_issue.unwrap_or(("No items selected", ToastKind::Info));
                        if total > 1 {
                            st.toast(
                                format!("Added PDFs to {added} of {total} items"),
                                (added < total).then(|| issue.to_owned()),
                                if added > 0 { ToastKind::Success } else { kind },
                                cx,
                            );
                        } else if added == 1 {
                            st.toast("PDF added", None, ToastKind::Success, cx);
                        } else {
                            st.toast(issue, None, kind, cx);
                        }
                    }
                });
            })
            .detach();
        }
    }
}
