//! Real end-to-end integration tests for `ZincHostAdapter`,
//! `LoopbackMcpServer`, `StdioSessionBridge`, and `ZincChatBrokerService`
//! over synthetic in-memory and throwaway temp-file Zinc databases.

use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use zn_base::traits::SqlValue;
use zn_chat_broker::{
    AttachmentKey, BrokerConfig, BrokerError, EvidenceRef, HostError, ItemKey, LibraryId,
    LoopbackTransportConfig, PdfBackend, PdfInspectProjection, PdfOutlineEntry,
    PdfPageImageProjection, ProposalDigest, ProposalId, ProposalKind, ProposalStatus, ReadTool,
    ResourceTarget, SessionScope, SingleConnDb, StdioSessionBridge, ZincAdapterConfig,
    ZincChatBrokerService,
};
use zn_db::db::annotations::get_annotations;
use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::{GroupInfo, upsert_group_library};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::db::tags::add_tags;
use zn_ops::changes::read_changes_since;
use zn_search::search::fts::index_item;

const NOW_MS: u64 = 1_700_000_000_000;
const TTL_MS: u64 = 60_000;

fn full_scope(
    lib: u64,
    items: &[&str],
    atts: &[&str],
    parents: &[(&str, &str)],
    allow_search: bool,
) -> SessionScope {
    let mut allowed_read_tools = BTreeSet::from([
        ReadTool::GetItem,
        ReadTool::GetFulltext,
        ReadTool::GetAnnotations,
        ReadTool::PdfInspect,
        ReadTool::PdfRenderPage,
    ]);
    if allow_search {
        allowed_read_tools.insert(ReadTool::SearchLibrary);
    }
    SessionScope {
        library_id: LibraryId::new(lib).unwrap(),
        allowed_items: items.iter().map(|k| ItemKey::new(k).unwrap()).collect(),
        allowed_notes: BTreeSet::new(),
        allowed_attachments: atts
            .iter()
            .map(|k| AttachmentKey::new(k).unwrap())
            .collect(),
        attachment_parents: parents
            .iter()
            .map(|(a, p)| (AttachmentKey::new(a).unwrap(), ItemKey::new(p).unwrap()))
            .collect(),
        allowed_read_tools,
        allowed_proposal_kinds: BTreeSet::from([
            ProposalKind::UpdateItem,
            ProposalKind::AddTags,
            ProposalKind::RemoveTags,
            ProposalKind::CreateAnnotation,
            ProposalKind::AddNote,
        ]),
        allow_library_scoped_search: allow_search,
        library_access: Default::default(),
    }
}

fn seed_synthetic_library(db: &SingleConnDb) -> (u64, String) {
    db.with_conn(|sql| {
        let map_of = |v: Value| -> Map<String, Value> { v.as_object().unwrap().clone() };

        // In-scope item 1 with PDF attachment + multi-page fulltext (`\x0c` delimited)
        create_item(
            sql,
            &map_of(json!({
                "itemType": "journalArticle",
                "title": "Transformer Efficiency Survey",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                "date": "2024-03-10",
                "publicationTitle": "Journal of Systems",
                "DOI": "10.1000/test-1",
                "url": "https://example.org/paper1",
                "abstractNote": "A survey of attention efficiency and quantization."
            })),
            Some(1),
            CreateItemOptions {
                key: Some("ITEM0001".to_owned()),
                now_iso: Some("2024-03-10T00:00:00Z".to_owned()),
            },
        )
        .unwrap();
        add_tags(sql, "ITEM0001", &["ml".to_owned(), "survey".to_owned()]).unwrap();

        sql.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES('ATT00001', 'attachment', 'ITEM0001', 'paper.pdf', '{\"key\":\"ATT00001\",\"itemType\":\"attachment\",\"parentItem\":\"ITEM0001\",\"title\":\"paper.pdf\"}', '2024-03-10T00:00:00Z', '2024-03-10T00:00:00Z', 1)",
            &[],
        )
        .unwrap();
        insert_attachment_row(
            sql,
            "ATT00001",
            "imported_file",
            Some("application/pdf"),
            Some("attachments:ATT00001/paper.pdf"),
            None,
        )
        .unwrap();
        sql.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             VALUES('ATT00001', ?, 'document-worker', '2024-03-10T00:00:00Z')",
            &[SqlValue::Text(
                "Page one introduction to neural networks.\x0cPage two discusses quantization benchmarks and latency.\x0cPage three summarizes conclusions.".to_owned(),
            )],
        )
        .unwrap();
        index_item(sql, "ITEM0001").unwrap();

        // Out-of-scope item 2 in My Library with HIGHER rank for "quantization"
        create_item(
            sql,
            &map_of(json!({
                "itemType": "journalArticle",
                "title": "Quantization Quantization Quantization Deep Dive",
                "abstractNote": "Secret out-of-scope quantization quantization paper."
            })),
            Some(1),
            CreateItemOptions {
                key: Some("ITEM0002".to_owned()),
                now_iso: Some("2024-03-11T00:00:00Z".to_owned()),
            },
        )
        .unwrap();
        index_item(sql, "ITEM0002").unwrap();

        // Out-of-scope item 3 in My Library also mentioning quantization
        create_item(
            sql,
            &map_of(json!({
                "itemType": "journalArticle",
                "title": "Quantization Methods Compendium",
                "abstractNote": "Another out-of-scope quantization study."
            })),
            Some(1),
            CreateItemOptions {
                key: Some("ITEM0003".to_owned()),
                now_iso: Some("2024-03-12T00:00:00Z".to_owned()),
            },
        )
        .unwrap();
        index_item(sql, "ITEM0003").unwrap();

        // Read-only group library with item GRPITEM1 (created writable to seed, then locked read-only)
        let ro_group = upsert_group_library(
            sql,
            &GroupInfo {
                group_id: 4201,
                name: "Shared Read-Only Lab".to_owned(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        create_item(
            sql,
            &map_of(json!({
                "itemType": "journalArticle",
                "title": "Read-Only Group Paper",
                "abstractNote": "Quantization in a read-only group library."
            })),
            Some(ro_group.id),
            CreateItemOptions {
                key: Some("GRPITEM1".to_owned()),
                now_iso: Some("2024-03-13T00:00:00Z".to_owned()),
            },
        )
        .unwrap();
        index_item(sql, "GRPITEM1").unwrap();
        upsert_group_library(
            sql,
            &GroupInfo {
                group_id: 4201,
                name: "Shared Read-Only Lab".to_owned(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .unwrap();

        Ok((ro_group.id as u64, "GRPITEM1".to_owned()))
    })
    .unwrap()
}

fn fixed_clock(now_ms: u64) -> Arc<dyn Fn() -> u64 + Send + Sync> {
    Arc::new(move || now_ms)
}

fn start_service(
    db: Arc<SingleConnDb>,
    now_ms: u64,
    pdf_backend: Option<Arc<dyn PdfBackend>>,
) -> ZincChatBrokerService {
    let mut cfg = ZincAdapterConfig::default();
    let seq = Arc::new(AtomicU64::new(1));
    cfg.now_iso = Some(Arc::new(move || {
        let s = seq.fetch_add(1, Ordering::Relaxed);
        format!("2026-12-28T12:00:{:02}Z", (s % 60))
    }));
    cfg.base_dir.set(Some("/secret/storage/root"));
    let mut broker_cfg = BrokerConfig::default();
    broker_cfg
        .forbidden_secrets
        .push("zn_general_connector_secret_token_999".to_owned());
    let transport_cfg = LoopbackTransportConfig {
        now_ms: Some(fixed_clock(now_ms)),
        ..Default::default()
    };
    ZincChatBrokerService::start(db, cfg, broker_cfg, transport_cfg, pdf_backend).unwrap()
}

fn http_request(
    endpoint_url: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let host_port = endpoint_url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    let mut stream = TcpStream::connect(host_port).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        raw.push_str(&format!("Host: {host_port}\r\n"));
    }
    for (k, v) in headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str(&format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    stream.write_all(raw.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (head, resp_body) = resp.split_once("\r\n\r\n").unwrap();
    let status_line = head.lines().next().unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let parsed: Value = if resp_body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(resp_body).unwrap()
    };
    (status, parsed)
}

fn http_rpc(endpoint: &str, token: &str, req: Value) -> (u16, Value) {
    let auth = format!("Bearer {token}");
    http_request(
        endpoint,
        "POST",
        "/mcp",
        &[("Authorization", &auth)],
        &req.to_string(),
    )
}

fn http_call_tool(endpoint: &str, token: &str, id: u64, name: &str, arguments: Value) -> Value {
    let (status, resp) = http_rpc(
        endpoint,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    );
    assert_eq!(status, 200, "unexpected HTTP status for {name}: {resp}");
    resp
}

struct StubPdfBackend;

impl PdfBackend for StubPdfBackend {
    fn inspect_pdf(
        &self,
        target: &ResourceTarget,
        resolved_path: &str,
        page: Option<u32>,
        _mode: Option<&str>,
    ) -> Result<PdfInspectProjection, HostError> {
        assert!(resolved_path.contains("ATT00001"));
        let ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        } = target
        else {
            return Err(HostError::Denied("not an attachment".to_owned()));
        };
        let p = page.unwrap_or(2);
        let ev_key = parent_item_key
            .as_ref()
            .map(ItemKey::as_str)
            .unwrap_or_else(|| attachment_key.as_str());
        Ok(PdfInspectProjection {
            library_id: *library_id,
            attachment_key: attachment_key.clone(),
            parent_item_key: parent_item_key.clone(),
            page_count: 3,
            title: Some("Paper PDF".to_owned()),
            author: Some("Ada Lovelace".to_owned()),
            outline: vec![PdfOutlineEntry {
                title: "Quantization".to_owned(),
                page: 2,
            }],
            page: Some(p),
            page_text: Some(format!("Rendered text from page {p}")),
            evidence: Some(EvidenceRef::from_raw(ev_key, p).unwrap().format_ref()),
        })
    }

    fn render_page(
        &self,
        target: &ResourceTarget,
        resolved_path: &str,
        page: u32,
    ) -> Result<PdfPageImageProjection, HostError> {
        assert!(resolved_path.contains("ATT00001"));
        let ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        } = target
        else {
            return Err(HostError::Denied("not an attachment".to_owned()));
        };
        Ok(PdfPageImageProjection {
            library_id: *library_id,
            attachment_key: attachment_key.clone(),
            parent_item_key: parent_item_key.clone(),
            page,
            mime_type: "image/png".to_owned(),
            data_base64: "iVBORw0KGgo=".to_owned(),
            width: Some(100),
            height: Some(140),
        })
    }
}

#[test]
fn real_db_reads_scoped_search_evidence_and_no_path_leak() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let (_ro_lib, ro_key) = seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, None);
    let session = svc
        .open_session(
            full_scope(
                1,
                &["ITEM0001"],
                &["ATT00001"],
                &[("ATT00001", "ITEM0001")],
                true,
            ),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();
    let tok = session.token.expose_secret();
    let ep = &session.endpoint_url;

    // 1. `get_item` returns real DB metadata without leaking `base_dir` or stored path
    let item_resp = http_call_tool(ep, tok, 1, "get_item", json!({ "key": "ITEM0001" }));
    let item_sc = &item_resp["result"]["structuredContent"];
    assert_eq!(item_sc["title"], "Transformer Efficiency Survey");
    assert_eq!(item_sc["doi"], "10.1000/test-1");
    assert_eq!(item_sc["tags"], json!(["ml", "survey"]));
    assert_eq!(item_sc["attachments"][0]["key"], "ATT00001");
    assert!(!item_resp.to_string().contains("/secret/storage/root"));
    assert!(!item_resp.to_string().contains("attachments:ATT00001"));

    // 2. `get_fulltext` paginates cleanly over indexed text
    let ft_resp = http_call_tool(
        ep,
        tok,
        2,
        "get_fulltext",
        json!({ "key": "ITEM0001", "maxChars": 40, "offset": 0 }),
    );
    let ft_sc = &ft_resp["result"]["structuredContent"];
    assert_eq!(ft_sc["text"].as_str().unwrap().chars().count(), 40);
    assert_eq!(ft_sc["nextOffset"], 40);

    // 3. `pdf_inspect` without `PdfBackend` uses real `\x0c`-paginated fulltext + evidence ref
    let pdf_resp = http_call_tool(
        ep,
        tok,
        3,
        "pdf_inspect",
        json!({ "key": "ATT00001", "page": 2, "mode": "page_text" }),
    );
    let pdf_sc = &pdf_resp["result"]["structuredContent"];
    assert_eq!(pdf_sc["pageCount"], 3);
    assert_eq!(pdf_sc["page"], 2);
    assert_eq!(
        pdf_sc["pageText"],
        "Page two discusses quantization benchmarks and latency."
    );
    assert_eq!(pdf_sc["evidence"], "cite:ITEM0001#p=2");

    // 4. `pdf_render_page` without `PdfBackend` fails honestly (no mock image)
    let render_resp = http_call_tool(
        ep,
        tok,
        4,
        "pdf_render_page",
        json!({ "key": "ATT00001", "page": 1 }),
    );
    assert!(
        render_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("PdfBackend")
    );

    // 5. Scoped search with `limit: 1` MUST still return in-scope ITEM0001 even though
    //    out-of-scope ITEM0002 & ITEM0003 have higher BM25 rank for "quantization".
    let search_resp = http_call_tool(
        ep,
        tok,
        5,
        "search_library",
        json!({ "query": "quantization", "limit": 1, "offset": 0 }),
    );
    let search_sc = &search_resp["result"]["structuredContent"];
    assert_eq!(search_sc["returnedCount"], 1);
    assert!(search_sc.get("total").is_none());
    let hits = search_sc["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["key"], "ITEM0001");
    assert_eq!(hits[0]["evidence"], "cite:ITEM0001#p=2");

    // 6. Cross-library & out-of-scope reads are denied
    let oos_resp = http_call_tool(ep, tok, 6, "get_item", json!({ "key": "ITEM0002" }));
    assert_eq!(oos_resp["error"]["code"], -32003);
    let grp_resp = http_call_tool(ep, tok, 7, "get_item", json!({ "key": ro_key }));
    assert_eq!(grp_resp["error"]["code"], -32003);

    svc.shutdown(NOW_MS + 10);
}

#[test]
fn approved_proposals_commit_through_zn_ops_and_db_with_origin_and_version_checks() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let (_ro_lib, _) = seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, Some(Arc::new(StubPdfBackend)));
    let session = svc
        .open_session(
            full_scope(
                1,
                &["ITEM0001"],
                &["ATT00001"],
                &[("ATT00001", "ITEM0001")],
                true,
            ),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();
    let tok = session.token.expose_secret();
    let ep = &session.endpoint_url;

    // Host `PdfBackend` hook serves outline + rendered image without leaking local path
    let pdf_resp = http_call_tool(
        ep,
        tok,
        1,
        "pdf_inspect",
        json!({ "key": "ATT00001", "page": 2, "mode": "outline" }),
    );
    assert_eq!(
        pdf_resp["result"]["structuredContent"]["outline"][0]["title"],
        "Quantization"
    );
    assert_eq!(
        pdf_resp["result"]["structuredContent"]["evidence"],
        "cite:ITEM0001#p=2"
    );
    let render_resp = http_call_tool(
        ep,
        tok,
        2,
        "pdf_render_page",
        json!({ "key": "ATT00001", "page": 2 }),
    );
    assert_eq!(render_resp["result"]["content"][1]["type"], "image");
    assert!(!render_resp.to_string().contains("/secret/storage/root"));

    // Stage + approve + commit `UpdateItem`
    let p_upd = http_call_tool(
        ep,
        tok,
        3,
        "propose_update_item",
        json!({
            "key": "ITEM0001",
            "fields": { "title": "Transformer Efficiency Survey (Revised)" },
            "rationale": "Clarify title"
        }),
    );
    let p_upd_id = ProposalId::from_json(
        p_upd["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_upd_digest = ProposalDigest::new(
        p_upd["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    // Still untouched before approval/commit
    let before_title = db
        .with_conn(|sql| {
            Ok(
                get_item_detail(sql, "ITEM0001").unwrap().unwrap().data["title"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .unwrap();
    assert_eq!(before_title, "Transformer Efficiency Survey");

    svc.approve_proposal(&p_upd_id, NOW_MS + 1).unwrap();
    let upd_commit = svc
        .commit_proposal(&p_upd_id, &p_upd_digest, NOW_MS + 2)
        .unwrap();
    assert!(upd_commit.new_version.content_hash.is_some());

    // Double-commit is rejected (one-shot guard)
    assert_eq!(
        svc.commit_proposal(&p_upd_id, &p_upd_digest, NOW_MS + 3)
            .unwrap_err(),
        BrokerError::ProposalAlreadyCommitted
    );

    // Stage + approve + commit `AddTags` and `RemoveTags`
    let p_add_tags = http_call_tool(
        ep,
        tok,
        4,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["verified"] }),
    );
    let p_add_tags_id = ProposalId::from_json(
        p_add_tags["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_add_tags_digest = ProposalDigest::new(
        p_add_tags["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    svc.approve_proposal(&p_add_tags_id, NOW_MS + 4).unwrap();
    svc.commit_proposal(&p_add_tags_id, &p_add_tags_digest, NOW_MS + 5)
        .unwrap();

    let p_rm_tags = http_call_tool(
        ep,
        tok,
        5,
        "propose_remove_tags",
        json!({ "key": "ITEM0001", "tags": ["survey"] }),
    );
    let p_rm_tags_id = ProposalId::from_json(
        p_rm_tags["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_rm_tags_digest = ProposalDigest::new(
        p_rm_tags["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    svc.approve_proposal(&p_rm_tags_id, NOW_MS + 6).unwrap();
    svc.commit_proposal(&p_rm_tags_id, &p_rm_tags_digest, NOW_MS + 7)
        .unwrap();

    // Stage + approve + commit `AddNote` (HTML-escaped, child note persisted)
    let p_note = http_call_tool(
        ep,
        tok,
        6,
        "propose_add_note",
        json!({ "key": "ITEM0001", "body": "Key finding <script>alert(1)</script>\nLine two." }),
    );
    let p_note_id = ProposalId::from_json(
        p_note["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_note_digest = ProposalDigest::new(
        p_note["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    svc.approve_proposal(&p_note_id, NOW_MS + 8).unwrap();
    svc.commit_proposal(&p_note_id, &p_note_digest, NOW_MS + 9)
        .unwrap();

    // Stage + approve + commit `CreateAnnotation` (persisted via `zn-db`, evidence ref emitted)
    let p_ann = http_call_tool(
        ep,
        tok,
        7,
        "propose_create_annotation",
        json!({
            "key": "ATT00001",
            "page": 2,
            "annotationType": "highlight",
            "text": "quantization benchmarks",
            "comment": "Supports latency claim",
            "color": "#ffd400"
        }),
    );
    let p_ann_id = ProposalId::from_json(
        p_ann["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_ann_digest = ProposalDigest::new(
        p_ann["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    svc.approve_proposal(&p_ann_id, NOW_MS + 10).unwrap();
    svc.commit_proposal(&p_ann_id, &p_ann_digest, NOW_MS + 11)
        .unwrap();

    // Verify persisted DB state and change_log origin
    db.with_conn(|sql| {
        let detail = get_item_detail(sql, "ITEM0001").unwrap().unwrap();
        assert_eq!(
            detail.data["title"],
            "Transformer Efficiency Survey (Revised)"
        );
        let tags: BTreeSet<String> = detail.tags.into_iter().map(|t| t.tag).collect();
        assert_eq!(
            tags,
            BTreeSet::from(["ml".to_owned(), "verified".to_owned()])
        );
        assert!(detail.children.iter().any(|c| c.item_type == "note"));
        let note_row = sql
            .query_rows(
                "SELECT data FROM items WHERE parent_key = 'ITEM0001' AND item_type = 'note'",
                &[],
            )
            .unwrap();
        let note_data = note_row[0].get_str("data").unwrap();
        assert!(note_data.contains("&lt;script&gt;"));
        assert!(!note_data.contains("<script>"));

        let anns = get_annotations(sql, "ATT00001").unwrap();
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0]["pageLabel"], "2");
        assert_eq!(anns[0]["position"]["pageIndex"], 1);

        let changes = read_changes_since(sql, 0, Some(100), Some(1)).unwrap();
        assert!(
            changes.changes.iter().any(|c| c.origin == "chat-broker"),
            "expected change_log origin 'chat-broker'"
        );
        Ok(())
    })
    .unwrap();

    // `get_annotations` returns canonical `cite:ITEM0001#p=2`
    let anns_resp = http_call_tool(ep, tok, 8, "get_annotations", json!({ "key": "ATT00001" }));
    assert_eq!(
        anns_resp["result"]["structuredContent"]["annotations"][0]["evidence"],
        "cite:ITEM0001#p=2"
    );

    // Search finds the newly revised title and newly created note text
    let note_search = http_call_tool(
        ep,
        tok,
        9,
        "search_library",
        json!({ "query": "Revised", "limit": 10 }),
    );
    assert_eq!(
        note_search["result"]["structuredContent"]["returnedCount"],
        1
    );

    // Version conflict: external DB mutation makes staged proposal stale on commit
    let p_stale = http_call_tool(
        ep,
        tok,
        10,
        "propose_add_tags",
        json!({ "key": "ITEM0001", "tags": ["will-be-stale"] }),
    );
    let p_stale_id = ProposalId::from_json(
        p_stale["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let p_stale_digest = ProposalDigest::new(
        p_stale["result"]["structuredContent"]["digest"]
            .as_str()
            .unwrap(),
    );
    svc.approve_proposal(&p_stale_id, NOW_MS + 12).unwrap();

    // Mutate item directly outside the broker
    db.with_conn(|sql| {
        let mut patch = Map::new();
        patch.insert(
            "title".to_owned(),
            Value::String("External Edit".to_owned()),
        );
        zn_db::db::items::patch_item(sql, "ITEM0001", &patch).unwrap();
        Ok(())
    })
    .unwrap();

    assert_eq!(
        svc.commit_proposal(&p_stale_id, &p_stale_digest, NOW_MS + 13)
            .unwrap_err(),
        BrokerError::StaleVersion
    );
    assert!(matches!(
        svc.get_proposal(&p_stale_id).unwrap().status,
        ProposalStatus::Stale { .. }
    ));

    svc.shutdown(NOW_MS + 20);
}

#[test]
fn readonly_group_library_commit_is_refused() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let (ro_lib, ro_key) = seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, None);
    let session = svc
        .open_session(
            full_scope(ro_lib, &[&ro_key], &[], &[], false),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();
    let tok = session.token.expose_secret();
    let ep = &session.endpoint_url;

    let p = http_call_tool(
        ep,
        tok,
        1,
        "propose_add_tags",
        json!({ "key": ro_key, "tags": ["should-fail"] }),
    );
    let pid = ProposalId::from_json(
        p["result"]["structuredContent"]["proposalId"]
            .as_str()
            .unwrap(),
    );
    let digest = ProposalDigest::new(p["result"]["structuredContent"]["digest"].as_str().unwrap());
    svc.approve_proposal(&pid, NOW_MS + 1).unwrap();
    let err = svc.commit_proposal(&pid, &digest, NOW_MS + 2).unwrap_err();
    assert!(matches!(err, BrokerError::HostFailed(_)), "got {err:?}");

    db.with_conn(move |sql| {
        let d = get_item_detail(sql, &ro_key).unwrap().unwrap();
        assert!(d.tags.is_empty());
        Ok(())
    })
    .unwrap();

    svc.shutdown(NOW_MS + 5);
}

#[test]
fn loopback_http_security_auth_origin_revocation_and_stdio_bridge() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, None);
    let session = svc
        .open_session(
            full_scope(
                1,
                &["ITEM0001"],
                &["ATT00001"],
                &[("ATT00001", "ITEM0001")],
                false,
            ),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();
    let tok = session.token.expose_secret();
    let ep = &session.endpoint_url;

    // ACP config carries bearer token scoped to this session and loopback URL
    assert_eq!(session.acp_mcp_server["type"], "http");
    assert!(
        session.acp_mcp_server["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    assert_eq!(
        session.acp_mcp_server["headers"][0]["value"],
        format!("Bearer {tok}")
    );

    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18" }
    })
    .to_string();

    // Missing token -> 401
    let (s, _) = http_request(ep, "POST", "/mcp", &[], &init_body);
    assert_eq!(s, 401);

    // Wrong / general connector token -> 401
    let (s, _) = http_request(
        ep,
        "POST",
        "/mcp",
        &[(
            "Authorization",
            "Bearer zn_general_connector_secret_token_999",
        )],
        &init_body,
    );
    assert_eq!(s, 401);

    // DNS rebinding Host -> 403
    let (s, _) = http_request(
        ep,
        "POST",
        "/mcp",
        &[
            ("Host", "evil.example"),
            ("Authorization", &format!("Bearer {tok}")),
        ],
        &init_body,
    );
    assert_eq!(s, 403);

    // Cross-origin Origin -> 403
    let (s, _) = http_request(
        ep,
        "POST",
        "/mcp",
        &[
            ("Origin", "https://evil.example"),
            ("Authorization", &format!("Bearer {tok}")),
        ],
        &init_body,
    );
    assert_eq!(s, 403);

    // Wrong path / query string -> 404
    let (s, _) = http_request(
        ep,
        "POST",
        "/mcp?token=abc",
        &[("Authorization", &format!("Bearer {tok}"))],
        &init_body,
    );
    assert_eq!(s, 404);

    // Wrong HTTP method -> 405
    let (s, _) = http_request(
        ep,
        "GET",
        "/mcp",
        &[("Authorization", &format!("Bearer {tok}"))],
        "",
    );
    assert_eq!(s, 405);

    // Valid token -> 200
    let (s, body) = http_rpc(
        ep,
        tok,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
    );
    assert_eq!(s, 200);
    assert_eq!(body["result"]["serverInfo"]["name"], "zinc-chat-broker");

    // StdioSessionBridge works over reader/writer and stops on signal
    let bridge = StdioSessionBridge::new();
    let input = format!("{init_body}\n{init_body}\n");
    let mut output = Vec::new();
    bridge
        .serve(
            svc.broker(),
            &session.token,
            Cursor::new(input.as_bytes()),
            &mut output,
            || NOW_MS,
        )
        .unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
    assert_eq!(lines.len(), 2);

    // Revoke session -> immediate 401 over loopback HTTP
    svc.revoke_session(&session.session_id, "user cancelled", NOW_MS + 1)
        .unwrap();
    let (s, _) = http_rpc(
        ep,
        tok,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    );
    assert_eq!(s, 401);

    // Stop flag halts StdioSessionBridge before processing any frames
    let bridge2 = StdioSessionBridge::new();
    bridge2.stop();
    let mut out2 = Vec::new();
    bridge2
        .serve(
            svc.broker(),
            &session.token,
            Cursor::new(input.as_bytes()),
            &mut out2,
            || NOW_MS,
        )
        .unwrap();
    assert!(out2.is_empty());

    svc.shutdown(NOW_MS + 2);
}

#[test]
fn throwaway_temp_file_db_single_connection_roundtrip() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir =
        std::env::temp_dir().join(format!("zn-chat-broker-it-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("synthetic.sqlite");
    let db_path_str = db_path.to_string_lossy().into_owned();

    let db =
        Arc::new(SingleConnDb::spawn(move || RusqliteBackend::open_library(&db_path_str)).unwrap());
    seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, None);
    let session = svc
        .open_session(
            full_scope(
                1,
                &["ITEM0001"],
                &["ATT00001"],
                &[("ATT00001", "ITEM0001")],
                true,
            ),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();

    let resp = http_call_tool(
        &session.endpoint_url,
        session.token.expose_secret(),
        1,
        "search_library",
        json!({ "query": "quantization", "limit": 5 }),
    );
    assert_eq!(
        resp["result"]["structuredContent"]["hits"][0]["evidence"],
        "cite:ITEM0001#p=2"
    );

    svc.shutdown(NOW_MS + 1);
    db.close();
    drop(svc);
    drop(db);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn real_mcp_client_shapes_with_meta_and_headers_succeed() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    seed_synthetic_library(&db);
    let svc = start_service(Arc::clone(&db), NOW_MS, None);
    let session = svc
        .open_session(
            full_scope(
                1,
                &["ITEM0001"],
                &["ATT00001"],
                &[("ATT00001", "ITEM0001")],
                true,
            ),
            TTL_MS,
            NOW_MS,
        )
        .unwrap();
    let ep = &session.endpoint_url;
    let tok = session.token.expose_secret();
    let auth = format!("Bearer {tok}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Accept", "application/json, text/event-stream"),
        ("MCP-Protocol-Version", "2025-06-18"),
    ];

    // initialize with _meta, capabilities, and clientInfo
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": { "roots": { "listChanged": true } },
            "clientInfo": { "name": "claude-agent-acp", "version": "0.120.1" },
            "_meta": { "progressToken": "init-1" }
        }
    })
    .to_string();
    let (status, init_json) = http_request(ep, "POST", "/mcp", &headers, &init_body);
    assert_eq!(status, 200, "initialize failed: {init_json}");
    assert_eq!(init_json["result"]["protocolVersion"], "2025-06-18");

    // notifications/initialized -> 202 Accepted
    let notif_body = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": { "_meta": {} }
    })
    .to_string();
    let (status, _) = http_request(ep, "POST", "/mcp", &headers, &notif_body);
    assert_eq!(status, 202);

    // ping with _meta -> 200 OK {}
    let ping_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping",
        "params": { "_meta": { "progressToken": "ping-1" } }
    })
    .to_string();
    let (status, ping_json) = http_request(ep, "POST", "/mcp", &headers, &ping_body);
    assert_eq!(status, 200, "ping failed: {ping_json}");
    assert_eq!(ping_json["result"], json!({}));

    // tools/list with cursor and _meta -> 200 OK
    let list_body = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/list",
        "params": { "cursor": "", "_meta": { "progressToken": "list-1" } }
    })
    .to_string();
    let (status, list_json) = http_request(ep, "POST", "/mcp", &headers, &list_body);
    assert_eq!(status, 200, "tools/list failed: {list_json}");
    assert!(
        list_json["result"]["tools"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    // tools/call with _meta progressToken (exact shape real MCP clients send)
    let call_body = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "get_item",
            "arguments": { "key": "ITEM0001" },
            "_meta": { "progressToken": "call-4" }
        }
    })
    .to_string();
    let (status, call_json) = http_request(ep, "POST", "/mcp", &headers, &call_body);
    assert_eq!(status, 200, "tools/call with _meta failed: {call_json}");
    assert!(
        call_json.get("error").is_none(),
        "unexpected error: {call_json}"
    );
    assert_eq!(
        call_json["result"]["structuredContent"]["title"],
        "Transformer Efficiency Survey"
    );

    // tools/call with bogus unknown parameter is still rejected
    let bad_call_body = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "get_item",
            "arguments": { "key": "ITEM0001" },
            "_meta": { "progressToken": "call-5" },
            "evilParam": true
        }
    })
    .to_string();
    let (status, bad_json) = http_request(ep, "POST", "/mcp", &headers, &bad_call_body);
    assert_eq!(status, 200);
    assert_eq!(bad_json["error"]["code"], -32602);

    // DELETE /mcp -> 405 Method Not Allowed (server does not support HTTP DELETE sessions)
    let (status, _) = http_request(ep, "DELETE", "/mcp", &headers, "");
    assert_eq!(status, 405);

    svc.shutdown(NOW_MS + 1);
    db.close();
}

/// Local test helper to reconstruct a `ProposalId` from its JSON string.
trait TestProposalIdExt {
    fn from_json(s: &str) -> Self;
}

impl TestProposalIdExt for ProposalId {
    fn from_json(s: &str) -> Self {
        serde_json::from_value(Value::String(s.to_owned())).unwrap()
    }
}
