//! Standalone security & lifecycle tests for `zn-chat-broker`.
//!
//! Uses in-memory host mocks only (zero SQLite, zero `data/library.sqlite`,
//! zero process launching).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use zn_chat_broker::{
    AnnotationProjection, AnnotationsProjection, AttachmentKey, AttachmentSummaryProjection,
    BrokerConfig, BrokerError, ChatBroker, CommitOutcome, CommitRequest, CreatorProjection,
    FulltextProjection, HostAuthority, HostCommitPort, HostError, HostReadOutput, HostReadPort,
    ItemKey, ItemProjection, LibraryId, NoteSummaryProjection, PdfInspectProjection,
    PdfOutlineEntry, PdfPageImageProjection, ProposalAction, ProposalDigest, ProposalKind,
    ProposalStatus, ReadTool, ResolvedResource, ResourceLookup, ResourceTarget, ResourceVersion,
    ScopedReadRequest, SearchHitKind, SearchHitProjection, SearchProjection, SessionScope,
    SessionState, SessionToken,
};

const LIB_1: u64 = 1;
const LIB_2: u64 = 2;
const CONNECTOR_TOKEN: &str = "zn_conn_secret_0123456789abcdef0123456789";

#[derive(Clone)]
struct MockRecord {
    library_id: LibraryId,
    target: ResourceTarget,
    version: ResourceVersion,
    item: Option<ItemProjection>,
    attachment: Option<AttachmentSummaryProjection>,
    fulltext: Option<String>,
    annotations: Vec<AnnotationProjection>,
    pdf_inspect: Option<PdfInspectProjection>,
    pdf_image: Option<PdfPageImageProjection>,
    search_title: Option<String>,
}

struct MockHost {
    records: Mutex<HashMap<String, MockRecord>>,
    read_calls: AtomicUsize,
    commit_calls: AtomicUsize,
    force_commit_outcome: Mutex<Option<Result<CommitOutcome, HostError>>>,
    override_read_output: Mutex<Option<HostReadOutput>>,
    on_read_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_version_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    commit_delay: Mutex<Option<Duration>>,
}

struct AttachmentFixture {
    summary: AttachmentSummaryProjection,
    parent: Option<&'static str>,
    version: ResourceVersion,
    fulltext: Option<&'static str>,
    annotations: Vec<AnnotationProjection>,
    pdf_inspect: Option<PdfInspectProjection>,
    pdf_image: Option<PdfPageImageProjection>,
}

impl MockHost {
    fn new() -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
            read_calls: AtomicUsize::new(0),
            commit_calls: AtomicUsize::new(0),
            force_commit_outcome: Mutex::new(None),
            override_read_output: Mutex::new(None),
            on_read_hook: Mutex::new(None),
            on_version_hook: Mutex::new(None),
            commit_delay: Mutex::new(None),
        }
    }

    fn insert_item(&self, item: ItemProjection, fulltext: Option<&str>, annotations: Vec<AnnotationProjection>) {
        let library_id = item.library_id;
        let key = item.key.as_str().to_owned();
        let search_title = item.title.clone();
        let version = item.version.clone();
        let target = ResourceTarget::Item {
            library_id,
            item_key: item.key.clone(),
        };
        self.records.lock().unwrap().insert(
            key,
            MockRecord {
                library_id,
                target,
                version,
                item: Some(item),
                attachment: None,
                fulltext: fulltext.map(str::to_owned),
                annotations,
                pdf_inspect: None,
                pdf_image: None,
                search_title,
            },
        );
    }

    fn insert_attachment(&self, fx: AttachmentFixture) {
        let library_id = fx.summary.library_id;
        let key = fx.summary.key.as_str().to_owned();
        let search_title = fx.summary.title.clone();
        let target = ResourceTarget::Attachment {
            library_id,
            attachment_key: fx.summary.key.clone(),
            parent_item_key: fx.parent.map(|p| ItemKey::new(p).unwrap()),
        };
        self.records.lock().unwrap().insert(
            key,
            MockRecord {
                library_id,
                target,
                version: fx.version,
                item: None,
                attachment: Some(fx.summary),
                fulltext: fx.fulltext.map(str::to_owned),
                annotations: fx.annotations,
                pdf_inspect: fx.pdf_inspect,
                pdf_image: fx.pdf_image,
                search_title,
            },
        );
    }

    fn bump_version(&self, key: &str, new_version: ResourceVersion) {
        let mut map = self.records.lock().unwrap();
        let rec = map.get_mut(key).unwrap();
        rec.version = new_version.clone();
        if let Some(ref mut item) = rec.item {
            item.version = new_version;
        }
    }

    fn reparent_attachment(&self, att_key: &str, new_parent: &str) {
        let mut map = self.records.lock().unwrap();
        let rec = map.get_mut(att_key).unwrap();
        if let ResourceTarget::Attachment {
            parent_item_key, ..
        } = &mut rec.target
        {
            *parent_item_key = Some(ItemKey::new(new_parent).unwrap());
        }
    }
}

impl HostReadPort for MockHost {
    fn resolve_resource(&self, lookup: &ResourceLookup) -> Result<ResolvedResource, HostError> {
        let map = self.records.lock().unwrap();
        let rec = map.get(&lookup.key).ok_or(HostError::NotFound)?;
        Ok(ResolvedResource {
            library_id: rec.library_id,
            target: rec.target.clone(),
            version: rec.version.clone(),
        })
    }

    fn execute_read(&self, req: &ScopedReadRequest) -> Result<HostReadOutput, HostError> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        let hook = self.on_read_hook.lock().unwrap().take();
        if let Some(f) = hook {
            f();
        }
        if let Some(override_out) = self.override_read_output.lock().unwrap().take() {
            return Ok(override_out);
        }

        let map = self.records.lock().unwrap();
        match req {
            ScopedReadRequest::GetItem { target } => {
                let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
                if let Some(ref item) = rec.item {
                    Ok(HostReadOutput::Item(item.clone()))
                } else if let Some(ref att) = rec.attachment {
                    Ok(HostReadOutput::Attachment(att.clone()))
                } else {
                    Err(HostError::NotFound)
                }
            }
            ScopedReadRequest::GetFulltext {
                target,
                files: _,
                max_chars,
                offset,
            } => {
                let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
                let text = rec.fulltext.clone().unwrap_or_default();
                let total_chars = text.chars().count() as u64;
                let slice: String = text
                    .chars()
                    .skip(*offset as usize)
                    .take(*max_chars as usize)
                    .collect();
                let consumed = *offset + slice.chars().count() as u64;
                let next_offset = if consumed < total_chars {
                    Some(consumed)
                } else {
                    None
                };
                Ok(HostReadOutput::Fulltext(FulltextProjection {
                    library_id: rec.library_id,
                    target: rec.target.clone(),
                    text: slice,
                    total_chars,
                    offset: *offset,
                    next_offset,
                }))
            }
            ScopedReadRequest::GetAnnotations { target } => {
                let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
                Ok(HostReadOutput::Annotations(AnnotationsProjection {
                    library_id: rec.library_id,
                    annotations: rec.annotations.clone(),
                }))
            }
            ScopedReadRequest::PdfInspect { target, .. } => {
                let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
                let pdf = rec.pdf_inspect.clone().ok_or(HostError::NotFound)?;
                Ok(HostReadOutput::PdfInspect(pdf))
            }
            ScopedReadRequest::PdfRenderPage { target, .. } => {
                let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
                let img = rec.pdf_image.clone().ok_or(HostError::NotFound)?;
                Ok(HostReadOutput::PdfRenderPage(img))
            }
            ScopedReadRequest::SearchLibrary { library_id, .. } => {
                // Deliberately return hits from BOTH in-scope and out-of-scope items/attachments
                // and even a wrong-library hit so broker filtering & count computation are verified.
                let hits: Vec<SearchHitProjection> = map
                    .values()
                    .map(|r| {
                        let kind = if r.item.is_some() {
                            SearchHitKind::Item
                        } else {
                            SearchHitKind::Attachment
                        };
                        SearchHitProjection {
                            library_id: r.library_id,
                            kind,
                            key: r.target.primary_key().to_owned(),
                            title: r.search_title.clone(),
                            snippet: Some("matched snippet".to_owned()),
                            score: Some(1.0),
                            evidence: None,
                            matched_in: None,
                            note_key: None,
                        }
                    })
                    .collect();
                Ok(HostReadOutput::Search(SearchProjection {
                    library_id: *library_id,
                    hits,
                }))
            }
            _ => Err(HostError::Denied("unexpected request".to_owned())),
        }
    }
}

impl HostCommitPort for MockHost {
    fn current_version(&self, target: &ResourceTarget) -> Result<ResourceVersion, HostError> {
        let hook = self.on_version_hook.lock().unwrap().take();
        if let Some(f) = hook {
            f();
        }
        let map = self.records.lock().unwrap();
        let rec = map.get(target.primary_key()).ok_or(HostError::NotFound)?;
        Ok(rec.version.clone())
    }

    fn commit_proposal(&self, req: &CommitRequest) -> Result<CommitOutcome, HostError> {
        if let Some(delay) = *self.commit_delay.lock().unwrap() {
            std::thread::sleep(delay);
        }
        self.commit_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(forced) = self.force_commit_outcome.lock().unwrap().take() {
            return forced;
        }
        let mut map = self.records.lock().unwrap();
        let rec = map
            .get_mut(req.target.primary_key())
            .ok_or(HostError::NotFound)?;
        if rec.version != req.expected_version {
            return Ok(CommitOutcome::Stale {
                actual_version: rec.version.clone(),
            });
        }
        let next = ResourceVersion::new(rec.version.revision + 1);
        rec.version = next.clone();
        if let Some(ref mut item) = rec.item {
            item.version = next.clone();
        }
        Ok(CommitOutcome::Committed { new_version: next })
    }
}

fn default_scope() -> SessionScope {
    let mut allowed_items = BTreeSet::new();
    allowed_items.insert(ItemKey::new("ITEM0001").unwrap());
    let mut allowed_attachments = BTreeSet::new();
    allowed_attachments.insert(AttachmentKey::new("ATT00001").unwrap());
    let mut attachment_parents = BTreeMap::new();
    attachment_parents.insert(
        AttachmentKey::new("ATT00001").unwrap(),
        ItemKey::new("ITEM0001").unwrap(),
    );
    let mut allowed_read_tools = BTreeSet::new();
    allowed_read_tools.insert(ReadTool::GetItem);
    allowed_read_tools.insert(ReadTool::GetFulltext);
    allowed_read_tools.insert(ReadTool::GetAnnotations);
    allowed_read_tools.insert(ReadTool::PdfInspect);
    allowed_read_tools.insert(ReadTool::PdfRenderPage);
    let mut allowed_proposal_kinds = BTreeSet::new();
    allowed_proposal_kinds.insert(ProposalKind::UpdateItem);
    allowed_proposal_kinds.insert(ProposalKind::AddTags);
    allowed_proposal_kinds.insert(ProposalKind::RemoveTags);
    allowed_proposal_kinds.insert(ProposalKind::CreateAnnotation);
    allowed_proposal_kinds.insert(ProposalKind::AddNote);

    SessionScope {
        library_id: LibraryId::new(LIB_1).unwrap(),
        allowed_items,
        allowed_notes: BTreeSet::new(),
        allowed_attachments,
        attachment_parents,
        allowed_read_tools,
        allowed_proposal_kinds,
        allow_library_scoped_search: false,
        library_access: Default::default(),
    }
}

fn setup_fixture() -> (Arc<MockHost>, Arc<ChatBroker>, HostAuthority) {
    let lib1 = LibraryId::new(LIB_1).unwrap();
    let lib2 = LibraryId::new(LIB_2).unwrap();
    let host = Arc::new(MockHost::new());

    host.insert_item(
        ItemProjection {
            library_id: lib1,
            key: ItemKey::new("ITEM0001").unwrap(),
            item_type: "journalArticle".to_owned(),
            title: Some("Allowed Paper".to_owned()),
            creators: vec![CreatorProjection {
                creator_type: "author".to_owned(),
                first_name: Some("Ada".to_owned()),
                last_name: Some("Lovelace".to_owned()),
                name: None,
            }],
            date: Some("2025".to_owned()),
            publication_title: Some("Journal of Proofs".to_owned()),
            doi: Some("10.1000/test".to_owned()),
            abstract_note: Some(format!(
                "Contains path C:\\Users\\alice\\private.pdf and file:///etc/passwd and token {CONNECTOR_TOKEN}"
            )),
            url: Some("https://example.org/paper".to_owned()),
            tags: vec!["ml".to_owned()],
            fields: BTreeMap::new(),
            collections: vec![],
            attachments: vec![
                AttachmentSummaryProjection {
                    library_id: lib1,
                    key: AttachmentKey::new("ATT00001").unwrap(),
                    title: Some("Allowed PDF".to_owned()),
                    content_type: Some("application/pdf".to_owned()),
                    has_file: true,
                    has_text: true,
                    annotation_count: 1,
                },
                AttachmentSummaryProjection {
                    library_id: lib1,
                    key: AttachmentKey::new("ATT00002").unwrap(),
                    title: Some("Forbidden Sibling PDF".to_owned()),
                    content_type: Some("application/pdf".to_owned()),
                    has_file: true,
                    has_text: true,
                    annotation_count: 0,
                },
                AttachmentSummaryProjection {
                    library_id: lib2,
                    key: AttachmentKey::new("ATT00099").unwrap(),
                    title: Some("Wrong Library Attachment".to_owned()),
                    content_type: Some("application/pdf".to_owned()),
                    has_file: true,
                    has_text: false,
                    annotation_count: 0,
                },
            ],
            notes: vec![
                NoteSummaryProjection {
                    library_id: lib1,
                    key: ItemKey::new("ITEM0001").unwrap(),
                    title: Some("Allowed".to_owned()),
                    text: "Allowed note".to_owned(),
                    total_chars: 12,
                    truncated: false,
                },
                NoteSummaryProjection {
                    library_id: lib1,
                    key: ItemKey::new("ITEM0002").unwrap(),
                    title: Some("Hidden".to_owned()),
                    text: "Out-of-scope note".to_owned(),
                    total_chars: 17,
                    truncated: false,
                },
            ],
            version: ResourceVersion::new(3),
        },
        Some("Item text"),
        vec![
            AnnotationProjection {
                library_id: lib1,
                annotation_id: "ann-allowed".to_owned(),
                attachment_key: AttachmentKey::new("ATT00001").unwrap(),
                parent_item_key: Some(ItemKey::new("ITEM0001").unwrap()),
                annotation_type: "highlight".to_owned(),
                text: Some("Allowed highlight".to_owned()),
                comment: None,
                page_label: Some("1".to_owned()),
                color: Some("#ffff00".to_owned()),
                evidence: None,
            },
            AnnotationProjection {
                library_id: lib1,
                annotation_id: "ann-forbidden-att".to_owned(),
                attachment_key: AttachmentKey::new("ATT00002").unwrap(),
                parent_item_key: Some(ItemKey::new("ITEM0002").unwrap()),
                annotation_type: "highlight".to_owned(),
                text: Some("Secret highlight".to_owned()),
                comment: None,
                page_label: Some("2".to_owned()),
                color: None,
                evidence: None,
            },
        ],
    );

    host.insert_item(
        ItemProjection {
            library_id: lib1,
            key: ItemKey::new("ITEM0002").unwrap(),
            item_type: "journalArticle".to_owned(),
            title: Some("Out-of-scope Paper".to_owned()),
            creators: vec![],
            date: None,
            publication_title: None,
            doi: None,
            abstract_note: None,
            url: None,
            tags: vec![],
            fields: BTreeMap::new(),
            collections: vec![],
            attachments: vec![],
            notes: vec![],
            version: ResourceVersion::new(1),
        },
        None,
        vec![],
    );

    host.insert_item(
        ItemProjection {
            library_id: lib2,
            key: ItemKey::new("ITEM0003").unwrap(),
            item_type: "journalArticle".to_owned(),
            title: Some("Group Library Paper".to_owned()),
            creators: vec![],
            date: None,
            publication_title: None,
            doi: None,
            abstract_note: None,
            url: None,
            tags: vec![],
            fields: BTreeMap::new(),
            collections: vec![],
            attachments: vec![],
            notes: vec![],
            version: ResourceVersion::new(1),
        },
        None,
        vec![],
    );

    host.insert_attachment(AttachmentFixture {
        summary: AttachmentSummaryProjection {
            library_id: lib1,
            key: AttachmentKey::new("ATT00001").unwrap(),
            title: Some("Allowed PDF".to_owned()),
            content_type: Some("application/pdf".to_owned()),
            has_file: true,
            has_text: true,
            annotation_count: 1,
        },
        parent: Some("ITEM0001"),
        version: ResourceVersion::with_hash(5, "sha256:aaa111"),
        fulltext: Some("Paper body mentioning \\\\server\\share\\file.pdf and /home/bob/doc.pdf"),
        annotations: vec![AnnotationProjection {
            library_id: lib1,
            annotation_id: "ann-1".to_owned(),
            attachment_key: AttachmentKey::new("ATT00001").unwrap(),
            parent_item_key: Some(ItemKey::new("ITEM0001").unwrap()),
            annotation_type: "note".to_owned(),
            text: Some("Key claim".to_owned()),
            comment: None,
            page_label: Some("3".to_owned()),
            color: None,
            evidence: None,
        }],
        pdf_inspect: Some(PdfInspectProjection {
            library_id: lib1,
            attachment_key: AttachmentKey::new("ATT00001").unwrap(),
            parent_item_key: Some(ItemKey::new("ITEM0001").unwrap()),
            page_count: 12,
            title: Some("Allowed PDF".to_owned()),
            author: Some("Ada Lovelace".to_owned()),
            outline: vec![PdfOutlineEntry {
                title: "Introduction".to_owned(),
                page: 1,
            }],
            page: Some(1),
            page_text: Some("Page 1 text".to_owned()),
            evidence: None,
        }),
        pdf_image: Some(PdfPageImageProjection {
            library_id: lib1,
            attachment_key: AttachmentKey::new("ATT00001").unwrap(),
            parent_item_key: Some(ItemKey::new("ITEM0001").unwrap()),
            page: 1,
            mime_type: "image/png".to_owned(),
            data_base64: "iVBORw0KGgo=".to_owned(),
            width: Some(800),
            height: Some(1000),
        }),
    });

    host.insert_attachment(AttachmentFixture {
        summary: AttachmentSummaryProjection {
            library_id: lib1,
            key: AttachmentKey::new("ATT00002").unwrap(),
            title: Some("Secret PDF".to_owned()),
            content_type: Some("application/pdf".to_owned()),
            has_file: true,
            has_text: true,
            annotation_count: 0,
        },
        parent: Some("ITEM0002"),
        version: ResourceVersion::new(1),
        fulltext: Some("Secret PDF text"),
        annotations: vec![],
        pdf_inspect: None,
        pdf_image: None,
    });

    let cfg = BrokerConfig {
        forbidden_secrets: vec![CONNECTOR_TOKEN.to_owned()],
        ..Default::default()
    };
    let (broker, auth) = ChatBroker::new(host.clone(), host.clone(), cfg).unwrap();
    (host, Arc::new(broker), auth)
}

fn rpc(broker: &ChatBroker, token: &SessionToken, req: Value, now_ms: u64) -> Value {
    let raw = req.to_string();
    let reply = broker
        .handle_mcp_jsonrpc(token, &raw, now_ms)
        .expect("expected json-rpc response");
    serde_json::from_str(&reply).unwrap()
}

fn call_tool(
    broker: &ChatBroker,
    token: &SessionToken,
    name: &str,
    args: Value,
    now_ms: u64,
) -> Value {
    rpc(
        broker,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args
            }
        }),
        now_ms,
    )
}

fn key_set(obj: &Value) -> BTreeSet<&str> {
    obj.as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[test]
fn positive_init_list_and_strict_typed_projections() {
    let (_host, broker, auth) = setup_fixture();
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();

    let init = rpc(
        &broker,
        &session.token,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        1_010,
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "zinc-chat-broker");

    assert!(
        broker
            .handle_mcp_jsonrpc(
                &session.token,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                1_015
            )
            .is_none()
    );

    let listed = rpc(
        &broker,
        &session.token,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        1_020,
    );
    let names: BTreeSet<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "get_item",
            "get_fulltext",
            "get_annotations",
            "pdf_inspect",
            "pdf_render_page",
            "propose_update_item",
            "propose_add_tags",
            "propose_remove_tags",
            "propose_create_annotation",
            "propose_add_note",
        ])
    );
    for tool in listed["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["additionalProperties"], json!(false));
    }

    // get_item returns exact positive projection keys + filters out-of-scope attachments/notes
    let item = call_tool(
        &broker,
        &session.token,
        "get_item",
        json!({ "key": "ITEM0001" }),
        1_030,
    );
    assert!(item.get("error").is_none());
    assert_eq!(item["result"]["_meta"]["untrustedContent"], json!(true));
    assert_eq!(item["result"]["_meta"]["libraryId"], json!(LIB_1));

    let sc = &item["result"]["structuredContent"];
    assert_eq!(
        key_set(sc),
        BTreeSet::from([
            "libraryId",
            "key",
            "itemType",
            "title",
            "creators",
            "date",
            "publicationTitle",
            "doi",
            "abstractNote",
            "url",
            "tags",
            "fields",
            "attachments",
            "notes",
            "version",
        ])
    );
    assert_eq!(sc["url"], "https://example.org/paper");
    let abs = sc["abstractNote"].as_str().unwrap();
    assert!(!abs.contains("C:\\Users\\alice"));
    assert!(!abs.contains("file:///etc/passwd"));
    assert!(!abs.contains(CONNECTOR_TOKEN));
    assert!(abs.contains("[REDACTED_PATH]"));
    assert!(abs.contains("[REDACTED]"));

    let attachments = sc["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0]["key"], "ATT00001");
    assert_eq!(
        key_set(&attachments[0]),
        BTreeSet::from([
            "libraryId",
            "key",
            "title",
            "contentType",
            "hasFile",
            "hasText",
            "annotationCount",
        ])
    );

    let notes = sc["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["key"], "ITEM0001");

    // get_annotations filters out-of-scope attachment rows & exposes only post-filter count
    let anns = call_tool(
        &broker,
        &session.token,
        "get_annotations",
        json!({ "key": "ITEM0001" }),
        1_035,
    );
    let anns_sc = &anns["result"]["structuredContent"];
    assert_eq!(
        key_set(anns_sc),
        BTreeSet::from(["libraryId", "annotations", "returnedCount"])
    );
    assert_eq!(anns_sc["returnedCount"], 1);
    assert_eq!(anns_sc["annotations"][0]["annotationId"], "ann-allowed");
    assert!(anns_sc["annotations"][0].get("parentItemKey").is_none());

    // get_fulltext
    let ft = call_tool(
        &broker,
        &session.token,
        "get_fulltext",
        json!({ "key": "ATT00001", "maxChars": 500, "offset": 0 }),
        1_040,
    );
    let ft_sc = &ft["result"]["structuredContent"];
    assert_eq!(
        key_set(ft_sc),
        BTreeSet::from([
            "libraryId",
            "target",
            "text",
            "totalChars",
            "offset",
            "nextOffset",
        ])
    );
    let ft_text = ft_sc["text"].as_str().unwrap();
    assert!(!ft_text.contains("\\\\server\\share"));
    assert!(!ft_text.contains("/home/bob/doc.pdf"));

    // pdf_inspect
    let pdf = call_tool(
        &broker,
        &session.token,
        "pdf_inspect",
        json!({ "key": "ATT00001", "page": 1, "mode": "page_text" }),
        1_045,
    );
    assert_eq!(
        key_set(&pdf["result"]["structuredContent"]),
        BTreeSet::from([
            "libraryId",
            "attachmentKey",
            "pageCount",
            "title",
            "author",
            "outline",
            "page",
            "pageText",
        ])
    );

    // pdf_render_page
    let rendered = call_tool(
        &broker,
        &session.token,
        "pdf_render_page",
        json!({ "key": "ATT00001", "page": 1 }),
        1_050,
    );
    assert_eq!(
        key_set(&rendered["result"]["structuredContent"]),
        BTreeSet::from([
            "libraryId",
            "attachmentKey",
            "page",
            "mimeType",
            "width",
            "height",
        ])
    );
    assert_eq!(rendered["result"]["content"][1]["type"], "image");
    assert_eq!(rendered["result"]["content"][1]["mimeType"], "image/png");
}

#[test]
fn search_filters_out_of_scope_hits_and_exposes_no_global_totals() {
    let (_host, broker, auth) = setup_fixture();
    let mut scope = default_scope();
    scope.allow_library_scoped_search = true;
    scope.allowed_read_tools.insert(ReadTool::SearchLibrary);
    let session = broker.create_session(&auth, scope, 60_000, 1_000).unwrap();

    let res = call_tool(
        &broker,
        &session.token,
        "search_library",
        json!({ "query": "paper", "limit": 10 }),
        1_010,
    );
    let sc = &res["result"]["structuredContent"];
    assert_eq!(
        key_set(sc),
        BTreeSet::from(["libraryId", "hits", "returnedCount"])
    );
    for forbidden_total in ["total", "totalHits", "totalCount", "hasMore", "count"] {
        assert!(
            sc.get(forbidden_total).is_none(),
            "must not expose {forbidden_total}"
        );
    }
    let hits = sc["hits"].as_array().unwrap();
    let keys: BTreeSet<&str> = hits.iter().map(|h| h["key"].as_str().unwrap()).collect();
    assert_eq!(keys, BTreeSet::from(["ITEM0001", "ATT00001"]));
    assert_eq!(sc["returnedCount"], json!(2));
}

#[test]
fn unknown_fields_are_rejected_across_mcp_and_typed_schemas() {
    let (_host, broker, auth) = setup_fixture();
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();

    // Unknown top-level tools/call param
    let bad_param = rpc(
        &broker,
        &session.token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_item",
                "arguments": { "key": "ITEM0001" },
                "bypassScope": true
            }
        }),
        1_010,
    );
    assert_eq!(bad_param["error"]["code"], -32602);

    // Unknown argument field on read and proposal tools
    let bad_read = call_tool(
        &broker,
        &session.token,
        "get_item",
        json!({ "key": "ITEM0001", "includePath": true }),
        1_015,
    );
    assert_eq!(bad_read["result"]["isError"], true);

    let bad_prop = call_tool(
        &broker,
        &session.token,
        "propose_update_item",
        json!({
            "key": "ITEM0001",
            "fields": { "title": "New" },
            "autoApprove": true
        }),
        1_020,
    );
    assert_eq!(bad_prop["result"]["isError"], true);

    // Unknown field inside expectedVersion
    let bad_ver = call_tool(
        &broker,
        &session.token,
        "propose_add_tags",
        json!({
            "key": "ITEM0001",
            "tags": ["ok"],
            "expectedVersion": { "revision": 3, "force": true }
        }),
        1_025,
    );
    assert_eq!(bad_ver["result"]["isError"], true);

    // #[serde(deny_unknown_fields)] on typed config/action/projection structs
    assert!(
        serde_json::from_value::<SearchProjection>(json!({
            "libraryId": 1,
            "hits": [],
            "total": 42
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<ItemProjection>(json!({
            "libraryId": 1,
            "key": "ITEM0001",
            "itemType": "book",
            "version": { "revision": 1 },
            "filePath": "C:\\secret.pdf"
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<AttachmentSummaryProjection>(json!({
            "libraryId": 1,
            "key": "ATT00001",
            "hasFile": true,
            "hasText": true,
            "annotationCount": 0,
            "localPath": "/tmp/a.pdf"
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<ProposalAction>(json!({
            "action": "add_tags",
            "tags": ["a"],
            "extra": 1
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<ResourceVersion>(json!({
            "revision": 1,
            "extra": true
        }))
        .is_err()
    );
}

/// Turned away, by the protocol or by the tool.
fn refused(answer: &Value) -> bool {
    answer.get("error").is_some() || answer["result"]["isError"] == true
}

#[test]
fn denies_unknown_write_admin_path_plugin_and_method_requests() {
    let (host, broker, auth) = setup_fixture();
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();

    for method in [
        "resources/list",
        "prompts/list",
        "broker/approve",
        "broker/revoke",
        "admin/commit",
        "unknown/method",
    ] {
        let resp = rpc(
            &broker,
            &session.token,
            json!({ "jsonrpc": "2.0", "id": 1, "method": method }),
            1_010,
        );
        assert_eq!(resp["error"]["code"], -32601);
    }

    for bad_tool in [
        "get_file_path",
        "list_libraries",
        "list_items",
        "list_collections",
        "search_library",
        "update_item",
        "add_tags",
        "remove_tags",
        "add_items",
        "trash_item",
        "restore_item",
        "pdf_annotate",
        "pdf_edit",
        "scan_document_citations",
        "refresh_rich_citations",
        "plugin.evil.run",
        "approve_proposal",
        "commit_proposal",
        "revoke_session",
        "GET_ITEM",
        " get_item",
        "",
    ] {
        let resp = call_tool(
            &broker,
            &session.token,
            bad_tool,
            json!({ "key": "ITEM0001" }),
            1_020,
        );
        assert_eq!(resp["error"]["code"], -32003);
    }

    for bad_key in ["ITEM0002", "ATT00002", "ITEM0003"] {
        let resp = call_tool(
            &broker,
            &session.token,
            "get_item",
            json!({ "key": bad_key }),
            1_030,
        );
        assert_eq!(resp["error"]["code"], -32003);
    }
    assert_eq!(host.read_calls.load(Ordering::SeqCst), 0);

    for bad_args in [
        json!({ "key": "ITEM0001", "library": LIB_2 }),
        json!({ "key": "ITEM0001", "filePath": "C:\\secret.pdf" }),
        json!({ "key": "ITEM0001", "token": CONNECTOR_TOKEN }),
        json!({ "key": "../data/library.sqlite" }),
    ] {
        let resp = call_tool(&broker, &session.token, "get_item", bad_args, 1_040);
        assert_eq!(resp["result"]["isError"], true, "{resp}");
    }

    // Target-kind mismatch
    assert!(refused(&call_tool(
            &broker,
            &session.token,
            "propose_create_annotation",
            json!({ "key": "ITEM0001", "page": 1, "annotationType": "highlight" }),
            1_050,
        )));
    assert!(refused(&call_tool(
            &broker,
            &session.token,
            "propose_add_note",
            json!({ "key": "ATT00001", "body": "hello" }),
            1_055,
        )));

    // Attachment parent pivot attack
    host.reparent_attachment("ATT00001", "ITEM0002");
    let pivot = call_tool(
        &broker,
        &session.token,
        "get_fulltext",
        json!({ "key": "ATT00001" }),
        1_060,
    );
    assert_eq!(pivot["error"]["code"], -32003);

    // Secret in proposal input rejected
    assert!(refused(&call_tool(
            &broker,
            &session.token,
            "propose_add_note",
            json!({ "key": "ITEM0001", "body": format!("token {CONNECTOR_TOKEN}") }),
            1_070,
        )));
}

#[test]
fn fails_closed_on_mismatched_outputs_bad_url_bad_mime_and_wrong_authority() {
    let (host, broker, auth) = setup_fixture();
    let (_other_broker, other_auth) =
        ChatBroker::new(host.clone(), host.clone(), BrokerConfig::default()).unwrap();
    assert_eq!(
        broker
            .create_session(&other_auth, default_scope(), 60_000, 1_000)
            .unwrap_err(),
        BrokerError::InvalidAuthority
    );

    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();

    // Variant mismatch: GetItem receiving Search output
    *host.override_read_output.lock().unwrap() = Some(HostReadOutput::Search(SearchProjection {
        library_id: LibraryId::new(LIB_1).unwrap(),
        hits: vec![],
    }));
    let mismatch = call_tool(
        &broker,
        &session.token,
        "get_item",
        json!({ "key": "ITEM0001" }),
        1_010,
    );
    assert_eq!(mismatch["error"]["message"], "scope leakage blocked");

    // Wrong library_id on Item output
    *host.override_read_output.lock().unwrap() = Some(HostReadOutput::Item(ItemProjection {
        library_id: LibraryId::new(LIB_2).unwrap(),
        key: ItemKey::new("ITEM0001").unwrap(),
        item_type: "book".to_owned(),
        title: None,
        creators: vec![],
        date: None,
        publication_title: None,
        doi: None,
        abstract_note: None,
        url: None,
        tags: vec![],
        fields: BTreeMap::new(),
        collections: vec![],
        attachments: vec![],
        notes: vec![],
        version: ResourceVersion::new(1),
    }));
    let wrong_lib = call_tool(
        &broker,
        &session.token,
        "get_item",
        json!({ "key": "ITEM0001" }),
        1_020,
    );
    assert_eq!(wrong_lib["error"]["message"], "scope leakage blocked");

    // Non-http(s) URL dropped; session token scrubbed in prose
    *host.override_read_output.lock().unwrap() = Some(HostReadOutput::Item(ItemProjection {
        library_id: LibraryId::new(LIB_1).unwrap(),
        key: ItemKey::new("ITEM0001").unwrap(),
        item_type: "book".to_owned(),
        title: Some(format!("leak {}", session.token.expose_secret())),
        creators: vec![],
        date: None,
        publication_title: None,
        doi: None,
        abstract_note: None,
        url: Some("file:///C:/Users/alice/secret.pdf".to_owned()),
        tags: vec![],
        fields: BTreeMap::new(),
        collections: vec![],
        attachments: vec![],
        notes: vec![],
        version: ResourceVersion::new(3),
    }));
    let sanitized = call_tool(
        &broker,
        &session.token,
        "get_item",
        json!({ "key": "ITEM0001" }),
        1_030,
    );
    assert!(sanitized["result"]["structuredContent"]["url"].is_null());
    let title = sanitized["result"]["structuredContent"]["title"]
        .as_str()
        .unwrap();
    assert!(!title.contains(session.token.expose_secret()));
    assert!(title.contains("[REDACTED]"));

    // Disallowed image MIME fails closed
    *host.override_read_output.lock().unwrap() =
        Some(HostReadOutput::PdfRenderPage(PdfPageImageProjection {
            library_id: LibraryId::new(LIB_1).unwrap(),
            attachment_key: AttachmentKey::new("ATT00001").unwrap(),
            parent_item_key: Some(ItemKey::new("ITEM0001").unwrap()),
            page: 1,
            mime_type: "image/svg+xml".to_owned(),
            data_base64: "PHN2Zz48L3N2Zz4=".to_owned(),
            width: Some(100),
            height: Some(100),
        }));
    let bad_mime = call_tool(
        &broker,
        &session.token,
        "pdf_render_page",
        json!({ "key": "ATT00001", "page": 1 }),
        1_040,
    );
    assert_eq!(bad_mime["error"]["message"], "scope leakage blocked");
}

#[test]
fn proposal_approval_commit_outcomes_stale_denied_and_replay() {
    let (host, broker, auth) = setup_fixture();
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();

    // Positive: stage -> approve -> one-shot commit
    let staged = call_tool(
        &broker,
        &session.token,
        "propose_update_item",
        json!({
            "key": "ITEM0001",
            "fields": { "title": "Improved Title" },
            "expectedVersion": { "revision": 3 },
            "rationale": "Fix typo"
        }),
        1_010,
    );
    let sc = &staged["result"]["structuredContent"];
    let prop_id = broker.list_proposals(&auth, Some(&session.session_id)).unwrap()[0]
        .id
        .clone();
    let digest = ProposalDigest::new(sc["digest"].as_str().unwrap());

    assert_eq!(
        broker
            .commit_proposal(&auth, &prop_id, &digest, 1_020)
            .unwrap_err(),
        BrokerError::ApprovalRequired
    );
    broker.approve_proposal(&auth, &prop_id, 1_030).unwrap();
    assert_eq!(
        broker
            .commit_proposal(&auth, &prop_id, &ProposalDigest::new("deadbeef"), 1_040)
            .unwrap_err(),
        BrokerError::DigestMismatch
    );
    assert_eq!(
        broker.approve_proposal(&auth, &prop_id, 1_045).unwrap_err(),
        BrokerError::InvalidProposalTransition
    );
    let committed = broker
        .commit_proposal(&auth, &prop_id, &digest, 1_050)
        .unwrap();
    assert_eq!(committed.new_version.revision, 4);
    assert_eq!(
        broker
            .commit_proposal(&auth, &prop_id, &digest, 1_060)
            .unwrap_err(),
        BrokerError::ProposalAlreadyCommitted
    );

    // Helper closure to stage & approve on ITEM0001
    let stage_and_approve = |tag: &str, t: u64| {
        let resp = call_tool(
            &broker,
            &session.token,
            "propose_add_tags",
            json!({ "key": "ITEM0001", "tags": [tag] }),
            t,
        );
        let d = ProposalDigest::new(
            resp["result"]["structuredContent"]["digest"]
                .as_str()
                .unwrap(),
        );
        let id = broker
            .list_proposals(&auth, Some(&session.session_id))
            .unwrap()
            .into_iter()
            .find(|p| p.digest == d)
            .unwrap()
            .id;
        broker.approve_proposal(&auth, &id, t + 5).unwrap();
        (id, d)
    };

    // Host CommitOutcome::Stale -> Stale terminal status, non-retryable
    let (stale_id, stale_d) = stage_and_approve("stale-outcome", 1_100);
    *host.force_commit_outcome.lock().unwrap() = Some(Ok(CommitOutcome::Stale {
        actual_version: ResourceVersion::new(99),
    }));
    assert_eq!(
        broker
            .commit_proposal(&auth, &stale_id, &stale_d, 1_110)
            .unwrap_err(),
        BrokerError::StaleVersion
    );
    assert!(matches!(
        broker.get_proposal(&auth, &stale_id).unwrap().status,
        ProposalStatus::Stale {
            actual: ResourceVersion { revision: 99, .. },
            ..
        }
    ));
    assert_eq!(
        broker
            .commit_proposal(&auth, &stale_id, &stale_d, 1_115)
            .unwrap_err(),
        BrokerError::StaleVersion
    );

    // Host CommitOutcome::Denied -> CommitFailed terminal status, non-retryable
    let (denied_id, denied_d) = stage_and_approve("denied-outcome", 1_120);
    *host.force_commit_outcome.lock().unwrap() =
        Some(Ok(CommitOutcome::Denied("read-only group".to_owned())));
    assert!(matches!(
        broker.commit_proposal(&auth, &denied_id, &denied_d, 1_130),
        Err(BrokerError::HostFailed(_))
    ));
    assert!(matches!(
        broker.get_proposal(&auth, &denied_id).unwrap().status,
        ProposalStatus::CommitFailed { .. }
    ));
    assert_eq!(
        broker
            .commit_proposal(&auth, &denied_id, &denied_d, 1_135)
            .unwrap_err(),
        BrokerError::InvalidProposalTransition
    );

    // Host Err(HostError::Unavailable) -> CommitFailed, never fakes success
    let (err_id, err_d) = stage_and_approve("err-outcome", 1_140);
    *host.force_commit_outcome.lock().unwrap() =
        Some(Err(HostError::Unavailable("disk full".into())));
    assert!(matches!(
        broker.commit_proposal(&auth, &err_id, &err_d, 1_150),
        Err(BrokerError::HostFailed(_))
    ));
    assert!(matches!(
        broker.get_proposal(&auth, &err_id).unwrap().status,
        ProposalStatus::CommitFailed { .. }
    ));

    // Version drift between approval and commit
    let (drift_id, drift_d) = stage_and_approve("drift", 1_160);
    host.bump_version("ITEM0001", ResourceVersion::new(5));
    assert_eq!(
        broker
            .commit_proposal(&auth, &drift_id, &drift_d, 1_170)
            .unwrap_err(),
        BrokerError::StaleVersion
    );

    // Reject prevents approve and commit
    let rej_resp = call_tool(
        &broker,
        &session.token,
        "propose_remove_tags",
        json!({ "key": "ITEM0001", "tags": ["old"] }),
        1_180,
    );
    let rej_d = ProposalDigest::new(
        rej_resp["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    let rej_id = broker
        .list_proposals(&auth, Some(&session.session_id))
        .unwrap()
        .into_iter()
        .find(|p| p.digest == rej_d)
        .unwrap()
        .id;
    broker
        .reject_proposal(&auth, &rej_id, "user declined", 1_185)
        .unwrap();
    assert_eq!(
        broker.approve_proposal(&auth, &rej_id, 1_190).unwrap_err(),
        BrokerError::InvalidProposalTransition
    );
    assert_eq!(
        broker
            .commit_proposal(&auth, &rej_id, &rej_d, 1_195)
            .unwrap_err(),
        BrokerError::InvalidProposalTransition
    );
}

#[test]
fn concurrent_double_commit_executes_at_most_once() {
    let (host, broker, auth) = setup_fixture();
    *host.commit_delay.lock().unwrap() = Some(Duration::from_millis(50));
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();
    let resp = call_tool(
        &broker,
        &session.token,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["race"] }),
        1_010,
    );
    let digest = ProposalDigest::new(
        resp["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    let prop_id = broker.list_proposals(&auth, Some(&session.session_id)).unwrap()[0]
        .id
        .clone();
    broker.approve_proposal(&auth, &prop_id, 1_020).unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let auth_arc = Arc::new(auth);
    let mut handles = Vec::new();
    for _ in 0..2 {
        let b = Arc::clone(&broker);
        let a = Arc::clone(&auth_arc);
        let p = prop_id.clone();
        let d = digest.clone();
        let bar = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            b.commit_proposal(&a, &p, &d, 1_030)
        }));
    }
    let r1 = handles.remove(0).join().unwrap();
    let r2 = handles.remove(0).join().unwrap();
    assert_eq!(usize::from(r1.is_ok()) + usize::from(r2.is_ok()), 1);
    assert_eq!(
        usize::from(matches!(r1, Err(BrokerError::ProposalAlreadyCommitted)))
            + usize::from(matches!(r2, Err(BrokerError::ProposalAlreadyCommitted))),
        1
    );
    assert_eq!(host.commit_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn revocation_covers_pending_active_inflight_read_and_inflight_commit() {
    let (host, broker, auth) = setup_fixture();

    // Pending session denied before activation and cannot be activated after revocation.
    let pending = broker
        .register_pending_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();
    assert_eq!(
        broker.session_state(&auth, &pending.session_id).unwrap(),
        SessionState::Pending
    );
    assert_eq!(
        call_tool(
            &broker,
            &pending.token,
            "get_item",
            json!({ "key": "ITEM0001" }),
            1_010
        )["error"]["message"],
        "session is pending activation"
    );
    let rev_pending = broker
        .revoke_session(&auth, &pending.session_id, "cancelled startup", 1_020)
        .unwrap();
    assert_eq!(rev_pending.sessions_revoked, 1);
    assert_eq!(rev_pending.pending_sessions_revoked, 1);
    assert_eq!(
        broker
            .activate_session(&auth, &pending.session_id, 1_030)
            .unwrap_err(),
        BrokerError::SessionRevoked
    );

    // Active session revocation invalidates both pending and approved proposals.
    let active = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();
    let p_pending = call_tool(
        &broker,
        &active.token,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["a"] }),
        1_050,
    );
    let p_approved = call_tool(
        &broker,
        &active.token,
        "propose_add_note",
        json!({ "key": "ITEM0001", "body": "b" }),
        1_060,
    );
    let d_pending = ProposalDigest::new(
        p_pending["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    let d_approved = ProposalDigest::new(
        p_approved["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    let props = broker.list_proposals(&auth, Some(&active.session_id)).unwrap();
    let id_pending = props.iter().find(|p| p.digest == d_pending).unwrap().id.clone();
    let id_approved = props.iter().find(|p| p.digest == d_approved).unwrap().id.clone();
    broker.approve_proposal(&auth, &id_approved, 1_070).unwrap();

    let rev_active = broker
        .revoke_session(&auth, &active.session_id, "user revoked", 1_080)
        .unwrap();
    assert_eq!(rev_active.proposals_revoked, 2);
    assert_eq!(
        broker.approve_proposal(&auth, &id_pending, 1_090).unwrap_err(),
        BrokerError::SessionRevoked
    );
    assert_eq!(
        broker
            .commit_proposal(&auth, &id_approved, &d_approved, 1_100)
            .unwrap_err(),
        BrokerError::SessionRevoked
    );

    // In-flight read revoked mid-call fails closed.
    let inflight_read = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();
    let auth_arc = Arc::new(auth);
    {
        let b = Arc::clone(&broker);
        let a = Arc::clone(&auth_arc);
        let sid = inflight_read.session_id.clone();
        *host.on_read_hook.lock().unwrap() = Some(Box::new(move || {
            b.revoke_session(&a, &sid, "revoked mid-read", 1_110).unwrap();
        }));
    }
    assert_eq!(
        call_tool(
            &broker,
            &inflight_read.token,
            "get_item",
            json!({ "key": "ITEM0001" }),
            1_110
        )["error"]["message"],
        "session has been revoked"
    );

    // In-flight commit revoked right before host commit fails closed with 0 commits.
    let inflight_commit = broker
        .create_session(&auth_arc, default_scope(), 60_000, 1_200)
        .unwrap();
    let p_race = call_tool(
        &broker,
        &inflight_commit.token,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["never"] }),
        1_210,
    );
    let d_race = ProposalDigest::new(
        p_race["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    let id_race = broker
        .list_proposals(&auth_arc, Some(&inflight_commit.session_id))
        .unwrap()[0]
        .id
        .clone();
    broker.approve_proposal(&auth_arc, &id_race, 1_220).unwrap();
    {
        let b = Arc::clone(&broker);
        let a = Arc::clone(&auth_arc);
        let sid = inflight_commit.session_id.clone();
        *host.on_version_hook.lock().unwrap() = Some(Box::new(move || {
            b.revoke_session(&a, &sid, "revoked mid-commit", 1_230)
                .unwrap();
        }));
    }
    assert_eq!(
        broker
            .commit_proposal(&auth_arc, &id_race, &d_race, 1_230)
            .unwrap_err(),
        BrokerError::SessionRevoked
    );
    assert_eq!(host.commit_calls.load(Ordering::SeqCst), 0);

    // revoke_all_sessions sweeps both pending and active sessions.
    let p_sess = broker
        .register_pending_session(&auth_arc, default_scope(), 60_000, 2_000)
        .unwrap();
    let a_sess = broker
        .create_session(&auth_arc, default_scope(), 60_000, 2_000)
        .unwrap();
    let _ = call_tool(
        &broker,
        &a_sess.token,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["sweep"] }),
        2_010,
    );
    let report = broker
        .revoke_all_sessions(&auth_arc, "emergency stop", 2_020)
        .unwrap();
    assert_eq!(report.sessions_revoked, 2);
    assert_eq!(report.pending_sessions_revoked, 1);
    assert_eq!(report.proposals_revoked, 1);
    assert!(matches!(
        broker.session_state(&auth_arc, &p_sess.session_id).unwrap(),
        SessionState::Revoked { .. }
    ));
    assert!(matches!(
        broker.session_state(&auth_arc, &a_sess.session_id).unwrap(),
        SessionState::Revoked { .. }
    ));

    // Expired and unauthorized tokens fail closed.
    let short = broker
        .create_session(&auth_arc, default_scope(), 500, 3_000)
        .unwrap();
    assert_eq!(
        call_tool(
            &broker,
            &short.token,
            "get_item",
            json!({ "key": "ITEM0001" }),
            3_500
        )["error"]["message"],
        "session has expired"
    );
    let bogus = SessionToken::from_raw("zcs_00000000000000000000000000000000").unwrap();
    assert_eq!(
        call_tool(&broker, &bogus, "get_item", json!({ "key": "ITEM0001" }), 3_010)["error"]["message"],
        "authentication failed"
    );
}

#[test]
fn pipe_only_reader_writer_framing_works_end_to_end() {
    let (_host, broker, auth) = setup_fixture();
    let session = broker
        .create_session(&auth, default_scope(), 60_000, 1_000)
        .unwrap();
    let input = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        "{bad json".to_string(),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "get_file_path", "arguments": { "key": "ITEM0001" } } }).to_string(),
    ]
    .join("\n")
        + "\n";
    let mut out = Vec::new();
    broker
        .serve_session_reader_writer(&session.token, Cursor::new(input.as_bytes()), &mut out, || {
            1_010
        })
        .unwrap();
    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[1]["error"]["code"], -32700);
    assert_eq!(lines[2]["error"]["code"], -32003);
}
