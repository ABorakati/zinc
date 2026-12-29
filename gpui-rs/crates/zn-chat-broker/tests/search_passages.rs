//! Integration tests for `search_passages`, scoped FTS (5,000 items & 12,000-item timing),
//! `QueryEmbedder` hybrid RRF, top-3 line mapping cap, and `find_in_paper` chunk fallback.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};
use zn_base::traits::SqlValue;
use zn_chat_broker::{
    AttachmentKey, BrokerConfig, ChatBroker, HostError, ItemKey, LibraryId, MappedPassageLines,
    PaperFindProjection, PdfBackend, PdfInspectProjection, PdfPageImageProjection, QueryEmbedder,
    ReadTool, ResourceTarget, SessionScope, SingleConnDb, ZincAdapterConfig, ZincHostAdapter,
    SEMANTIC_OFF_NOTICE,
};
use zn_search::semantic::simd::quantize_i8_256;
use zn_search::semantic::store::{ensure_semantic_schema, set_meta};
use zn_search::semantic::EMBED_DIM;

struct StaticEmbedder {
    vec: Vec<f32>,
    model_version: String,
}

impl QueryEmbedder for StaticEmbedder {
    fn embed_query(&self, _text: &str) -> Option<(Vec<f32>, String)> {
        Some((self.vec.clone(), self.model_version.clone()))
    }
}

struct MappingCountingPdfBackend {
    map_calls: AtomicUsize,
}

impl PdfBackend for MappingCountingPdfBackend {
    fn inspect_pdf(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _page: Option<u32>,
        _mode: Option<&str>,
    ) -> Result<PdfInspectProjection, HostError> {
        Err(HostError::Unavailable("not used".to_owned()))
    }

    fn render_page(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        _page: u32,
    ) -> Result<PdfPageImageProjection, HostError> {
        Err(HostError::Unavailable("not used".to_owned()))
    }

    fn find_in_paper(
        &self,
        target: &ResourceTarget,
        _resolved_path: &str,
        query: &str,
        _limit: u32,
    ) -> Result<PaperFindProjection, HostError> {
        let ResourceTarget::Attachment {
            library_id,
            attachment_key,
            parent_item_key,
        } = target
        else {
            return Err(HostError::Denied("attachment required".to_owned()));
        };
        Ok(PaperFindProjection {
            library_id: *library_id,
            attachment_key: attachment_key.clone(),
            parent_item_key: parent_item_key.clone(),
            query: query.to_owned(),
            total_lines: 10,
            needs_ocr: false,
            notice: None,
            matches: Vec::new(), // triggers chunk fallback
        })
    }

    fn map_passage_to_lines(
        &self,
        _target: &ResourceTarget,
        _resolved_path: &str,
        page: u32,
        passage: &str,
    ) -> Result<Option<MappedPassageLines>, HostError> {
        self.map_calls.fetch_add(1, Ordering::Relaxed);
        Ok(Some(MappedPassageLines {
            page,
            start_line: 12,
            end_line: 14,
            section: Some("Methods".to_owned()),
            passage: Some(passage.to_owned()),
        }))
    }
}

fn seed_bulk_items(db: &SingleConnDb, total: usize, weak_keys: &[&str]) {
    let weak_owned: Vec<String> = weak_keys.iter().map(|s| (*s).to_owned()).collect();
    db.with_conn(move |conn| {
        conn.begin_transaction().map_err(|e| HostError::Internal(e.to_string()))?;
        for i in 0..total {
            let key = format!("BK{i:06}");
            let title = format!("Protocol protocol protocol study {i}");
            let data = json!({
                "itemType": "journalArticle",
                "title": title,
                "abstractNote": "protocol protocol protocol protocol",
            })
            .to_string();
            conn.execute(
                "INSERT INTO items(key, library_id, item_type, title, data, date_added, date_modified, deleted, version)
                 VALUES(?, 1, 'journalArticle', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, 1)",
                &[
                    SqlValue::Text(key.clone()),
                    SqlValue::Text(title.clone()),
                    SqlValue::Text(data),
                ],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
            let rowid = conn
                .query_rows(
                    "SELECT rowid FROM items WHERE key = ?",
                    &[SqlValue::Text(key)],
                )
                .map_err(|e| HostError::Internal(e.to_string()))?[0]
                .get_i64("rowid")
                .unwrap();
            conn.execute(
                "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext)
                 VALUES(?, ?, '', 'protocol protocol protocol', '', '', '', '')",
                &[SqlValue::Integer(rowid), SqlValue::Text(title)],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
        }
        for (idx, wk) in weak_owned.iter().enumerate() {
            let att_key = format!("ATTW{idx:04}");
            let title = format!("Unrelated title {idx}");
            let data = json!({ "itemType": "journalArticle", "title": title }).to_string();
            conn.execute(
                "INSERT INTO items(key, library_id, item_type, title, data, date_added, date_modified, deleted, version)
                 VALUES(?, 1, 'journalArticle', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, 1)",
                &[
                    SqlValue::Text(wk.clone()),
                    SqlValue::Text(title),
                    SqlValue::Text(data),
                ],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
            let rowid = conn
                .query_rows(
                    "SELECT rowid FROM items WHERE key = ?",
                    &[SqlValue::Text(wk.clone())],
                )
                .map_err(|e| HostError::Internal(e.to_string()))?[0]
                .get_i64("rowid")
                .unwrap();
            let ft = format!(
                "Page one intro.\x0cPage two mentions protocol once in passing for paper {idx}."
            );
            conn.execute(
                "INSERT INTO items(key, library_id, item_type, parent_key, title, data, date_added, date_modified, deleted, version)
                 VALUES(?, 1, 'attachment', ?, 'paper.pdf', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, 1)",
                &[SqlValue::Text(att_key.clone()), SqlValue::Text(wk.clone())],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
            conn.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path)
                 VALUES(?, 'imported_file', 'application/pdf', 'mem://paper.pdf')",
                &[SqlValue::Text(att_key.clone())],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
            conn.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
                 VALUES(?, ?, 'pdf', '2026-01-01T00:00:00Z')",
                &[SqlValue::Text(att_key), SqlValue::Text(ft)],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
            conn.execute(
                "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext)
                 VALUES(?, '', '', '', '', '', '', ?)",
                &[
                    SqlValue::Integer(rowid),
                    SqlValue::Text(format!("intro protocol paper {idx}")),
                ],
            )
            .map_err(|e| HostError::Internal(e.to_string()))?;
        }
        conn.commit().map_err(|e| HostError::Internal(e.to_string()))?;
        Ok(())
    })
    .unwrap();
}

fn call_mcp(
    broker: &ChatBroker,
    token: &zn_chat_broker::SessionToken,
    name: &str,
    args: Value,
) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    })
    .to_string();
    let raw = broker.handle_mcp_jsonrpc(token, &req, 2_000).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn make_scope(item_keys: &[&str], att_keys: &[&str]) -> SessionScope {
    let mut allowed_items = BTreeSet::new();
    for k in item_keys {
        allowed_items.insert(ItemKey::new(k).unwrap());
    }
    let mut allowed_attachments = BTreeSet::new();
    for a in att_keys {
        allowed_attachments.insert(AttachmentKey::new(a).unwrap());
    }
    let mut allowed_read_tools = BTreeSet::new();
    allowed_read_tools.insert(ReadTool::SearchLibrary);
    allowed_read_tools.insert(ReadTool::SearchPassages);
    allowed_read_tools.insert(ReadTool::FindInPaper);
    SessionScope {
        library_id: LibraryId::new(1).unwrap(),
        allowed_items,
        allowed_notes: BTreeSet::new(),
        allowed_attachments,
        attachment_parents: BTreeMap::new(),
        allowed_read_tools,
        allowed_proposal_kinds: BTreeSet::new(),
        allow_library_scoped_search: true,
        library_access: Default::default(),
    }
}

#[test]
fn scoped_fts_and_search_passages_find_all_3_weak_matches_in_5000_item_library() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let weak = ["WEAK0001", "WEAK0002", "WEAK0003"];
    seed_bulk_items(&db, 5_000, &weak);

    let pdf_backend = Arc::new(MappingCountingPdfBackend {
        map_calls: AtomicUsize::new(0),
    });
    let adapter = Arc::new(ZincHostAdapter::new(
        db.clone(),
        ZincAdapterConfig::default(),
        Some(pdf_backend.clone()),
    ));
    let (broker, auth) =
        ChatBroker::new(adapter.clone(), adapter, BrokerConfig::default()).unwrap();
    let scope = make_scope(&weak, &["ATTW0000", "ATTW0001", "ATTW0002"]);
    let handle = broker.create_session(&auth, scope, 60_000, 1_000).unwrap();

    // search_library must find ALL 3 weaker matches despite 5,000 stronger out-of-scope matches.
    let lib_res = call_mcp(
        &broker,
        &handle.token,
        "search_library",
        json!({ "query": "protocol", "limit": 20 }),
    );
    assert!(lib_res.get("error").is_none(), "{lib_res}");
    let lib_hits = lib_res["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(lib_hits.len(), 3, "must find all 3 scoped items: {lib_res}");

    // search_passages with no embedder reports semantic off and still finds ALL 3 with top-3 line mapping.
    let pass_res = call_mcp(
        &broker,
        &handle.token,
        "search_passages",
        json!({ "query": "protocol", "limit": 10 }),
    );
    assert!(pass_res.get("error").is_none(), "{pass_res}");
    let sc = &pass_res["result"]["structuredContent"];
    assert_eq!(sc["semanticUsed"], false);
    assert_eq!(sc["notice"], SEMANTIC_OFF_NOTICE);
    let hits = sc["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits[0]["citation"].as_str().unwrap().contains("#L12-L14"));
    assert!(pdf_backend.map_calls.load(Ordering::Relaxed) <= 3);

    // Out-of-scope keys filter is refused.
    let denied = call_mcp(
        &broker,
        &handle.token,
        "search_passages",
        json!({ "query": "protocol", "keys": ["BK000001"] }),
    );
    assert!(
        denied.get("error").is_some(),
        "expected scope refusal: {denied}"
    );

    // find_in_paper falls back to this paper's own chunks when word search returns empty.
    let found = call_mcp(
        &broker,
        &handle.token,
        "find_in_paper",
        json!({ "key": "ATTW0000", "query": "protocol", "limit": 5 }),
    );
    assert!(found.get("error").is_none(), "{found}");
    let matches = found["result"]["structuredContent"]["matches"]
        .as_array()
        .unwrap();
    assert!(
        !matches.is_empty(),
        "expected chunk fallback match: {found}"
    );
    assert_eq!(matches[0]["kind"], "chunk");
    assert!(matches[0]["citation"].as_str().unwrap().contains("#p=2"));
}

#[test]
fn search_passages_semantic_fusion_and_model_version_mismatch() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let weak = ["SEMI0001", "SEMI0002"];
    seed_bulk_items(&db, 10, &weak);

    let mut q_vec = vec![0.0f32; EMBED_DIM];
    q_vec[0] = 1.0;
    let q_i8 = quantize_i8_256(&q_vec, None);
    let emb_blob: Vec<u8> = q_i8.iter().map(|&b| b as u8).collect();
    db.with_conn(move |conn| {
        ensure_semantic_schema(conn).map_err(|e| HostError::Internal(e.to_string()))?;
        set_meta(conn, "modelVersion", "zinc-hash-256/1")
            .map_err(|e| HostError::Internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO itemEmbeddings(item_key, chunk_index, embedding, attachment_key, page_num)
             VALUES('SEMI0002', 0, ?, 'ATTW0001', 2)",
            &[SqlValue::Blob(emb_blob)],
        )
        .map_err(|e| HostError::Internal(e.to_string()))?;
        Ok(())
    })
    .unwrap();

    // Mismatched model version falls back to full-text only.
    let mismatch_emb = Arc::new(StaticEmbedder {
        vec: q_vec.clone(),
        model_version: "other-model/9".to_owned(),
    });
    let adapter_mm = Arc::new(ZincHostAdapter::new_with_embedder(
        db.clone(),
        ZincAdapterConfig::default(),
        None,
        Some(mismatch_emb),
    ));
    let (broker_mm, auth_mm) =
        ChatBroker::new(adapter_mm.clone(), adapter_mm, BrokerConfig::default()).unwrap();
    let h_mm = broker_mm
        .create_session(&auth_mm, make_scope(&weak, &[]), 60_000, 1_000)
        .unwrap();
    let res_mm = call_mcp(
        &broker_mm,
        &h_mm.token,
        "search_passages",
        json!({ "query": "protocol" }),
    );
    assert_eq!(res_mm["result"]["structuredContent"]["semanticUsed"], false);
    assert_eq!(
        res_mm["result"]["structuredContent"]["notice"],
        SEMANTIC_OFF_NOTICE
    );

    // Matching model version fuses semantic + fulltext hits!
    let match_emb = Arc::new(StaticEmbedder {
        vec: q_vec,
        model_version: "zinc-hash-256/1".to_owned(),
    });
    let adapter_ok = Arc::new(ZincHostAdapter::new_with_embedder(
        db,
        ZincAdapterConfig::default(),
        None,
        Some(match_emb),
    ));
    let (broker_ok, auth_ok) =
        ChatBroker::new(adapter_ok.clone(), adapter_ok, BrokerConfig::default()).unwrap();
    let h_ok = broker_ok
        .create_session(&auth_ok, make_scope(&weak, &[]), 60_000, 1_000)
        .unwrap();
    let res_ok = call_mcp(
        &broker_ok,
        &h_ok.token,
        "search_passages",
        json!({ "query": "protocol" }),
    );
    assert_eq!(res_ok["result"]["structuredContent"]["semanticUsed"], true);
    let hits = res_ok["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert!(
        hits.iter()
            .any(|h| h["key"] == "SEMI0002" && h["matchedBy"] == "hybrid"),
        "expected hybrid match for SEMI0002: {res_ok}"
    );
}

#[test]
fn search_passages_12k_items_timing() {
    let db = Arc::new(SingleConnDb::open_in_memory().unwrap());
    let weak = ["TIMED001", "TIMED002", "TIMED003"];
    seed_bulk_items(&db, 12_000, &weak);

    let adapter = Arc::new(ZincHostAdapter::new(db, ZincAdapterConfig::default(), None));
    let (broker, auth) =
        ChatBroker::new(adapter.clone(), adapter, BrokerConfig::default()).unwrap();
    let handle = broker
        .create_session(&auth, make_scope(&weak, &[]), 60_000, 1_000)
        .unwrap();

    let t0 = Instant::now();
    let res = call_mcp(
        &broker,
        &handle.token,
        "search_passages",
        json!({ "query": "protocol", "limit": 10 }),
    );
    let elapsed = t0.elapsed();
    assert!(res.get("error").is_none(), "{res}");
    assert_eq!(
        res["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    eprintln!(
        "search_passages 12k items elapsed: {:.2} ms",
        elapsed.as_secs_f64() * 1000.0
    );
}
