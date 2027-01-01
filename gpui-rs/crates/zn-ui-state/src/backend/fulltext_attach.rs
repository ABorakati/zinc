//! Find and store open-access or library-access PDFs as children of library items.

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

    pub fn set_fulltext_institution(
        &mut self,
        institution: Option<zn_http_fetch::fulltext_sources::InstitutionSettings>,
        cx: &mut Context<Self>,
    ) {
        self.fulltext_settings.institution = institution;
        self.item_pane_changed();
        self.save_prefs_now();
        cx.notify();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn has_institutional_access(&self) -> bool {
        false
    }

    #[cfg(target_arch = "wasm32")]
    pub fn open_institution_sign_in(&mut self, cx: &mut Context<Self>) {
        self.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastLibSignInNoBrowser).to_string(),
            None,
            crate::types::ToastKind::Info,
            cx,
        );
    }

    #[cfg(target_arch = "wasm32")]
    pub fn is_standalone_sign_in_tab(&self, _tab_id: &str) -> bool {
        false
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
                zn_i18n::t(zn_i18n::MsgId::ToastFindFulltextNoBrowser).to_string(),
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
pub(super) use native::InstitutionalPdfState;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    use gpui::{AsyncApp, Context, WeakEntity};
    use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlRow, SqlValue};
    use zn_connector::connector::attachments::{StoreOpts, store_web_attachment_with};
    use zn_connector::references::ids::normalize_doi;
    use zn_db::db::items::get_item_detail;
    use zn_db::db::libraries::get_library;
    use zn_db::files::storage::{FilesConfig, NativeFs, storage_view_with};
    use zn_http_fetch::fulltext_finder::{
        InstitutionalPdf, download_open_access_pdf, find_institutional_pdf,
        institutional_access_landing_url, institutional_pdf_url, institutional_sign_in_warmup_url,
        resolve_doi_landing,
    };
    use zn_http_fetch::fulltext_sources::{FullTextSettings, InstitutionSettings};
    use zn_http_fetch::proxies::ProxyConfig;
    use zn_http_fetch::{FullTextMatch, UreqHttpBackend};

    use crate::types::{ActiveTab, ReaderTabInfo, ToastKind};

    use super::AppState;

    /// Replaces only lookup. The PDF still downloads through the native HTTP client.
    pub type FullTextPdfFinder = Arc<
        dyn Fn(Option<&str>, &str, Option<&str>) -> anyhow::Result<FullTextMatch> + Send + Sync,
    >;

    const PDF_MIME: &str = "application/pdf";
    const ALREADY_ATTACHED: &str = "This item already has a PDF attachment";
    const NEEDS_SIGN_IN: &str = "Library sign-in required";
    const SIGN_IN_HINT: &str = "Choose “Find PDF via library sign-in” from the item menu.";
    type AttachError = (&'static str, ToastKind);

    #[derive(Default)]
    pub(in crate::backend) struct InstitutionalPdfState {
        /// Keep discovered publisher pages for DOI-only items that need a sign-in.
        publisher_pages: HashMap<String, String>,
        tab_urls: HashMap<String, String>,
        next_tab: u64,
    }

    impl InstitutionalPdfState {
        pub(in crate::backend) fn remove_tab(&mut self, id: &str) {
            self.tab_urls.remove(id);
        }

        fn parent_for_tab<'a>(&self, tabs: &'a [ReaderTabInfo], id: &str) -> Option<&'a str> {
            if !self.tab_urls.contains_key(id) {
                return None;
            }
            tabs.iter()
                .find(|tab| tab.id == id)
                .map(|tab| tab.item_key.as_str())
        }
    }

    enum PdfLookup {
        Found {
            public_url: Option<String>,
            bytes: Vec<u8>,
        },
        NeedsSignIn(Option<String>),
    }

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

    fn lookup_pdf(
        http: &UreqHttpBackend,
        finder: Option<&FullTextPdfFinder>,
        proxy: &ProxyConfig,
        institution: Option<&InstitutionSettings>,
        settings: &FullTextSettings,
        item: &SqlRow,
    ) -> Result<PdfLookup, AttachError> {
        let doi = item.get_str("doi");
        let title = item.get_str("title").unwrap_or("");
        let url = item.get_str("url");
        let not_found = ("No open-access PDF found", ToastKind::Info);
        let (found, open_access) = if let Some(find) = finder {
            let found = find(doi, title, url);
            let download = match &found {
                Ok(m) => m
                    .pdf_url
                    .as_deref()
                    .filter(|url| is_http_url(url))
                    .ok_or(not_found)
                    .and_then(|url| download_open_pdf(http, url)),
                Err(_) => Err(("Could not look up an open-access PDF", ToastKind::Error)),
            };
            (found, download)
        } else {
            let (matched, bytes) = download_open_access_pdf(settings, doi, title, url);
            let download = bytes.map(|bytes| PdfLookup::Found {
                public_url: matched.pdf_url.clone(),
                bytes,
            }).ok_or(not_found);
            (Ok(matched), download)
        };
        let issue = match open_access {
            Ok(pdf) => return Ok(pdf),
            Err(issue) => issue,
        };
        let has_proxy = proxy.enabled && !proxy.proxies.is_empty();
        if !has_proxy && institution.is_none() {
            return Err(issue);
        }
        let mut landing = found.ok().and_then(|m| m.landing_url);
        let mut proxied =
            institutional_access_landing_url(proxy, institution, doi, url, landing.as_deref());
        // A DOI-only item can have a publisher rule even when the DOI resolver has none.
        if proxied.is_none()
            && finder.is_none()
            && let Some(page) = doi.and_then(resolve_doi_landing)
        {
            proxied = institutional_access_landing_url(proxy, institution, doi, url, Some(&page));
            landing = Some(page);
        }
        let Some(proxied) = proxied else {
            return Err(issue);
        };
        match find_institutional_pdf(proxy, &proxied) {
            Ok(InstitutionalPdf::Found { bytes }) => Ok(PdfLookup::Found {
                public_url: None,
                bytes,
            }),
            Ok(InstitutionalPdf::NeedsSignIn) => Ok(PdfLookup::NeedsSignIn(landing)),
            Ok(InstitutionalPdf::NotFound) => Err(issue),
            Err(_) => Err((
                "Could not check for a PDF through your library",
                ToastKind::Error,
            )),
        }
    }

    fn is_http_url(url: &str) -> bool {
        url.starts_with("https://") || url.starts_with("http://")
    }

    fn download_open_pdf(http: &UreqHttpBackend, url: &str) -> Result<PdfLookup, AttachError> {
        // The web client enforces its 64 MiB response limit while reading the body.
        let response = http
            .send(HttpRequest {
                method: "GET".to_owned(),
                url: url.to_owned(),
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
        Ok(PdfLookup::Found {
            public_url: Some(url.to_owned()),
            bytes: response.body,
        })
    }

    impl AppState {
        pub fn has_institutional_access(&self) -> bool {
            self.fulltext_settings.configured_institution().is_some()
                || (self.proxy_config().enabled && !self.proxy_config().proxies.is_empty())
        }

        pub fn open_institution_sign_in(&mut self, cx: &mut Context<Self>) {
            let Some(url) = institutional_sign_in_warmup_url(
                self.proxy_config(),
                self.fulltext_settings.configured_institution(),
            ) else {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastSetupProxyFirst).to_string(),
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            };
            const PORTAL_TAB_ID: &str = "library-sign-in:portal";
            let title = self
                .fulltext_settings
                .configured_institution()
                .map(|inst| inst.name.trim())
                .filter(|name| !name.is_empty())
                .map(|name| format!("Library sign-in — {name}"))
                .unwrap_or_else(|| "Library sign-in".to_owned());
            self.institutional_pdf
                .tab_urls
                .insert(PORTAL_TAB_ID.to_owned(), url);
            if let Some(existing) = self.reader_tabs.iter_mut().find(|t| t.id == PORTAL_TAB_ID) {
                existing.title = title;
            } else {
                self.reader_tabs.push(ReaderTabInfo {
                    id: PORTAL_TAB_ID.to_owned(),
                    item_key: String::new(),
                    title,
                    file_path: None,
                    content_type: String::new(),
                });
            }
            self.settings_open = false;
            self.active_tab = ActiveTab::Reader(PORTAL_TAB_ID.to_owned());
            cx.notify();
        }

        pub fn is_standalone_sign_in_tab(&self, tab_id: &str) -> bool {
            self.institutional_pdf.tab_urls.contains_key(tab_id)
                && self
                    .reader_tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .is_some_and(|tab| tab.item_key.is_empty())
        }

        fn proxied_item_page(&self, key: &str, item: &SqlRow) -> Option<String> {
            institutional_access_landing_url(
                self.proxy_config(),
                self.fulltext_settings.configured_institution(),
                item.get_str("doi"),
                item.get_str("url"),
                self.institutional_pdf
                    .publisher_pages
                    .get(key)
                    .map(String::as_str),
            )
        }

        pub fn can_find_pdf_via_library(&self, key: &str) -> bool {
            self.has_institutional_access()
                && inspect_parent(&*self.db, key)
                    .ok()
                    .flatten()
                    .is_some_and(|item| self.proxied_item_page(key, &item).is_some())
        }

        pub fn find_pdf_via_library(&mut self, key: &str, cx: &mut Context<Self>) {
            let parent = match inspect_parent(&*self.db, key) {
                Ok(Some(parent)) => parent,
                Ok(None) => {
                    self.toast(ALREADY_ATTACHED, None, ToastKind::Info, cx);
                    return;
                }
                Err((issue, kind)) => {
                    self.toast(issue, None, kind, cx);
                    return;
                }
            };
            let Some(url) = self.proxied_item_page(key, &parent) else {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastNoProxyMatchesItem).to_string(),
                    None,
                    ToastKind::Info,
                    cx,
                );
                return;
            };
            if let Some(tab) = self.reader_tabs.iter().find(|tab| {
                tab.item_key == key && self.institutional_pdf.tab_urls.contains_key(&tab.id)
            }) {
                self.active_tab = ActiveTab::Reader(tab.id.clone());
                cx.notify();
                return;
            }
            self.institutional_pdf.next_tab += 1;
            let id = format!("library-pdf:{}", self.institutional_pdf.next_tab);
            self.institutional_pdf.tab_urls.insert(id.clone(), url);
            self.reader_tabs.push(ReaderTabInfo {
                id: id.clone(),
                item_key: key.to_owned(),
                title: parent
                    .get_str("title")
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or("Library sign-in")
                    .to_owned(),
                file_path: None,
                content_type: String::new(),
            });
            self.active_tab = ActiveTab::Reader(id);
            cx.notify();
        }

        pub fn institutional_sign_in_url(&self, tab_id: &str) -> Option<&str> {
            self.institutional_pdf
                .tab_urls
                .get(tab_id)
                .map(String::as_str)
        }

        pub fn institutional_pdf_url(&self, url: &str) -> Option<String> {
            institutional_pdf_url(self.proxy_config(), url)
        }

        pub fn finish_institutional_pdf(
            &mut self,
            tab_id: &str,
            _url: &str,
            bytes: &[u8],
            cx: &mut Context<Self>,
        ) {
            let Some(key) = self
                .institutional_pdf
                .parent_for_tab(&self.reader_tabs, tab_id)
            else {
                return;
            };
            if key.is_empty() {
                return;
            }
            let key = key.to_owned();
            match self.store_fulltext_pdf(&key, None, bytes, cx) {
                Ok(true) => {
                    self.items_changed([&key]);
                    self.reload_changed_items_sync();
                    self.load_selected_detail_sync();
                    self.close_reader_tab(tab_id, cx);
                    self.toast(zn_i18n::t(zn_i18n::MsgId::ToastPdfAdded).to_string(), None, ToastKind::Success, cx);
                }
                Ok(false) => {
                    self.close_reader_tab(tab_id, cx);
                    self.toast(ALREADY_ATTACHED, None, ToastKind::Info, cx);
                }
                Err((issue, kind)) => self.toast(issue, None, kind, cx),
            }
        }

        fn store_fulltext_pdf(
            &mut self,
            parent_key: &str,
            public_url: Option<&str>,
            bytes: &[u8],
            cx: &mut Context<Self>,
        ) -> Result<bool, AttachError> {
            let Some(parent) = inspect_parent(&*self.db, parent_key)? else {
                return Ok(false);
            };
            if !bytes.starts_with(b"%PDF-") {
                return Err(("The downloaded file is not a PDF", ToastKind::Error));
            }
            // Do not record a proxy or signed download URL in a library that may sync.
            let doi_url;
            let url = match public_url.or_else(|| parent.get_str("url").filter(|u| is_http_url(u)))
            {
                Some(url) => url,
                None => {
                    doi_url = parent
                        .get_str("doi")
                        .and_then(normalize_doi)
                        .map(|doi| format!("https://doi.org/{doi}"));
                    doi_url.as_deref().unwrap_or_default()
                }
            };

            let db_file = Some(self.db_path.as_str());
            // Keep downloaded PDFs in the library's own storage, not in a linked folder.
            let files_config = FilesConfig::default();
            let storage = storage_view_with(&files_config, db_file, None);
            let attachment_key = store_web_attachment_with(
                &*self.db,
                &NativeFs,
                db_file,
                Some(&files_config),
                Some(&storage),
                None,
                &StoreOpts {
                    parent_key: Some(parent_key),
                    library_id: None,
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
            self.queue_pdf_thumb_prewarm(attachment_key.as_str());
            self.queue_attachment_index(vec![attachment_key], cx);
            self.institutional_pdf.publisher_pages.remove(parent_key);
            self.services.acknowledge_db_self_write();
            self.items_changed([parent_key]);
            if self.item_children.contains_key(parent_key)
                && let Ok(Some(detail)) = get_item_detail(&*self.db, parent_key)
            {
                self.set_item_children(parent_key, detail.children);
            }
            Ok(true)
        }

        pub(in crate::backend) fn find_and_attach_pdfs(
            &mut self,
            keys: Vec<String>,
            show_toast: bool,
            cx: &mut Context<Self>,
        ) {
            let progress = show_toast.then(|| self.upsert_toast(
                None, "Looking for PDFs…", Some(format!("0 of {} items", keys.len())), ToastKind::Info, cx,
            ));
            let finder = self.fulltext_pdf_finder.clone();
            let settings = Arc::new(self.fulltext_settings.clone());
            let proxy = Arc::new(self.proxy_config().clone());
            let institution = self.fulltext_settings.configured_institution().cloned();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let http = UreqHttpBackend::web();
                let total = keys.len();
                let mut added = 0;
                let mut added_keys: Vec<String> = Vec::new();
                let mut first_issue = None;
                let mut needs_sign_in = false;
                for (index, key) in keys.into_iter().enumerate() {
                    if let Some(id) = progress {
                        let _ = this.update(cx, |st, cx| {
                            st.upsert_toast(Some(id), "Looking for PDFs…", Some(format!("{} of {total} items", index + 1)), ToastKind::Info, cx);
                        });
                    }
                    let Ok(parent) = this.update(cx, |st, _| inspect_parent(&*st.db, &key)) else {
                        return;
                    };
                    let result = match parent {
                        Ok(Some(parent)) => {
                            let http = http.clone();
                            let finder = finder.clone();
                            let settings = Arc::clone(&settings);
                            let proxy = Arc::clone(&proxy);
                            let institution = institution.clone();
                            let downloaded = cx
                                .background_executor()
                                .spawn(async move {
                                    lookup_pdf(
                                        &http,
                                        finder.as_ref(),
                                        &proxy,
                                        institution.as_ref(),
                                        &settings,
                                        &parent,
                                    )
                                })
                                .await;
                            match downloaded {
                                Ok(PdfLookup::Found { public_url, bytes }) => {
                                    let Ok(saved) = this.update(cx, |st, cx| {
                                        st.store_fulltext_pdf(&key, public_url.as_deref(), &bytes, cx)
                                    }) else {
                                        return;
                                    };
                                    saved
                                }
                                Ok(PdfLookup::NeedsSignIn(landing)) => {
                                    needs_sign_in = true;
                                    if let Some(page) = landing {
                                        let _ = this.update(cx, |st, _| {
                                            st.institutional_pdf.publisher_pages.insert(key, page);
                                            st.item_pane_changed();
                                        });
                                    }
                                    continue;
                                }
                                Err(err) => Err(err),
                            }
                        }
                        Ok(None) => Ok(false),
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(true) => {
                            added += 1;
                            added_keys.push(key.clone());
                        }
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
                    }
                    if !added_keys.is_empty() {
                        st.auto_organize_new_attachments(added_keys, cx);
                    }
                    if added > 0 || needs_sign_in {
                        cx.notify();
                    }
                    if show_toast {
                        if let Some(id) = progress {
                            st.dismiss_notification(id, cx);
                        }
                        let (issue, kind) = if needs_sign_in {
                            (NEEDS_SIGN_IN, ToastKind::Info)
                        } else {
                            first_issue.unwrap_or(("No items selected", ToastKind::Info))
                        };
                        if total > 1 {
                            st.toast(
                                zn_i18n::tf(zn_i18n::MsgId::ToastAddedPdfsOfTotal, &[("added", zn_i18n::Arg::Int(added as i64)), ("total", zn_i18n::Arg::Int(total as i64))]),
                                (added < total).then(|| {
                                    if needs_sign_in {
                                        format!("{NEEDS_SIGN_IN}. {SIGN_IN_HINT}")
                                    } else {
                                        issue.to_owned()
                                    }
                                }),
                                if added > 0 { ToastKind::Success } else { kind },
                                cx,
                            );
                        } else if added == 1 {
                            st.toast(zn_i18n::t(zn_i18n::MsgId::ToastPdfAdded).to_string(), None, ToastKind::Success, cx);
                        } else {
                            st.toast(
                                issue,
                                needs_sign_in.then(|| SIGN_IN_HINT.to_owned()),
                                kind,
                                cx,
                            );
                        }
                    }
                });
            })
            .detach();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn download_targets_only_its_open_sign_in_tab() {
            let mut state = InstitutionalPdfState::default();
            let tab = |id: &str, item_key: &str| ReaderTabInfo {
                id: id.into(),
                item_key: item_key.into(),
                title: String::new(),
                file_path: None,
                content_type: String::new(),
            };
            let tabs = [
                tab("reader", "OTHER"),
                tab("sign-in-1", "ONE"),
                tab("sign-in-2", "TWO"),
            ];
            for id in ["sign-in-1", "sign-in-2", "not-open"] {
                state
                    .tab_urls
                    .insert(id.into(), "https://example.org/".into());
            }
            assert_eq!(state.parent_for_tab(&tabs, "sign-in-2"), Some("TWO"));
            assert_eq!(state.parent_for_tab(&tabs, "sign-in-1"), Some("ONE"));
            assert_eq!(state.parent_for_tab(&tabs, "reader"), None);
            assert_eq!(state.parent_for_tab(&tabs, "not-open"), None);
            state.remove_tab("sign-in-1");
            assert_eq!(state.parent_for_tab(&tabs, "sign-in-1"), None);
        }
    }
}
