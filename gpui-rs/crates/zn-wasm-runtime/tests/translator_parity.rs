//! End-to-end Rust parity integration tests for `zn-wasm-runtime`'s pure-Rust
//! QuickJS-NG Zotero translator host against the real vendored Zotero translator
//! suite (`core/vendor/zotero/translators/`).
//!
//! Mirrors `core/test/translate/translate.test.ts` (HighWire Embedded Metadata,
//! plain webpage fallback, Atypon Journals multi-item choices + RIS chaining,
//! HTTP request cap, sandbox isolation, real Import `testCases`, Export +
//! round-trip parity across all key formats, and Search/COinS translators).
//!
//! Tests that depend on `core/vendor/zotero/translators/` gracefully skip locally
//! when the git-ignored vendor bundle is absent, and fail fast when `CI` is set.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use zn_wasm_runtime::{
    TranslatorCatalog, TranslatorRunOptions, run_import_translator_source,
    run_web_translator_with_options,
};

struct LocalFixtureServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LocalFixtureServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&str, &str, &str) -> (u16, &'static str, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local fixture server");
        let port = listener.local_addr().unwrap().port();
        listener
            .set_nonblocking(true)
            .expect("set nonblocking listener");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let h = Arc::clone(&handler);
                        thread::spawn(move || {
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut req_line = String::new();
                            if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
                                return;
                            }
                            let mut parts = req_line.split_whitespace();
                            let method = parts.next().unwrap_or("GET").to_owned();
                            let path = parts.next().unwrap_or("/").to_owned();
                            let mut content_len = 0usize;
                            loop {
                                let mut line = String::new();
                                if reader.read_line(&mut line).is_err()
                                    || line == "\r\n"
                                    || line == "\n"
                                    || line.is_empty()
                                {
                                    break;
                                }
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            let mut body_bytes = vec![0u8; content_len];
                            if content_len > 0 {
                                let _ = reader.read_exact(&mut body_bytes);
                            }
                            let body = String::from_utf8_lossy(&body_bytes).to_string();
                            let (status, content_type, resp_body) = h(&method, &path, &body);
                            let status_text = match status {
                                200 => "OK",
                                404 => "Not Found",
                                _ => "Error",
                            };
                            let resp = format!(
                                "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                                resp_body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for LocalFixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn ris_for(id: &str) -> String {
    let (title, author) = match id {
        "a1" => ("Liver outcomes after transplantation", "Smith, Jane"),
        "a2" => ("Kidney graft survival in older recipients", "Doe, John"),
        _ => ("Pancreas allocation policy", "Roe, Rita"),
    };
    format!(
        "TY  - JOUR\r\nTI  - {title}\r\nAU  - {author}\r\nPY  - 2022\r\nJO  - Journal of Tests\r\nVL  - 12\r\nIS  - 3\r\nSP  - 1\r\nEP  - 9\r\nDO  - 10.1234/{id}\r\nKW  - transplant\r\nER  - \r\n"
    )
}

fn require_catalog() -> Option<TranslatorCatalog> {
    let catalog = TranslatorCatalog::discover();
    if catalog.is_empty() {
        if std::env::var_os("CI").is_some() {
            panic!(
                "vendored Zotero translator catalog is empty under CI \
                 (fetch core/vendor/zotero via `bash scripts/zinc-vendor.sh fetch` \
                 or set ZN_TRANSLATORS_DIR)"
            );
        }
        eprintln!(
            "translator_parity: vendored Zotero translators unavailable, skipping \
             (run `bash scripts/zinc-vendor.sh fetch` to enable)"
        );
        return None;
    }
    Some(catalog)
}

#[test]
fn vendored_catalog_counts_and_types() {
    let Some(catalog) = require_catalog() else {
        return;
    };
    assert!(
        catalog.list_web().len() > 400,
        "expected > 400 web translators, got {}",
        catalog.list_web().len()
    );
    assert!(
        catalog.list_import().len() >= 25,
        "expected >= 25 import translators, got {}",
        catalog.list_import().len()
    );
    assert!(
        catalog.list_export().len() > 15,
        "expected > 15 export translators, got {}",
        catalog.list_export().len()
    );
    assert!(
        catalog.list_search().len() > 5,
        "expected > 5 search translators, got {}",
        catalog.list_search().len()
    );
}

#[test]
fn real_web_fixture_highwire_embedded_metadata_and_plain_webpage_fallback() {
    let Some(catalog) = require_catalog() else {
        return;
    };

    let highwire_html = r#"<!doctype html>
    <html>
    <head>
        <title>Deep learning for X</title>
        <meta name="citation_title" content="Deep learning for X">
        <meta name="citation_author" content="Smith, Jane">
        <meta name="citation_author" content="Doe, John">
        <meta name="citation_journal_title" content="Journal of Tests">
        <meta name="citation_publication_date" content="2021/03/04">
        <meta name="citation_volume" content="12">
        <meta name="citation_issue" content="3">
        <meta name="citation_firstpage" content="100">
        <meta name="citation_lastpage" content="110">
        <meta name="citation_doi" content="10.1234/jot.2021.0001">
        <meta name="citation_pdf_url" content="/pdf/1.pdf">
        <meta name="citation_abstract" content="An abstract.">
        <meta name="citation_keywords" content="alpha; beta">
    </head>
    <body><article><h1>Deep learning for X</h1></article></body>
    </html>"#;

    let mut opts = TranslatorRunOptions::default();
    opts.allow_network = false;
    opts.public_only = false;
    opts.catalog = Some(catalog.clone());

    let res = catalog
        .run_web_translator_with_options(
            "951c027d-74ac-47d4-a107-9c3069ab7b48", // Embedded Metadata.js
            "http://127.0.0.1:8080/article/1",
            highwire_html,
            opts.clone(),
        )
        .expect("real Embedded Metadata.js should succeed");
    assert_eq!(res.items.len(), 1);
    let item = &res.items[0];
    assert_eq!(item["itemType"], "journalArticle");
    assert_eq!(item["title"], "Deep learning for X");
    assert_eq!(item["DOI"], "10.1234/jot.2021.0001");
    assert_eq!(item["publicationTitle"], "Journal of Tests");
    assert_eq!(item["volume"], "12");
    assert_eq!(item["pages"], "100-110");
    let last_names: Vec<&str> = item["creators"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["lastName"].as_str())
        .collect();
    assert_eq!(last_names, vec!["Smith", "Doe"]);
    assert!(
        item["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["url"] == "http://127.0.0.1:8080/pdf/1.pdf"
                && a["mimeType"] == "application/pdf"),
        "expected resolved PDF attachment, got {:?}",
        item["attachments"]
    );

    // Unrecognized plain page -> webpage fallback
    let plain_html = r#"<!doctype html>
    <html>
    <head>
        <title>Just a page</title>
        <meta name="description" content="About nothing">
    </head>
    <body>hi</body>
    </html>"#;
    let plain_res = catalog
        .detect_and_translate_page_with_options(
            "http://127.0.0.1:8080/plain",
            plain_html,
            opts,
        )
        .expect("plain page should fall back cleanly");
    assert_eq!(plain_res.items.len(), 1);
    assert_eq!(plain_res.items[0]["itemType"], "webpage");
    assert_eq!(plain_res.items[0]["title"], "Just a page");
}

#[test]
fn real_web_fixture_atypon_multi_item_choices_ris_chaining_and_request_cap() {
    let Some(catalog) = require_catalog() else {
        return;
    };
    let Some(atypon) = catalog
        .list_web()
        .into_iter()
        .find(|t| t.label == "Atypon Journals")
    else {
        if std::env::var_os("CI").is_some() {
            panic!("expected vendored web translator 'Atypon Journals' under CI");
        }
        return;
    };
    let atypon_id = atypon.translator_id.clone();

    let toc_html = r#"<!doctype html>
    <html><head><title>Volume 12 Issue 3</title></head><body>
    <div class="table-of-content">
      <div class="articleEntry"><div class="art_title">Liver outcomes after transplantation</div><div><a href="/doi/abs/10.1234/a1">Abstract</a></div></div>
      <div class="articleEntry"><div class="art_title">Kidney graft survival in older recipients</div><div><a href="/doi/abs/10.1234/a2">Abstract</a></div></div>
      <div class="articleEntry"><div class="art_title">Pancreas allocation policy</div><div><a href="/doi/abs/10.1234/a3">Abstract</a></div></div>
    </div>
    </body></html>"#;

    let server = LocalFixtureServer::start(|method, path, body| {
        if method == "POST" && path.starts_with("/action/downloadCitation") {
            let id = if body.contains("10.1234%2Fa1") || body.contains("10.1234/a1") {
                "a1"
            } else if body.contains("10.1234%2Fa2") || body.contains("10.1234/a2") {
                "a2"
            } else {
                "a3"
            };
            return (200, "application/x-research-info-systems", ris_for(id));
        }
        if let Some(id) = path.strip_prefix("/doi/abs/10.1234/") {
            let title = match id {
                "a1" => "Liver outcomes after transplantation",
                "a2" => "Kidney graft survival in older recipients",
                _ => "Pancreas allocation policy",
            };
            let html = format!(
                r#"<!doctype html><html><head><title>{title}</title></head><body>
                <div class="pill__item"></div>
                <input name="downloadFileName" value="{id}-citation">
                <h1>{title}</h1></body></html>"#
            );
            return (200, "text/html; charset=utf-8", html);
        }
        (404, "text/plain", "not found".to_owned())
    });

    let toc_url = format!("{}/toc/jtest/12/3", server.base_url);

    // Phase 1: detect multiple choices without selecting yet
    let mut opts1 = TranslatorRunOptions::default();
    opts1.allow_network = true;
    opts1.public_only = false;
    opts1.catalog = Some(catalog.clone());
    let phase1 = catalog
        .run_web_translator_with_options(&atypon_id, &toc_url, toc_html, opts1)
        .expect("Atypon phase 1 should succeed");
    assert_eq!(phase1.detected_type.as_deref(), Some("multiple"));
    assert_eq!(
        phase1.choices.len(),
        3,
        "expected 3 TOC choices, got {:?} (logs: {:?})",
        phase1.choices,
        phase1.logs
    );
    assert!(phase1.items.is_empty());

    let selected: Vec<String> = phase1
        .choices
        .iter()
        .filter(|c| c.key.contains("10.1234/a1") || c.key.contains("10.1234/a3"))
        .map(|c| c.key.clone())
        .collect();
    assert_eq!(selected.len(), 2);

    // Phase 2: select a1 and a3 -> POST /action/downloadCitation -> RIS sub-translator chaining
    let mut opts2 = TranslatorRunOptions::default();
    opts2.allow_network = true;
    opts2.public_only = false;
    opts2.selected_keys = Some(selected.clone());
    opts2.catalog = Some(catalog.clone());
    let phase2 = catalog
        .run_web_translator_with_options(&atypon_id, &toc_url, toc_html, opts2)
        .expect("Atypon phase 2 should succeed");
    assert_eq!(
        phase2.items.len(),
        2,
        "expected 2 translated items, got {:?} (logs: {:?})",
        phase2.items,
        phase2.logs
    );
    let mut dois: Vec<&str> = phase2
        .items
        .iter()
        .filter_map(|it| it["DOI"].as_str())
        .collect();
    dois.sort();
    assert_eq!(dois, vec!["10.1234/a1", "10.1234/a3"]);

    // Phase 3: HTTP request cap stops chatty replay
    let mut opts_capped = TranslatorRunOptions::default();
    opts_capped.allow_network = true;
    opts_capped.public_only = false;
    opts_capped.max_requests = 1;
    opts_capped.selected_keys = Some(phase1.choices.iter().map(|c| c.key.clone()).collect());
    opts_capped.catalog = Some(catalog.clone());
    let capped = catalog
        .run_web_translator_with_options(&atypon_id, &toc_url, toc_html, opts_capped)
        .expect("capped run should terminate cleanly");
    assert!(
        capped.items.len() < 3,
        "request cap of 1 must prevent fetching all 3 articles"
    );
}

#[test]
fn sandbox_isolation_hides_node_bun_and_global_fetch() {
    let probe_src = r#"{
        "translatorID": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "label": "Sandbox Probe",
        "translatorType": 4,
        "priority": 10
    }
    function detectWeb() { return "webpage"; }
    function doWeb() {
        var item = new Zotero.Item("webpage");
        item.title = [
            typeof require,
            typeof process,
            typeof fetch,
            typeof Bun,
            typeof module,
            typeof globalThis.process
        ].join(",");
        item.complete();
    }
    "#;
    let res = run_web_translator_with_options(
        probe_src,
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "Sandbox Probe",
        "https://example.org/probe",
        "<html><head><title>p</title></head><body></body></html>",
        TranslatorRunOptions::default(),
    )
    .expect("probe should run cleanly");
    assert_eq!(res.items.len(), 1);
    assert_eq!(
        res.items[0]["title"],
        "undefined,undefined,undefined,undefined,undefined,undefined"
    );
}

#[test]
fn real_export_and_roundtrip_parity_across_all_formats() {
    let Some(catalog) = require_catalog() else {
        return;
    };

    let items: Vec<Value> = vec![
        json!({
            "key": "RT1",
            "itemType": "journalArticle",
            "title": "Round trip of a transplant study",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "John", "lastName": "Doe" }
            ],
            "publicationTitle": "Journal of Tests",
            "volume": "12",
            "issue": "3",
            "pages": "100-110",
            "date": "2021-03-04",
            "dateAdded": "2024-06-15T12:00:00Z",
            "dateModified": "2024-06-16T12:00:00Z",
            "DOI": "10.1234/jot.2021.0001",
            "abstractNote": "An abstract.",
            "tags": [{ "tag": "transplant" }],
            "notes": [],
            "attachments": []
        }),
        json!({
            "key": "RT2",
            "itemType": "book",
            "title": "A book about surgery",
            "creators": [
                { "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }
            ],
            "publisher": "Surgical Press",
            "date": "2018",
            "dateAdded": "2024-06-15T12:00:00Z",
            "dateModified": "2024-06-16T12:00:00Z",
            "ISBN": "978-0-262-04523-0",
            "tags": [],
            "notes": [],
            "attachments": []
        }),
        json!({
            "key": "NT1",
            "itemType": "note",
            "note": "<p>A <b>structured</b> note.</p>",
            "creators": [],
            "dateAdded": "2024-06-15T12:00:00Z",
            "dateModified": "2024-06-16T12:00:00Z",
            "tags": [],
            "notes": [],
            "attachments": []
        }),
    ];

    // 1. Every single vendored Export translator must succeed with non-empty output and zero errors.
    let exporters = catalog.list_export();
    assert!(exporters.len() >= 20, "expected >= 20 export translators");
    for exp in &exporters {
        let res = catalog
            .export_with_translator(&exp.translator_id, &items, serde_json::Map::new())
            .unwrap_or_else(|e| panic!("export '{}' failed: {e}", exp.label));
        let err_log = res.logs.iter().find(|l| l.starts_with("translator error:"));
        assert!(
            err_log.is_none(),
            "export '{}' logged error: {:?}",
            exp.label,
            err_log
        );
        assert!(
            !res.output.trim().is_empty(),
            "export '{}' produced empty output",
            exp.label
        );
    }

    // 2. Round-trip Export -> JS Import across BibTeX, RIS, Refer/BibIX, RefWorks Tagged,
    //    CSL JSON, MODS, Endnote XML, and Zotero RDF -> RDF.
    let roundtrip_pairs: &[(&str, &str, &str)] = &[
        ("BibTeX", "9cb70025-a888-4a29-a210-93ec52da40d4", "9cb70025-a888-4a29-a210-93ec52da40d4"),
        ("RIS", "32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7", "32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7"),
        ("Refer/BibIX", "881f60f2-0802-411a-9228-ce5f47b64c7d", "881f60f2-0802-411a-9228-ce5f47b64c7d"),
        ("RefWorks Tagged", "1a3506da-a303-4b0a-a1cd-f216e6138d86", "1a3506da-a303-4b0a-a1cd-f216e6138d86"),
        ("CSL JSON", "bc03b4fe-436d-4a1f-ba59-de4d2d7a63f7", "bc03b4fe-436d-4a1f-ba59-de4d2d7a63f7"),
        ("MODS", "0e2235e7-babf-413c-9acf-f27cce5f059c", "0e2235e7-babf-413c-9acf-f27cce5f059c"),
        ("Endnote XML", "eb7059a4-35ec-4961-a915-3cf58eb9784b", "eb7059a4-35ec-4961-a915-3cf58eb9784b"),
        ("Zotero RDF", "14763d24-8ba0-45df-8f52-b8d1108e7ac9", "5e3ad958-ac79-463d-812b-a86a9235c28f"),
    ];

    let two_items = &items[..2];
    for (name, exp_id, imp_id) in roundtrip_pairs {
        let exported = catalog
            .export_with_translator(exp_id, two_items, serde_json::Map::new())
            .unwrap_or_else(|e| panic!("roundtrip export '{name}' failed: {e}"));
        let imp_meta = catalog
            .find_by_id(imp_id)
            .unwrap_or_else(|| panic!("import translator '{name}' ({imp_id}) not found"));
        let imp_source = std::fs::read_to_string(&imp_meta.path)
            .unwrap_or_else(|e| panic!("failed to read '{}': {e}", imp_meta.path.display()));
        let mut opts = TranslatorRunOptions::default();
        opts.catalog = Some(catalog.clone());
        let imported = run_import_translator_source(
            &imp_source,
            &imp_meta.translator_id,
            &imp_meta.label,
            &exported.output,
            opts,
        )
        .unwrap_or_else(|e| panic!("roundtrip import '{name}' failed: {e}"));
        assert_eq!(
            imported.items.len(),
            2,
            "roundtrip '{name}' expected 2 items, got {} (logs: {:?})",
            imported.items.len(),
            imported.logs
        );
        let titles: Vec<&str> = imported
            .items
            .iter()
            .filter_map(|it| it["title"].as_str())
            .collect();
        assert!(
            titles.iter().any(|t| t.contains("transplant study")),
            "roundtrip '{name}' lost article title: {titles:?}"
        );
        assert!(
            titles.iter().any(|t| t.contains("book about surgery")),
            "roundtrip '{name}' lost book title: {titles:?}"
        );
    }
}

#[test]
fn real_search_and_coins_translators_work_offline() {
    let Some(catalog) = require_catalog() else {
        return;
    };

    // 1. Real COinS.js web translator offline
    let coins_html = r#"<!doctype html>
    <html><head><title>COinS Page</title></head><body>
    <span class="Z3988" title="url_ver=Z39.88-2004&amp;ctx_ver=Z39.88-2004&amp;rft_val_fmt=info%3Aofi%2Ffmt%3Akev%3Amtx%3Ajournal&amp;rft.atitle=Principled+Rust+Translators&amp;rft.jtitle=Journal+of+Systems&amp;rft.aulast=Hopper&amp;rft.aufirst=Grace&amp;rft.date=2024&amp;rft.volume=9&amp;rft.spage=10&amp;rft.epage=20"></span>
    </body></html>"#;
    let mut opts = TranslatorRunOptions::default();
    opts.catalog = Some(catalog.clone());
    let coins_res = catalog
        .run_web_translator_with_options(
            "05d07af9-105a-4572-99f6-a8e231c0daef", // COinS.js
            "https://example.org/coins",
            coins_html,
            opts,
        )
        .expect("COinS.js should succeed offline");
    assert_eq!(coins_res.items.len(), 1);
    assert_eq!(coins_res.items[0]["title"], "Principled Rust Translators");
    assert_eq!(coins_res.items[0]["creators"][0]["lastName"], "Hopper");

    // 2. Real Search translators: detectSearch cleanly detects matching identifiers offline
    for (label, item) in [
        ("arXiv.org", json!({ "arXiv": "2401.00001" })),
        ("Library of Congress ISBN", json!({ "ISBN": "9780262045230" })),
        ("BnF ISBN", json!({ "ISBN": "9780262045230" })),
    ] {
        let meta = catalog
            .list_search()
            .into_iter()
            .find(|t| t.label == label)
            .unwrap_or_else(|| panic!("expected vendored search translator '{label}'"));
        let res = catalog
            .run_search_translator(&item, Some(&meta.translator_id), false)
            .unwrap_or_else(|e| panic!("search translator '{label}' failed: {e}"));
        assert!(
            res.detected_type.is_some(),
            "expected '{label}' to detect search item {:?}",
            item
        );
    }
}
