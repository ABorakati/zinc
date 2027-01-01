//! Integration tests for `read_paper`, `find_in_paper`, and `get_figure` broker tools.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use zn_chat_broker::{
    AttachmentKey, BrokerConfig, ChatBroker, HostCommitPort, HostError, HostReadOutput,
    HostReadPort, ItemKey, LibraryId, PaperFigureProjection, PaperFigureSummaryProjection,
    PaperFindHitProjection, PaperFindProjection, PaperLineProjection, PaperReadProjection,
    PaperSectionProjection, PdfBackend, PdfInspectProjection, PdfPageImageProjection,
    ReadPaperRequest, ReadTool, ResolvedResource, ResourceLookup, ResourceTarget, ResourceVersion,
    ScopedReadRequest, SessionScope,
};

struct NoopCommit;
impl HostCommitPort for NoopCommit {
    fn current_version(&self, _target: &ResourceTarget) -> Result<ResourceVersion, HostError> {
        Ok(ResourceVersion::new(1))
    }

    fn commit_proposal(
        &self,
        _req: &zn_chat_broker::CommitRequest,
    ) -> Result<zn_chat_broker::CommitOutcome, HostError> {
        Err(HostError::Denied("read-only test".to_owned()))
    }
}

struct StubPdfBackend;
impl PdfBackend for StubPdfBackend {
    fn inspect_pdf(
        &self,
        target: &ResourceTarget,
        _resolved_path: &str,
        _page: Option<u32>,
        _mode: Option<&str>,
    ) -> Result<PdfInspectProjection, HostError> {
        let ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        } = target
        else {
            return Err(HostError::Denied("not an attachment".to_owned()));
        };
        Ok(PdfInspectProjection {
            library_id: *library_id,
            attachment_key: attachment_key.clone(),
            parent_item_key: parent_item_key.clone(),
            page_count: 3,
            title: Some("Minimal".to_owned()),
            author: None,
            outline: Vec::new(),
            page: None,
            page_text: None,
            evidence: None,
        })
    }

    fn render_page(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _page: u32,
    ) -> Result<PdfPageImageProjection, HostError> {
        Err(HostError::Unavailable("not used".to_owned()))
    }
}

struct PaperMockHost {
    records: Mutex<HashMap<String, ResolvedResource>>,
}

impl PaperMockHost {
    fn new(records: Vec<ResolvedResource>) -> Self {
        let mut map = HashMap::new();
        for r in records {
            map.insert(r.target.primary_key().to_owned(), r);
        }
        Self {
            records: Mutex::new(map),
        }
    }
}

impl HostReadPort for PaperMockHost {
    fn resolve_resource(&self, lookup: &ResourceLookup) -> Result<ResolvedResource, HostError> {
        self.records
            .lock()
            .unwrap()
            .get(&lookup.key)
            .cloned()
            .ok_or(HostError::NotFound)
    }

    fn execute_read(&self, req: &ScopedReadRequest) -> Result<HostReadOutput, HostError> {
        match req {
            ScopedReadRequest::ReadPaper {
                target,
                from_line,
                to_line,
                ..
            } => {
                let ResourceTarget::Attachment {
                    library_id,
                    attachment_key,
                    parent_item_key,
                } = target
                else {
                    return Err(HostError::Denied("attachment required".to_owned()));
                };
                let key_str = parent_item_key
                    .as_ref()
                    .map(ItemKey::as_str)
                    .unwrap_or_else(|| attachment_key.as_str());
                let all_lines: Vec<PaperLineProjection> = (1u32..=10)
                    .map(|n| PaperLineProjection {
                        line: n,
                        page: if n <= 5 { 1 } else { 2 },
                        page_label: if n <= 5 { "1".to_owned() } else { "2".to_owned() },
                        kind: "text".to_owned(),
                        section: Some("Results".to_owned()),
                        text: format!("Observed measurement {n} confirmed the hypothesis."),
                        citation: Some(format!("cite:{key_str}#L{n}")),
                    })
                    .collect();
                let is_overview = from_line.is_none() && to_line.is_none();
                let (lines, f_out, t_out, next_from, truncated, cite) = if is_overview {
                    (Vec::new(), None, None, Some(1), false, None)
                } else {
                    let s = from_line.unwrap_or(1).max(1) as usize;
                    let e = to_line.unwrap_or(s as u32 + 2).min(10) as usize;
                    let slice: Vec<PaperLineProjection> = all_lines
                        .iter()
                        .filter(|l| (l.line as usize) >= s && (l.line as usize) <= e)
                        .cloned()
                        .collect();
                    let next = (e < all_lines.len()).then_some((e + 1) as u32);
                    let c = Some(format!("cite:{key_str}#L{s}-L{e}"));
                    (slice, Some(s as u32), Some(e as u32), next, next.is_some(), c)
                };
                Ok(HostReadOutput::PaperRead(PaperReadProjection {
                    library_id: *library_id,
                    attachment_key: attachment_key.clone(),
                    parent_item_key: parent_item_key.clone(),
                    total_lines: 10,
                    needs_ocr: false,
                    notice: None,
                    sections: vec![PaperSectionProjection {
                        level: 2,
                        title: "Results".to_owned(),
                        start_line: 1,
                        end_line: 10,
                        page: 1,
                        page_label: "1".to_owned(),
                    }],
                    figures: vec![PaperFigureSummaryProjection {
                        label: "Figure 2".to_owned(),
                        canonical_key: "figure 2".to_owned(),
                        kind: "figure".to_owned(),
                        page: 2,
                        page_label: "2".to_owned(),
                        line: 6,
                        caption: "Growth curve".to_owned(),
                        citation: Some(format!("cite:{key_str}#fig=2")),
                    }],
                    abstract_lines: vec![all_lines[0].clone()],
                    lines,
                    from_line: f_out,
                    to_line: t_out,
                    next_from_line: next_from,
                    truncated,
                    citation: cite,
                }))
            }
            ScopedReadRequest::FindInPaper { target, query, .. } => {
                let ResourceTarget::Attachment {
                    library_id,
                    attachment_key,
                    parent_item_key,
                } = target
                else {
                    return Err(HostError::Denied("attachment required".to_owned()));
                };
                let key_str = parent_item_key
                    .as_ref()
                    .map(ItemKey::as_str)
                    .unwrap_or_else(|| attachment_key.as_str());
                Ok(HostReadOutput::PaperFind(PaperFindProjection {
                    library_id: *library_id,
                    attachment_key: attachment_key.clone(),
                    parent_item_key: parent_item_key.clone(),
                    query: query.clone(),
                    total_lines: 10,
                    needs_ocr: false,
                    notice: None,
                    matches: vec![PaperFindHitProjection {
                        line: 4,
                        page: 1,
                        page_label: "1".to_owned(),
                        kind: "text".to_owned(),
                        section: Some("Results".to_owned()),
                        text: "Observed measurement 4 confirmed the hypothesis.".to_owned(),
                        citation: Some(format!("cite:{key_str}#L4")),
                    }],
                }))
            }
            ScopedReadRequest::GetFigure { target, label } => {
                let ResourceTarget::Attachment {
                    library_id,
                    attachment_key,
                    parent_item_key,
                } = target
                else {
                    return Err(HostError::Denied("attachment required".to_owned()));
                };
                let key_str = parent_item_key
                    .as_ref()
                    .map(ItemKey::as_str)
                    .unwrap_or_else(|| attachment_key.as_str());
                let is_table = label.to_ascii_lowercase().starts_with("table")
                    || label.starts_with("tbl=");
                let (canon, kind, cite, table_md) = if is_table {
                    (
                        "table 1".to_owned(),
                        "table".to_owned(),
                        format!("cite:{key_str}#tbl=1"),
                        Some("| Model | Score |\n| --- | --- |\n| Zinc | 99 |".to_owned()),
                    )
                } else {
                    (
                        "figure 2".to_owned(),
                        "figure".to_owned(),
                        format!("cite:{key_str}#fig=2"),
                        None,
                    )
                };
                Ok(HostReadOutput::PaperFigure(PaperFigureProjection {
                    library_id: *library_id,
                    attachment_key: attachment_key.clone(),
                    parent_item_key: parent_item_key.clone(),
                    label: label.clone(),
                    canonical_key: canon,
                    kind,
                    page: 2,
                    page_label: "2".to_owned(),
                    line: 6,
                    caption: "Measured growth curve".to_owned(),
                    table_markdown: table_md,
                    citation: Some(cite),
                    mime_type: Some("image/png".to_owned()),
                    data_base64: Some("iVBORw0KGgo=".to_owned()),
                    width: Some(800),
                    height: Some(400),
                }))
            }
            _ => Err(HostError::Denied("unexpected request".to_owned())),
        }
    }
}

fn setup_broker() -> (
    ChatBroker,
    zn_chat_broker::SessionToken,
) {
    let lib = LibraryId::new(1).unwrap();
    let item_key = ItemKey::new("ITEM1111").unwrap();
    let att_ok = AttachmentKey::new("ATTOK111").unwrap();
    let att_other = AttachmentKey::new("ATTOUT99").unwrap();

    let host = Arc::new(PaperMockHost::new(vec![
        ResolvedResource {
            library_id: lib,
            target: ResourceTarget::Attachment {
                library_id: lib,
                attachment_key: att_ok.clone(),
                parent_item_key: Some(item_key.clone()),
            },
            version: ResourceVersion::new(1),
        },
        ResolvedResource {
            library_id: lib,
            target: ResourceTarget::Attachment {
                library_id: lib,
                attachment_key: att_other,
                parent_item_key: None,
            },
            version: ResourceVersion::new(1),
        },
    ]));

    let (broker, auth) =
        ChatBroker::new(host, Arc::new(NoopCommit), BrokerConfig::default()).unwrap();

    let mut allowed_items = BTreeSet::new();
    allowed_items.insert(item_key.clone());
    let mut allowed_attachments = BTreeSet::new();
    allowed_attachments.insert(att_ok.clone());
    let mut attachment_parents = BTreeMap::new();
    attachment_parents.insert(att_ok, item_key);
    let mut allowed_read_tools = BTreeSet::new();
    allowed_read_tools.insert(ReadTool::ReadPaper);
    allowed_read_tools.insert(ReadTool::FindInPaper);
    allowed_read_tools.insert(ReadTool::GetFigure);

    let scope = SessionScope {
        library_id: lib,
        allowed_items,
        allowed_notes: BTreeSet::new(),
        allowed_attachments,
        attachment_parents,
        allowed_read_tools,
        allowed_proposal_kinds: BTreeSet::new(),
        allow_library_scoped_search: false,
        library_access: Default::default(),
    };
    let handle = broker.create_session(&auth, scope, 60_000, 1_000).unwrap();
    (broker, handle.token)
}

fn call_tool(broker: &ChatBroker, token: &zn_chat_broker::SessionToken, name: &str, args: Value) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": args,
        }
    })
    .to_string();
    let raw = broker.handle_mcp_jsonrpc(token, &req, 2_000).unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn read_paper_overview_and_paging_and_scope_refusal() {
    let (broker, token) = setup_broker();

    let overview = call_tool(&broker, &token, "read_paper", json!({ "key": "ATTOK111" }));
    assert!(overview.get("error").is_none(), "{overview}");
    let sc = &overview["result"]["structuredContent"];
    assert_eq!(sc["totalLines"], 10);
    assert_eq!(sc["sections"][0]["title"], "Results");
    assert_eq!(sc["figures"][0]["citation"], "cite:ITEM1111#fig=2");
    assert_eq!(sc["nextFromLine"], 1);

    let page = call_tool(
        &broker,
        &token,
        "read_paper",
        json!({ "key": "ATTOK111", "from_line": 2, "to_line": 4 }),
    );
    assert!(page.get("error").is_none(), "{page}");
    let psc = &page["result"]["structuredContent"];
    assert_eq!(psc["fromLine"], 2);
    assert_eq!(psc["toLine"], 4);
    assert_eq!(psc["nextFromLine"], 5);
    assert_eq!(psc["truncated"], true);
    assert_eq!(psc["citation"], "cite:ITEM1111#L2-L4");
    assert!(psc["formattedText"].as_str().unwrap().contains("2| Observed measurement 2"));

    // Out-of-scope attachment is refused.
    let denied = call_tool(&broker, &token, "read_paper", json!({ "key": "ATTOUT99" }));
    assert!(denied.get("error").is_some(), "expected scope refusal: {denied}");

    // Invalid range (from_line > to_line) is refused.
    let bad_range = call_tool(
        &broker,
        &token,
        "read_paper",
        json!({ "key": "ATTOK111", "from_line": 5, "to_line": 2 }),
    );
    assert!(bad_range["result"]["isError"] == true, "expected bad range refusal: {bad_range}");
}

#[test]
fn find_in_paper_and_get_figure_return_citations_and_mcp_image() {
    let (broker, token) = setup_broker();

    let found = call_tool(
        &broker,
        &token,
        "find_in_paper",
        json!({ "key": "ATTOK111", "query": "measurement", "limit": 5 }),
    );
    assert!(found.get("error").is_none(), "{found}");
    assert_eq!(found["result"]["structuredContent"]["matches"][0]["citation"], "cite:ITEM1111#L4");
    assert!(
        found["result"]["structuredContent"]["matches"][0]["numbered"]
            .as_str()
            .unwrap()
            .starts_with("4| ")
    );

    let fig = call_tool(
        &broker,
        &token,
        "get_figure",
        json!({ "key": "ATTOK111", "label": "Figure 2" }),
    );
    assert!(fig.get("error").is_none(), "{fig}");
    assert_eq!(fig["result"]["structuredContent"]["citation"], "cite:ITEM1111#fig=2");
    let content = fig["result"]["content"].as_array().unwrap();
    assert!(
        content.iter().any(|c| c["type"] == "image" && c["mimeType"] == "image/png"),
        "expected MCP image content block: {fig}"
    );

    let tbl = call_tool(
        &broker,
        &token,
        "get_figure",
        json!({ "key": "ATTOK111", "label": "Table 1" }),
    );
    assert!(tbl.get("error").is_none(), "{tbl}");
    assert_eq!(tbl["result"]["structuredContent"]["citation"], "cite:ITEM1111#tbl=1");
    assert!(
        tbl["result"]["structuredContent"]["tableMarkdown"]
            .as_str()
            .unwrap()
            .contains("| Zinc | 99 |")
    );
}

#[test]
fn default_pdf_backend_methods_return_unavailable() {
    let backend = StubPdfBackend;
    let target = ResourceTarget::Attachment {
        library_id: LibraryId::new(1).unwrap(),
        attachment_key: AttachmentKey::new("ATTOK111").unwrap(),
        parent_item_key: None,
    };
    assert!(matches!(
        backend.read_paper(&target, "x.pdf", &ReadPaperRequest::default()),
        Err(HostError::Unavailable(_))
    ));
    assert!(matches!(
        backend.find_in_paper(&target, "x.pdf", "q", 5),
        Err(HostError::Unavailable(_))
    ));
    assert!(matches!(
        backend.get_figure(&target, "x.pdf", "Figure 1"),
        Err(HostError::Unavailable(_))
    ));
}
