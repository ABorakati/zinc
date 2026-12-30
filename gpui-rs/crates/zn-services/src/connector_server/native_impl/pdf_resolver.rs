//! `POST /connector/saveAttachmentFromResolver`: the Zotero Connector asks for an open-access PDF
//! when the page it saved had none, or when the browser could not download it.

use super::*;
use zn_connector::connector::attachments::{StoreOpts, store_web_attachment_with};
use zn_connector::references::ids::item_doi;
use zn_http_fetch::fulltext_finder::download_open_access_pdf;

pub(super) const PATH: &str = "/connector/saveAttachmentFromResolver";

pub(super) struct FoundPdf {
    url: String,
    bytes: Vec<u8>,
}

/// Looks for the PDF of a DOI, title and page address.
type Find<'a> = dyn Fn(&FullTextSettings, Option<&str>, &str, Option<&str>) -> Option<FoundPdf> + 'a;

pub(super) fn find_on_the_web(
    settings: &FullTextSettings,
    doi: Option<&str>,
    title: &str,
    url: Option<&str>,
) -> Option<FoundPdf> {
    if is_offline_env() {
        return None;
    }
    let (found, bytes) = download_open_access_pdf(settings, doi, title, url);
    Some(FoundPdf {
        url: found.pdf_url?,
        bytes: bytes?,
    })
}

/// Searches without a database lock, and takes the writer only to store what was found.
pub(super) fn serve(shared: &ServerShared, req: &ApiRequest, find: &Find<'_>) -> ApiResponse {
    let found = saved_item(shared, req).and_then(|item| {
        let text = |name: &str| item.get(name).and_then(Value::as_str);
        find(
            &shared.ui_selection.fulltext_settings(),
            item_doi(&item).as_deref(),
            text("title").unwrap_or(""),
            text("url"),
        )
    });
    let store = |db: &dyn SqlBackend, parent_key: &str| -> CoreResult<Option<String>> {
        let Some(pdf) = found.as_ref().filter(|_| takes_pdf(db, parent_key)) else {
            return Ok(None);
        };
        store_web_attachment_with(
            db,
            &NativeFs,
            shared.db_path.as_deref(),
            None,
            None,
            None,
            &StoreOpts {
                parent_key: Some(parent_key),
                collection_key: None,
                bytes: &pdf.bytes,
                url: &pdf.url,
                title: Some("Full Text PDF"),
                content_type: "application/pdf",
                filename: None,
            },
            None,
        )
        .map(Some)
        .inspect_err(|e| log::warn!("zn-services: could not store the PDF that was found: {e}"))
    };

    let db = lock_ignoring_poison(&shared.writer);
    // Held until the event for the window is queued, like the other requests that save.
    let _self_write = shared.ui_selection.begin_self_write();
    let state = shared.ui_selection.connector_state();
    let rev = state.get_rev();
    let ctx = ConnectorCtx {
        db: &*db,
        fs: &NativeFs,
        http: &DisabledHttpBackend,
        state,
        sessions: shared.sessions.as_ref(),
        db_file: shared.db_path.as_deref(),
        storage_cfg: None,
        files_cfg: None,
        zotero_base: None,
        styles_dir: None,
        clock: None,
        extra_integration_origins: None,
        find_full_text: Some(&store),
        recognize: None,
    };
    let res = route_connector_api(&ctx, req)
        .unwrap_or_else(|| json_resp(404, &json!({ "error": "not found" })));
    if state.get_rev() != rev
        && let Ok(mut queue) = shared.events.lock()
    {
        queue.push(ConnectorEvent::SavedItemsUpdated);
    }
    zn_zport::index::with_cors(
        res,
        zn_zport::index::allowed_cors_origin(req, PATH).as_deref(),
    )
}

/// The item that the request's session saved, if it can still take a PDF.
fn saved_item(shared: &ServerShared, req: &ApiRequest) -> Option<Map<String, Value>> {
    let body: Value = serde_json::from_slice(req.body.as_deref()?).ok()?;
    let session = shared.sessions.get(body.get("sessionID")?.as_str()?)?;
    let key = lock_ignoring_poison(&session)
        .get_item(body.get("itemID")?.as_str()?)?
        .to_owned();
    let db = lock_ignoring_poison(shared.selection_reader.as_ref().unwrap_or(&shared.writer));
    if !takes_pdf(&*db, &key) {
        return None;
    }
    get_item_detail(&*db, &key).ok()?.map(|item| item.data)
}

/// Whether the item is still in the library and has no PDF. Asked again after the search, which
/// takes long enough to remove the item or to add a PDF by hand.
fn takes_pdf(db: &dyn SqlBackend, key: &str) -> bool {
    db.query_rows(
        "SELECT 1 FROM items p WHERE p.key = ? AND p.deleted = 0 AND NOT EXISTS (
             SELECT 1 FROM items i JOIN attachments a ON a.item_key = i.key
             WHERE i.parent_key = p.key AND i.deleted = 0
               AND (lower(a.content_type) = 'application/pdf' OR lower(a.path) LIKE '%.pdf'))",
        &[SqlValue::Text(key.to_owned())],
    )
    .is_ok_and(|rows| !rows.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDF: &[u8] = b"%PDF-1.4\n%%EOF\n";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-pdf-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn shared(dir: &Path) -> ServerShared {
        let path = dir.join("library.sqlite").to_string_lossy().into_owned();
        let writer = RusqliteBackend::open_library(&path).unwrap();
        ServerShared {
            ui_selection: Arc::new(UiSelectionState::new()),
            sessions: Arc::new(SessionManager::default()),
            events: Arc::default(),
            selection_reader: open_reader(&path).map(Mutex::new),
            reader_path: Some(path.clone()),
            ref_updates: Arc::new(crate::mcp_ref_updates::ServiceReferenceUpdater::public_web(
                Some(path.clone()),
            )),
            db_path: Some(path),
            writer: Mutex::new(writer),
            mcp_add_busy: AtomicBool::new(false),
            mcp_ref_update_busy: AtomicBool::new(false),
        }
    }

    fn post(path: &str, body: Value) -> ApiRequest {
        ApiRequest {
            method: "POST".to_owned(),
            path: path.to_owned(),
            headers: BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            query: BTreeMap::new(),
            body: Some(body.to_string().into_bytes()),
        }
    }

    /// Saves a paper as the Connector does and gives its key.
    fn save_paper(shared: &ServerShared, session: &str) -> String {
        let req = post(
            "/connector/saveItems",
            json!({ "sessionID": session, "uri": "https://example.org/a", "items": [{
                "id": "c1", "itemType": "journalArticle", "title": "Plateaus",
                "DOI": "10.1234/plateaus", "url": "https://example.org/a", "attachments": [],
            }] }),
        );
        let res = handle_save_items(
            &*lock_ignoring_poison(&shared.writer),
            shared.db_path.as_deref(),
            &shared.ui_selection,
            &shared.sessions,
            &shared.events,
            &UreqHttpBackend::web(),
            &req,
        );
        assert_eq!(res.status, 201);
        lock_ignoring_poison(&shared.events).clear();
        let saved = shared.sessions.get(session).unwrap();
        lock_ignoring_poison(&saved).get_item("c1").unwrap().to_owned()
    }

    fn resolve(shared: &ServerShared, session: &str, find: &Find<'_>) -> ApiResponse {
        serve(shared, &post(PATH, json!({ "sessionID": session, "itemID": "c1" })), find)
    }

    fn found() -> Option<FoundPdf> {
        Some(FoundPdf {
            url: "https://repository.example/plateaus.pdf".to_owned(),
            bytes: PDF.to_vec(),
        })
    }

    fn pdf_paths(shared: &ServerShared, parent: &str) -> Vec<String> {
        lock_ignoring_poison(&shared.writer)
            .query_rows(
                "SELECT a.path FROM items i JOIN attachments a ON a.item_key = i.key
                 WHERE i.parent_key = ? AND i.deleted = 0",
                &[SqlValue::Text(parent.to_owned())],
            )
            .unwrap()
            .iter()
            .map(|row| row.get_str("path").unwrap_or("").to_owned())
            .collect()
    }

    fn trash(shared: &ServerShared, key: &str) {
        lock_ignoring_poison(&shared.writer)
            .execute(
                "UPDATE items SET deleted = 1 WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap();
    }

    #[test]
    fn a_pdf_the_browser_could_not_download_is_found_and_attached() {
        let dir = TempDir::new("found");
        let shared = shared(&dir.0);
        shared.ui_selection.set_fulltext_settings(FullTextSettings {
            unpaywall_email: "me@example.org".to_owned(),
            ..FullTextSettings::default()
        });
        let key = save_paper(&shared, "s1");
        let res = resolve(&shared, "s1", &|settings, doi, title, url| {
            assert!(shared.writer.try_lock().is_ok(), "the search keeps the library locked");
            assert_eq!(settings.unpaywall_email, "me@example.org");
            assert_eq!(doi, Some("10.1234/plateaus"));
            assert_eq!(title, "Plateaus");
            assert_eq!(url, Some("https://example.org/a"));
            found()
        });
        assert_eq!((res.status, res.body.as_slice()), (201, b"Full Text PDF".as_slice()));
        let paths = pdf_paths(&shared, &key);
        assert_eq!(paths.len(), 1);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), PDF);
        assert!(matches!(
            lock_ignoring_poison(&shared.events).as_slice(),
            [ConnectorEvent::SavedItemsUpdated]
        ));

        // The item has its PDF now: nothing is searched or added again.
        let res = resolve(&shared, "s1", &|_, _, _, _| panic!("searched again"));
        assert_eq!(res.status, 500);
        assert_eq!(pdf_paths(&shared, &key).len(), 1);
    }

    #[test]
    fn nothing_is_attached_without_a_pdf_or_to_a_removed_item() {
        let dir = TempDir::new("none");
        let shared = shared(&dir.0);
        let key = save_paper(&shared, "s1");
        assert_eq!(resolve(&shared, "s1", &|_, _, _, _| None).status, 500);
        assert_eq!(resolve(&shared, "unknown", &|_, _, _, _| found()).status, 400);
        // Removed while the search was running.
        let res = resolve(&shared, "s1", &|_, _, _, _| {
            trash(&shared, &key);
            found()
        });
        assert_eq!(res.status, 500);
        assert!(pdf_paths(&shared, &key).is_empty());
        assert!(lock_ignoring_poison(&shared.events).is_empty());
    }

    #[test]
    fn a_removed_paper_can_be_saved_again() {
        let dir = TempDir::new("again");
        let shared = shared(&dir.0);
        let first = save_paper(&shared, "s1");
        trash(&shared, &first);
        let second = save_paper(&shared, "s2");
        assert_ne!(first, second);
        assert_eq!(resolve(&shared, "s2", &|_, _, _, _| found()).status, 201);
        assert_eq!(pdf_paths(&shared, &second).len(), 1);
    }
}
