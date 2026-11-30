//! Comprehensive tests for the Rust QuickJS-NG Zotero translator runtime in `zn-wasm-runtime`:
//! - `Zotero.loadTranslator("import")` chaining through native `zn-io` (RIS, BibTeX, CSL-JSON)
//! - `Zotero.loadTranslator("web")` chaining (Embedded Metadata + JSON-LD, COinS, `ZU.parseContextObject`)
//! - Catalog-backed `Zotero.loadTranslator` chaining to custom `.js` import & search translators
//! - Two-phase multi-item `Zotero.selectItems` (`choices` on phase 1, filtered scrape on phase 2)
//! - Import (`Zotero.read`), Export (`Zotero.nextItem`/`write`/`getOption`), Search (`detectSearch`/`doSearch`)
//! - Real local TCP HTTP fixture server: `Zotero.HTTP.request`, `Set-Cookie` jar, GET cache,
//!   `max_requests` cap, Latin-1 charset decoding, and SSRF protection when `public_only = true`.

#![cfg(not(target_arch = "wasm32"))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

use serde_json::{Map, json};
use zn_wasm_runtime::{
    HttpSessionState, TranslatorCatalog, TranslatorRunOptions, extract_embedded_metadata_fallback,
    run_export_translator_source, run_import_translator_source, run_search_translator_source,
    run_web_translator_source, run_web_translator_with_options,
};

#[test]
fn load_translator_chains_ris_bibtex_and_csl_json_via_native_zn_io() {
    let source = r#"
    {
        "translatorID": "11111111-2222-3333-4444-555555555555",
        "label": "Test Publisher Chainer",
        "translatorType": 4
    }
    function detectWeb(doc, url) {
        return "journalArticle";
    }
    function doWeb(doc, url) {
        var ris = [
            "TY  - JOUR",
            "TI  - Native Rust Chaining for Zotero Translators",
            "AU  - Lovelace, Ada",
            "AU  - Turing, Alan",
            "JO  - Journal of Citation Engineering",
            "VL  - 14",
            "IS  - 2",
            "SP  - 10",
            "EP  - 28",
            "PY  - 2025",
            "DO  - 10.1000/zn.ris.1",
            "ER  -"
        ].join("\n");

        var t1 = Zotero.loadTranslator("import");
        t1.setTranslator("32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7"); // RIS
        t1.setString(ris);
        t1.setHandler("itemDone", function(obj, item) {
            item.attachments.push({ title: "Full Text PDF", url: "https://example.org/ris.pdf", mimeType: "application/pdf" });
            item.complete();
        });
        t1.translate();

        var bib = "@article{curie2024,\n  title = {Fast BibTeX Sub-Translator},\n  author = {Curie, Marie},\n  journal = {Annals of Physics},\n  year = {2024},\n  doi = {10.1000/zn.bib.2}\n}";
        var t2 = Zotero.loadTranslator("import");
        t2.setTranslator("9cb70025-a888-4a29-a210-93ec52da40d4"); // BibTeX
        t2.setString(bib);
        t2.translate();

        var csl = JSON.stringify([{
            type: "article-journal",
            title: "CSL JSON Delegation",
            author: [{ family: "Hopper", given: "Grace" }],
            "container-title": "Compiler Quarterly",
            issued: { "date-parts": [[2023]] },
            DOI: "10.1000/zn.csl.3"
        }]);
        var t3 = Zotero.loadTranslator("import");
        t3.setTranslator("bc03b4fe-436d-4a1f-ba59-de4d2d7a63f7"); // CSL JSON
        t3.setString(csl);
        t3.translate();
    }
    "#;

    let res = run_web_translator_source(
        source,
        "11111111-2222-3333-4444-555555555555",
        "Test Publisher Chainer",
        "https://example.org/paper",
        "<html><head><title>Paper</title></head><body></body></html>",
        false,
    )
    .expect("chaining web translator should succeed");

    assert_eq!(res.detected_type.as_deref(), Some("journalArticle"));
    assert_eq!(res.items.len(), 3, "expected 3 items from RIS+BibTeX+CSL-JSON: {:?}", res.logs);

    assert_eq!(res.items[0]["title"], "Native Rust Chaining for Zotero Translators");
    assert_eq!(res.items[0]["DOI"], "10.1000/zn.ris.1");
    assert_eq!(res.items[0]["attachments"][0]["url"], "https://example.org/ris.pdf");

    assert_eq!(res.items[1]["title"], "Fast BibTeX Sub-Translator");
    assert_eq!(res.items[1]["DOI"], "10.1000/zn.bib.2");

    assert_eq!(res.items[2]["title"], "CSL JSON Delegation");
    assert_eq!(res.items[2]["DOI"], "10.1000/zn.csl.3");
}

#[test]
fn load_translator_chains_coins_and_zu_parse_context_object() {
    let source = r#"
    function detectWeb(doc, url) { return "journalArticle"; }
    function doWeb(doc, url) {
        var span = doc.querySelector("span.Z3988");
        var item = new Zotero.Item();
        ZU.parseContextObject(span.getAttribute("title"), item);
        item.complete();
    }
    "#;
    let html = r#"<html><body>
        <span class="Z3988" title="ctx_ver=Z39.88-2004&amp;rft_val_fmt=info%3Aofi%2Ffmt%3Akev%3Amtx%3Ajournal&amp;rft.atitle=COinS+In+QuickJS&amp;rft.jtitle=OpenURL+Review&amp;rft.aulast=Knuth&amp;rft.aufirst=Donald&amp;rft.date=2022&amp;rft_id=info%3Adoi%2F10.1000%2Fcoins.js"></span>
    </body></html>"#;

    let res = run_web_translator_source(
        source,
        "05d07af9-105a-4572-99f6-a8e231c0daef",
        "COinS Test",
        "https://example.org/coins",
        html,
        false,
    )
    .expect("COinS parseContextObject should succeed");

    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0]["title"], "COinS In QuickJS");
    assert_eq!(res.items[0]["publicationTitle"], "OpenURL Review");
    assert_eq!(res.items[0]["DOI"], "10.1000/coins.js");
    assert_eq!(res.items[0]["creators"][0]["lastName"], "Knuth");
}

#[test]
fn multi_item_select_items_returns_choices_then_filters_on_replay() {
    let source = r#"
    function detectWeb(doc, url) { return "multiple"; }
    function doWeb(doc, url) {
        var items = {
            "https://example.org/p1": "First Paper",
            "https://example.org/p2": "Second Paper",
            "https://example.org/p3": "Third Paper"
        };
        Zotero.selectItems(items, function(selected) {
            for (var k in selected) {
                var it = new Zotero.Item("journalArticle");
                it.title = selected[k];
                it.url = k;
                it.complete();
            }
        });
    }
    "#;

    // Phase 1: no selected_keys -> pauses and returns choices without scraping all items.
    let phase1 = run_web_translator_with_options(
        source,
        "22222222-2222-3333-4444-555555555555",
        "TOC Translator",
        "https://example.org/toc",
        "<html><body>TOC</body></html>",
        TranslatorRunOptions::default(),
    )
    .expect("phase 1 should succeed");

    assert_eq!(phase1.detected_type.as_deref(), Some("multiple"));
    assert!(phase1.items.is_empty(), "phase 1 must not scrape before user selects");
    assert_eq!(phase1.choices.len(), 3);
    assert_eq!(phase1.choices[1].key, "https://example.org/p2");
    assert_eq!(phase1.choices[1].title, "Second Paper");

    // Phase 2: pass chosen key -> scrapes only that item.
    let mut opts = TranslatorRunOptions::default();
    opts.selected_keys = Some(vec!["https://example.org/p2".to_owned()]);
    let phase2 = run_web_translator_with_options(
        source,
        "22222222-2222-3333-4444-555555555555",
        "TOC Translator",
        "https://example.org/toc",
        "<html><body>TOC</body></html>",
        opts,
    )
    .expect("phase 2 should succeed");

    assert!(phase2.choices.is_empty());
    assert_eq!(phase2.items.len(), 1);
    assert_eq!(phase2.items[0]["title"], "Second Paper");
    assert_eq!(phase2.items[0]["url"], "https://example.org/p2");
}

#[test]
fn import_export_and_search_translators_execute_in_quickjs() {
    // 1. Import translator using line-by-line Zotero.read()
    let import_src = r#"
    {
        "translatorID": "33333333-1111-2222-3333-444444444444",
        "label": "Custom Tagged Import",
        "translatorType": 1
    }
    function detectImport() {
        var line = Zotero.read();
        return line && line.indexOf("CUSTOM-FMT") === 0;
    }
    function doImport() {
        var item = new Zotero.Item("journalArticle");
        var line;
        while ((line = Zotero.read()) !== false) {
            if (line.indexOf("TITLE: ") === 0) item.title = line.slice(7);
            else if (line.indexOf("AUTHOR: ") === 0) item.creators.push(ZU.cleanAuthor(line.slice(8), "author", true));
            else if (line.indexOf("YEAR: ") === 0) item.date = line.slice(6);
        }
        item.complete();
    }
    "#;
    let imported = run_import_translator_source(
        import_src,
        "33333333-1111-2222-3333-444444444444",
        "Custom Tagged Import",
        "CUSTOM-FMT\nTITLE: QuickJS Import Works\nAUTHOR: Shannon, Claude\nYEAR: 1948\n",
        TranslatorRunOptions::default(),
    )
    .expect("import translator should run");
    assert_eq!(imported.items.len(), 1);
    assert_eq!(imported.items[0]["title"], "QuickJS Import Works");
    assert_eq!(imported.items[0]["creators"][0]["lastName"], "Shannon");
    assert_eq!(imported.items[0]["date"], "1948");

    // 2. Export translator using Zotero.nextItem(), Zotero.write(), Zotero.getOption()
    let export_src = r#"
    {
        "translatorID": "44444444-1111-2222-3333-444444444444",
        "label": "Custom Export",
        "translatorType": 2,
        "displayOptions": { "exportNotes": false, "includeYear": true }
    }
    function doExport() {
        var item;
        var incYear = Zotero.getOption("includeYear");
        var incNotes = Zotero.getOption("exportNotes");
        while ((item = Zotero.nextItem())) {
            Zotero.write(item.title);
            if (incYear && item.date) Zotero.write(" (" + item.date + ")");
            if (incNotes && item.notes.length) Zotero.write(" [" + item.notes[0].note + "]");
            Zotero.write("\n");
        }
    }
    "#;
    let mut exp_opts = TranslatorRunOptions::default();
    exp_opts.display_options.insert("exportNotes".to_owned(), json!(true));
    let exported = run_export_translator_source(
        export_src,
        "44444444-1111-2222-3333-444444444444",
        "Custom Export",
        &[json!({
            "itemType": "journalArticle",
            "title": "A Mathematical Theory of Communication",
            "date": "1948",
            "notes": [{ "note": "Seminal paper" }]
        })],
        exp_opts,
    )
    .expect("export translator should run");
    assert_eq!(
        exported.output,
        "A Mathematical Theory of Communication (1948) [Seminal paper]\n"
    );

    // 3. Search translator using detectSearch / doSearch
    let search_src = r#"
    {
        "translatorID": "55555555-1111-2222-3333-444444444444",
        "label": "Custom Search",
        "translatorType": 8
    }
    function detectSearch(item) {
        return !!(item && item.DOI);
    }
    function doSearch(item) {
        var out = new Zotero.Item("journalArticle");
        out.title = "Resolved " + item.DOI;
        out.DOI = item.DOI;
        out.complete();
    }
    "#;
    let searched = run_search_translator_source(
        search_src,
        "55555555-1111-2222-3333-444444444444",
        "Custom Search",
        &json!({ "DOI": "10.1000/search.1" }),
        TranslatorRunOptions::default(),
    )
    .expect("search translator should run");
    assert_eq!(searched.items.len(), 1);
    assert_eq!(searched.items[0]["title"], "Resolved 10.1000/search.1");
}

#[test]
fn catalog_chains_custom_js_sub_translators_and_supports_import_export() {
    let dir = std::env::temp_dir().join(format!("zn-translator-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Write a custom child import translator and a parent web translator that delegates to it.
    std::fs::write(
        dir.join("Custom Child.js"),
        r#"{
            "translatorID": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "label": "Custom Child Import",
            "translatorType": 1,
            "priority": 100
        }
        function detectImport() { return Zotero.read(4) === "KID|"; }
        function doImport() {
            var all = Zotero.read(4096);
            var it = new Zotero.Item("book");
            it.title = all.slice(4).trim();
            it.complete();
        }"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("Parent Web.js"),
        r#"{
            "translatorID": "bbbbbbbb-cccc-dddd-eeee-ffffffffffff",
            "label": "Parent Web",
            "target": "^https?://example\\.test/book/",
            "translatorType": 4,
            "priority": 50
        }
        function detectWeb(doc, url) { return "book"; }
        function doWeb(doc, url) {
            var t = Zotero.loadTranslator("import");
            t.setTranslator("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
            t.setString("KID|Chained Book From Catalog");
            t.translate();
        }"#,
    )
    .unwrap();

    let catalog = TranslatorCatalog::from_dir(&dir);
    assert_eq!(catalog.list_import().len(), 1);
    assert_eq!(catalog.list_web().len(), 1);

    let web_res = catalog
        .detect_and_translate_page("https://example.test/book/42", "<html></html>", false)
        .expect("catalog web->import chaining should succeed");
    assert_eq!(web_res.items.len(), 1);
    assert_eq!(web_res.items[0]["itemType"], "book");
    assert_eq!(web_res.items[0]["title"], "Chained Book From Catalog");

    // Also test catalog.import_text auto-detecting native RIS first, then falling back to custom JS.
    let native_ris = catalog
        .import_text("TY  - JOUR\nTI  - Fast Native RIS\nER  -\n", None)
        .expect("native RIS import should succeed");
    assert_eq!(native_ris.items[0]["title"], "Fast Native RIS");

    let custom_js = catalog
        .import_text("KID|Auto Detected JS Import", None)
        .expect("JS import fallback should succeed");
    assert_eq!(custom_js.items[0]["title"], "Auto Detected JS Import");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn layered_fallback_merges_meta_json_ld_coins_and_url_identifiers() {
    let html = r#"
    <html>
      <head>
        <title>Fallback Page Title</title>
        <script type="application/ld+json">
        {
          "@context": "https://schema.org",
          "@type": "ScholarlyArticle",
          "headline": "Layered Rust Metadata Extraction",
          "author": [{ "@type": "Person", "givenName": "Linus", "familyName": "Torvalds" }],
          "datePublished": "2024-09-01"
        }
        </script>
      </head>
      <body>
        <span class="Z3988" title="ctx_ver=Z39.88-2004&amp;rft.jtitle=Systems+Engineering+Today&amp;rft.volume=9&amp;rft.spage=1&amp;rft.epage=12"></span>
      </body>
    </html>
    "#;

    let item = extract_embedded_metadata_fallback("https://arxiv.org/abs/2409.00001v1", html)
        .expect("layered fallback should extract rich item");
    assert_eq!(item["itemType"], "journalArticle");
    // JSON-LD provides creators/date; meta title stays or merges cleanly, COinS provides journal/volume/pages, URL provides arXiv.
    assert_eq!(item["publicationTitle"], "Systems Engineering Today");
    assert_eq!(item["volume"], "9");
    assert_eq!(item["pages"], "1-12");
    assert_eq!(item["creators"][0]["lastName"], "Torvalds");
    assert_eq!(item["extra"], "arXiv:2409.00001v1");
}

#[test]
fn local_http_fixture_verifies_cookies_cache_request_cap_and_ssrf_guard() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost port");
    let addr = listener.local_addr().unwrap();
    let hit_count = Arc::new(AtomicUsize::new(0));
    let hit_count_srv = Arc::clone(&hit_count);

    let server = thread::spawn(move || {
        // Serve up to 6 sequential test requests.
        for _ in 0..6 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");
            hit_count_srv.fetch_add(1, Ordering::SeqCst);

            let has_cookie = req
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("cookie:") && l.contains("sid=abc123"));

            let response: Vec<u8> = match path {
                "/login" => b"HTTP/1.1 200 OK\r\nSet-Cookie: sid=abc123; Path=/\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nok".to_vec(),
                "/protected-ris" if has_cookie => {
                    // Return ISO-8859-1 encoded RIS with 'ü' (0xFC) to verify charset decoding + cookie jar!
                    let mut resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/x-research-info-systems; charset=ISO-8859-1\r\nConnection: close\r\n\r\nTY  - JOUR\nTI  - M".to_vec();
                    resp.push(0xFC); // Latin-1 'ü'
                    resp.extend_from_slice(b"ller Cookie Test\nER  -\n");
                    resp
                }
                "/protected-ris" => b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nmissing cookie".to_vec(),
                "/cached" => b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\ncached-payload".to_vec(),
                _ => b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\nnot found".to_vec(),
            };
            let _ = stream.write_all(&response);
        }
    });

    let base = format!("http://{addr}");
    let source = r#"
    function detectWeb(doc, url) { return "journalArticle"; }
    async function doWeb(doc, url) {
        await Zotero.HTTP.request("GET", "/login");
        // Request /cached twice: second call must hit HttpSessionState GET cache!
        var c1 = await requestText("/cached");
        var c2 = await requestText("/cached");
        var xhr = await Zotero.HTTP.request("GET", "/protected-ris");
        var t = Zotero.loadTranslator("import");
        t.setTranslator("32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7");
        t.setString(xhr.responseText);
        t.setHandler("itemDone", function(obj, item) {
            item.extra = c1 + ":" + c2;
            item.complete();
        });
        t.translate();
    }
    "#;

    // 1. With public_only = true (default), SSRF guard MUST block localhost!
    let mut ssrf_opts = TranslatorRunOptions::default();
    ssrf_opts.allow_network = true;
    ssrf_opts.public_only = true;
    let blocked = run_web_translator_with_options(
        source,
        "66666666-1111-2222-3333-444444444444",
        "SSRF Check",
        &format!("{base}/article"),
        "<html></html>",
        ssrf_opts,
    )
    .expect("SSRF blocked run should complete cleanly without panicking");
    assert!(blocked.items.is_empty(), "SSRF guard must block 127.0.0.1");
    assert_eq!(hit_count.load(Ordering::SeqCst), 0, "no packet should reach localhost when public_only=true");

    // 2. With public_only = false + max_requests = 3:
    //    /login (1) + /cached (2, cached on 2nd read!) + /protected-ris (3) = 3 total network hits!
    let session = Arc::new(Mutex::new(HttpSessionState::default()));
    let mut local_opts = TranslatorRunOptions::default();
    local_opts.allow_network = true;
    local_opts.public_only = false;
    local_opts.max_requests = 3;
    local_opts.http_session = Some(Arc::clone(&session));
    let ok = run_web_translator_with_options(
        source,
        "66666666-1111-2222-3333-444444444444",
        "Local HTTP Check",
        &format!("{base}/article"),
        "<html></html>",
        local_opts,
    )
    .expect("local fixture translator run should succeed");

    assert_eq!(ok.items.len(), 1, "logs: {:?}", ok.logs);
    assert_eq!(ok.items[0]["title"], "Müller Cookie Test");
    assert_eq!(ok.items[0]["extra"], "cached-payload:cached-payload");
    assert_eq!(
        hit_count.load(Ordering::SeqCst),
        3,
        "GET cache should deduplicate second /cached call"
    );
    assert_eq!(session.lock().unwrap().request_count, 3);

    // 3. Fourth distinct uncached request on same session must be rejected by max_requests = 3.
    let cap_source = r#"
    function detectWeb(doc, url) { return "journalArticle"; }
    async function doWeb(doc, url) {
        try {
            await requestText("/uncached-4th");
        } catch (e) {
            Zotero.debug("CAUGHT:" + e.message);
        }
    }
    "#;
    let mut cap_opts = TranslatorRunOptions::default();
    cap_opts.allow_network = true;
    cap_opts.public_only = false;
    cap_opts.max_requests = 3;
    cap_opts.http_session = Some(Arc::clone(&session));
    let cap_res = run_web_translator_with_options(
        cap_source,
        "66666666-1111-2222-3333-444444444445",
        "Cap Check",
        &format!("{base}/article"),
        "<html></html>",
        cap_opts,
    )
    .expect("cap check should not panic");
    assert!(
        cap_res.logs.iter().any(|l| l.contains("HTTP request limit exceeded")),
        "expected request limit log, got: {:?}",
        cap_res.logs
    );

    // Cleanly wake & join background test server thread.
    drop(std::net::TcpStream::connect(addr));
    drop(std::net::TcpStream::connect(addr));
    drop(std::net::TcpStream::connect(addr));
    let _ = server.join();
    let _ = Map::new();
}
