//! Zinc Wasmtime 50.0.3 runtime crate (`zn-wasm-runtime`).
//!
//! Combines:
//! 1. **Zotero Translator Index (`TranslatorCatalog`)** — pure-Rust metadata indexer over
//!    all 752 Zotero translators in `core/vendor/zotero/translators/*.js` with priority-sorted
//!    URL regex/substring matching.
//! 2. **Wasmtime 50 Sandbox Engine (`WasmSandboxEngine` + `translator_wasm`)** — fuel-metered,
//!    epoch-interruptible, memory-limited (`StoreLimitsBuilder`) sandbox with `.cwasm` AOT
//!    precompilation disk cache and Lumen `.wasm` translator execution.
//! 3. **Fast-Path Pure-Rust Bibliographic I/O & Online Identifier Resolution** — auto-detecting
//!    BibTeX / RIS / CSL-JSON / EndNote / PubMed / MODS / RDF / CSV import & export via `zn-io`,
//!    plus DOI / arXiv / PMID / PMCID / ISBN resolution via `zn-connector::additems` + `ureq`.
//! 4. **WASM Plugin Host (`PluginHostRuntime`)** — discovers installed & sample Zinc WASM plugins,
//!    evaluates risk-tiered permissions via `zn-plugin-sup`, AOT-caches `.cwasm` artifacts, and
//!    inspects component/module exports and contributions.

#[cfg(not(target_arch = "wasm32"))]
pub mod host_bridge;
#[cfg(target_arch = "wasm32")]
#[path = "host_bridge_wasm.rs"]
pub mod host_bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod host_chat;
#[cfg(not(target_arch = "wasm32"))]
pub mod host_extend;
#[cfg(not(target_arch = "wasm32"))]
pub mod host_reader;
#[cfg(not(target_arch = "wasm32"))]
pub mod host_research;
#[cfg(not(target_arch = "wasm32"))]
pub mod host_ui;

pub mod document_format;
#[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
pub mod mock_reader_popup;
#[cfg(not(target_arch = "wasm32"))]
mod epoch_clock;
pub mod events;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod fuzz_parity;
pub mod io_bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugin_grants;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod plugin_permissions;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugin_secrets;
pub mod plugin_text;
pub mod plugin_ui;

#[cfg(not(target_arch = "wasm32"))]
pub mod plugins;
#[cfg(target_arch = "wasm32")]
#[path = "plugins_wasm.rs"]
pub mod plugins;

#[cfg(not(target_arch = "wasm32"))]
pub mod sandbox;
#[cfg(target_arch = "wasm32")]
#[path = "sandbox_wasm.rs"]
pub mod sandbox;

#[cfg(not(target_arch = "wasm32"))]
mod translator_dom;
pub mod translator_js;
pub mod translator_metadata;
pub mod translator_sync;
#[cfg(not(target_arch = "wasm32"))]
pub mod translator_vendor;
#[cfg(not(target_arch = "wasm32"))]
pub mod translator_wasm;
pub mod translators;
pub mod web_extractor;

pub use events::{
    lifecycle_args, lifecycle_data, monotonic_now_ms, reason_for_hook, wall_clock_now_ms, Delivery,
    LifecycleReason, PluginEvent, PluginEventBus, PluginHook, PrefScope, PumpSignal, TimerError,
    TimerKind, DEFAULT_IDLE_DELAY_MS, DEFAULT_SUBSCRIPTION_PRIORITY,
    HIDDEN_WINDOW_MIN_INTERVAL_MS, MAX_TIMERS_PER_PLUGIN, MIN_INTERVAL_MS,
};
pub use host_bridge::{
    dispatch_host_import, is_supported_host_capability, substitute_fluent_vars,
    validate_external_shell_url, ClipboardContent, HostCallMeta, PluginClipboardBackend,
    PluginHostContext, EXTENDED_HOST_CAPABILITIES, FORBIDDEN_PLUGIN_PORTS,
};
#[cfg(not(target_arch = "wasm32"))]
pub use host_bridge::set_app_in_focus;
#[cfg(not(target_arch = "wasm32"))]
pub use host_chat::{ChatPrompt, ChatPrompts};
#[cfg(not(target_arch = "wasm32"))]
pub use host_extend::{ExtendRegistry, SharedExtendRegistry};
#[cfg(not(target_arch = "wasm32"))]
pub use host_reader::{
    dispatch_reader_import, PluginReaderHost, ReaderControlAction, ReaderSnapshot,
    ReaderThemeChoice, ReaderThemeSpec,
};
#[cfg(not(target_arch = "wasm32"))]
pub use host_research::{
    dispatch_research_import, ResearchBridgeCapabilities, ResearchBridgeError,
    ResearchCitationRef, ResearchComparisonCell, ResearchComparisonRow, ResearchHostState,
    ResearchNoteProposal, ResearchProposalStatus, ResearchWorkflowBridge, ResearchWorkflowKind,
    ResearchWorkflowRequest, ResearchWorkflowResult, DEFAULT_MAX_RESEARCH_PROMPT_BYTES,
    DEFAULT_MAX_RESEARCH_SOURCES, HARD_MAX_RESEARCH_PROMPT_BYTES, HARD_MAX_RESEARCH_SOURCES,
    MAX_RESEARCH_CRITERIA, RESEARCH_IFACE, RESEARCH_WORKFLOW_PERMISSION,
};
#[cfg(not(target_arch = "wasm32"))]
pub use host_ui::{
    dispatch_ui_import, PluginUiHost, UiAction, UiAnswer, UiDelivery, UI_IMPORT_FUNCTIONS,
};
pub use io_bridge::{export_items, import_text_auto, resolve_identifier_online, UreqHttpBackend};
#[cfg(not(target_arch = "wasm32"))]
pub use plugin_grants::{load_grants_file, save_grants_file, GrantMap, GrantRecord};
#[cfg(not(target_arch = "wasm32"))]
pub use plugin_secrets::{
    load as load_plugin_secrets, save as save_plugin_secrets, Protection as SecretsProtection,
    SecretError, MAX_SECRETS, MAX_SECRET_BYTES,
};
pub use plugin_ui::{
    is_valid_wit_ui_event_kind, is_valid_wit_ui_node_kind, normalize_reader_event_kind,
    prefixed_mcp_tool_name, validate_mcp_tool_def, PluginMcpToolAnnotations, PluginMcpToolDef,
    PluginReaderHookEvent, PluginUiAction, PluginUiNode, PluginUiTree, WitContentUpdate,
    WitMcpToolDef, WitPatchOp, WitPatchSet, WitRenderResult, WitUiEvent, WitUiTree, WitViewContext,
    WitViewMeta, MAX_MCP_SCHEMA_BYTES, MAX_MCP_TOOLS_PER_PLUGIN, MAX_UI_TREE_DEPTH,
    MAX_UI_TREE_NODES, PluginToolInfo, ToolAgreement, ToolAudience, WIT_READER_EVENT_KINDS, WIT_UI_EVENT_KINDS, WIT_UI_NODE_KINDS,
    WIT_UI_SURFACES,
};
#[cfg(not(target_arch = "wasm32"))]
pub use plugins::{
    install_reason, EventOutcome, ImportInterceptor, ImportTraceEntry, OfferedTool, PluginEventReport,
    PluginInstallPlan, APP_SHUTDOWN_DEADLINE_MS, EVENT_CALL_DEADLINE_MS,
    LIFECYCLE_CALL_DEADLINE_MS, UI_CALL_DEADLINE_MS,
};
pub use plugins::{
    ContributionKind, PluginContribution, PluginHostRuntime, PluginPrefEntry, PluginSummary,
    WasmInspection, MAX_PREF_KEYS, MAX_PREF_TEXT_BYTES,
};
pub use sandbox::{
    camel_case, kebab_case, short_iface_name, strip_iface_version, ComponentImportDispatcher,
    ComponentImportError, ComponentInstanceHandle, PrecompileArtifact, ResIds, SandboxPolicy,
    SandboxState, TranslatorExecResult, WasmArtifactKind, WasmSandboxEngine, ZhwBridge,
    ZhwVersionInfo, DEFAULT_FUEL_LIMIT, DEFAULT_MAX_IMPORT_CALLS, DEFAULT_MEMORY_LIMIT_BYTES,
    MAX_COMPONENT_BYTES_LIST,
};
#[cfg(not(target_arch = "wasm32"))]
pub use sandbox::{component_val_to_json, json_to_component_val};
#[cfg(not(target_arch = "wasm32"))]
pub use translator_js::run_web_translator_source_at;
pub use translator_js::{
    extract_embedded_metadata_fallback, is_safe_public_url, run_export_translator_source,
    run_import_translator_source, run_search_translator_source, run_web_translator_source,
    run_web_translator_with_options, JsExportResult, JsTranslatorResult, TranslatorChoice,
    TranslatorRunOptions, DEFAULT_MAX_HTTP_REQUESTS,
};
#[cfg(not(target_arch = "wasm32"))]
pub use translator_js::{precompile_translators, precompile_vendor_js, PrecompileReport};
#[cfg(not(target_arch = "wasm32"))]
pub use translator_js::{CachedHttpResponse, HttpSessionState, SessionCookie};
pub use translator_metadata::{
    extract_coins_metadata, extract_json_ld_metadata, extract_url_identifiers,
    parse_context_object_kev, UrlIdentifiers,
};
#[cfg(not(target_arch = "wasm32"))]
pub use translator_sync::{
    default_user_translators_base_dir, default_user_translators_dir, read_translator_source_info,
    remove_synced_translators, sync_zotero_translators,
};
pub use translator_sync::{
    TranslatorSourceInfo, TranslatorSyncResult, DEFAULT_MIN_TRANSLATORS_FOR_SYNC,
    DEFAULT_ZOTERO_TRANSLATORS_TARBALL_URL,
};
pub use translators::{
    extract_leading_json_object, parse_translator_file, parse_translator_header, TranslatorCatalog,
    TranslatorMeta, TRANSLATOR_EXPORT, TRANSLATOR_IMPORT, TRANSLATOR_SEARCH, TRANSLATOR_WEB,
};
#[cfg(not(target_arch = "wasm32"))]
pub use web_extractor::CatalogWebExtractorAdapter;
pub use web_extractor::{
    register_plugin_host_extractors, sort_detect_matches, url_patterns_match,
    wire_error_to_call_error, wire_result_to_detect, wire_result_to_extracted_items,
    WebDetectMatch, WebDetectReport, WebDetectResult, WebExtractBestReport, WebExtractFailure,
    WebExtractInput, WebExtractOutcome, WebExtractedItem, WebExtractorCallError,
    WebExtractorHandler, WebExtractorManifestConfig, WebExtractorRegistration,
    WebExtractorRegistry, DEFAULT_WEB_EXTRACTOR_PRIORITY, GENERIC_ZOTERO_TRANSLATOR_IDS,
    MAX_EXTRACTED_ITEMS, MAX_EXTRACT_HTML_BYTES, MAX_PDF_URLS_PER_ITEM,
    NATIVE_RICH_EXTRACTOR_PRIORITY, NATIVE_WEBPAGE_FALLBACK_PRIORITY, WEB_EXTRACTOR_DETECT_FN,
    WEB_EXTRACTOR_EXTRACT_FN, WEB_EXTRACTOR_IFACE, WEB_EXTRACT_DEADLINE_MS,
    WEB_EXTRACT_DETECT_DEADLINE_MS, ZOTERO_CATALOG_EXTRACTOR_ID,
    ZOTERO_TRANSLATOR_PRIORITY_OFFSET,
};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::path::Path;

    /// Minimal valid WebAssembly core module exporting `(func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add)`.
    const ADD_WASM: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, // \0asm
        0x01, 0x00, 0x00, 0x00, // version 1
        // Type section (id=1): 1 type (i32, i32) -> i32
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
        // Function section (id=3): 1 func of type 0
        0x03, 0x02, 0x01, 0x00, // Export section (id=7): export "add" -> func 0
        0x07, 0x07, 0x01, 0x03, b'a', b'd', b'd', 0x00, 0x00,
        // Code section (id=10): 1 body: 0 locals, local.get 0, local.get 1, i32.add, end
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
    ];

    /// The translators in the source tree only: `TranslatorCatalog::discover` reads the user's synced folder first.
    fn vendored_catalog() -> TranslatorCatalog {
        let dir = std::env::var_os("ZN_TRANSLATORS_DIR").map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../core/vendor/zotero/translators")
            },
            std::path::PathBuf::from,
        );
        TranslatorCatalog::from_dir(dir)
    }

    #[test]
    fn translator_catalog_discovers_real_zotero_translators() {
        let catalog = vendored_catalog();
        let repo_translators =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../core/vendor/zotero/translators");
        if repo_translators.is_dir() {
            assert!(
                catalog.count() > 100,
                "expected > 100 real Zotero translators, got {}",
                catalog.count()
            );

            // Known BibTeX translator ID
            let bibtex = catalog
                .find_by_id("9cb70025-a888-4a29-a210-93ec52da40d4")
                .expect("BibTeX translator should be indexed");
            assert_eq!(bibtex.label, "BibTeX");
            assert!(bibtex.is_import());
            assert!(bibtex.is_export());

            // Import/export listing
            let io_list = catalog.list_import_export();
            assert!(!io_list.is_empty(), "expected import/export translators");
            assert!(io_list.iter().any(|t| t.label == "BibTeX"));

            // Priority-sorted URL matching
            let matches = catalog.match_url("https://www.abc.net.au/news/2024-01-01/example");
            assert!(
                matches.iter().any(|t| t.label == "ABC News Australia"),
                "expected ABC News Australia translator match, got {:?}",
                matches.iter().map(|t| &t.label).collect::<Vec<_>>()
            );
            for w in matches.windows(2) {
                assert!(w[0].priority <= w[1].priority);
            }
        }
    }

    #[test]
    fn wasm_sandbox_engine_initializes_with_fuel_memory_limits_and_aot_cache() {
        let engine = WasmSandboxEngine::new().expect("WasmSandboxEngine::new should succeed");
        assert_eq!(
            engine.policy().memory_limit_bytes,
            DEFAULT_MEMORY_LIMIT_BYTES
        );
        assert_eq!(engine.policy().fuel_limit, DEFAULT_FUEL_LIMIT);

        let store = engine.new_store().expect("new_store should succeed");
        assert_eq!(
            store.get_fuel().expect("fuel should be enabled"),
            DEFAULT_FUEL_LIMIT
        );

        // Precompile to .cwasm disk cache, deserialize safely, and execute with fuel metering.
        let cache_dir = std::env::temp_dir().join("zn-wasm-runtime-unit-test-cache");
        let cache_path = cache_dir.join("add_test.cwasm");
        let artifact = engine
            .precompile_and_cache(ADD_WASM, &cache_path)
            .expect("precompile_and_cache should succeed");
        assert_eq!(artifact.kind, WasmArtifactKind::Module);
        assert!(artifact.size_bytes > 0);
        assert!(cache_path.is_file());

        let module = engine
            .deserialize_module_file(&cache_path)
            .expect("deserialize_module_file should succeed");
        let (sum, fuel_used) = engine
            .run_core_i32_fn(&module, "add", &[19, 23])
            .expect("sandboxed execution should succeed");
        assert_eq!(sum, 42);
        assert!(fuel_used > 0, "expected nonzero fuel consumption");

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn import_text_auto_parses_bibtex_and_ris() {
        let bibtex = r#"
@article{vaswani2017attention,
  author = {Vaswani, Ashish and Shazeer, Noam},
  title = {Attention Is All You Need},
  journal = {Advances in Neural Information Processing Systems},
  year = {2017},
  volume = {30},
  doi = {10.48550/arXiv.1706.03762}
}
"#;
        let bib_items = import_text_auto(bibtex).expect("BibTeX import should succeed");
        assert_eq!(bib_items.len(), 1);
        assert_eq!(bib_items[0]["data"]["itemType"], "journalArticle");
        assert_eq!(bib_items[0]["data"]["title"], "Attention Is All You Need");
        assert_eq!(bib_items[0]["data"]["DOI"], "10.48550/arXiv.1706.03762");

        let ris = "TY  - JOUR\r\nTI  - Outcomes after liver transplantation\r\nAU  - Smith, Jane\r\nT2  - The Lancet\r\nPY  - 2023\r\nSP  - 100\r\nEP  - 110\r\nER  - \r\n";
        let ris_items = import_text_auto(ris).expect("RIS import should succeed");
        assert_eq!(ris_items.len(), 1);
        assert_eq!(ris_items[0]["data"]["itemType"], "journalArticle");
        assert_eq!(
            ris_items[0]["data"]["title"],
            "Outcomes after liver transplantation"
        );
        assert_eq!(ris_items[0]["data"]["publicationTitle"], "The Lancet");
    }

    #[test]
    fn export_items_produces_valid_bibtex_ris_csljson_csv_and_endnote() {
        let items: Vec<Value> = vec![json!({
            "key": "EX1",
            "itemType": "journalArticle",
            "title": "Outcomes after liver transplantation",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
            ],
            "publicationTitle": "The Lancet",
            "volume": "383",
            "issue": "9",
            "pages": "100-110",
            "date": "2023-11-02",
            "DOI": "10.1016/s0140-6736(23)00001-1",
            "tags": ["transplant"]
        })];

        let bib = export_items(&items, "bibtex").expect("BibTeX export should succeed");
        assert!(bib.contains("@article{"));
        assert!(bib.contains("Outcomes after liver transplantation"));
        assert!(bib.contains("The Lancet"));

        let ris = export_items(&items, "ris").expect("RIS export should succeed");
        assert!(ris.starts_with("TY  - JOUR"));
        assert!(ris.contains("AU  - Smith, Jane"));
        assert!(ris.trim_end().ends_with("ER  -"));

        let csl = export_items(&items, "csljson").expect("CSL-JSON export should succeed");
        let csl_val: Value = serde_json::from_str(&csl).expect("valid CSL-JSON");
        assert!(csl_val.is_array());

        let csv = export_items(&items, "csv").expect("CSV export should succeed");
        assert!(csv.contains("Outcomes after liver transplantation"));

        let endnote = export_items(&items, "endnote").expect("EndNote export should succeed");
        assert!(endnote.contains("<xml><records>"));
        assert!(endnote.contains("Outcomes after liver transplantation"));
        // Verify EndNote XML round-trips cleanly back through import_text_auto.
        let roundtrip =
            import_text_auto(&endnote).expect("EndNote roundtrip import should succeed");
        assert_eq!(roundtrip.len(), 1);
        assert_eq!(
            roundtrip[0]["data"]["title"],
            "Outcomes after liver transplantation"
        );
    }

    #[test]
    fn plugin_host_runtime_discovers_sample_manifests_via_zn_plugin_sup() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let folders = std::env::temp_dir().join(format!("zn-wasm-runtime-discover-{nanos}"));
        let host = PluginHostRuntime::discover_in(
            Some(folders.join("plugins")),
            Some(folders.join("old-plugins")),
            folders.join("cache"),
        );
        let samples_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/samples");
        if samples_dir.is_dir() {
            let plugins = host.list_plugins();
            assert!(
                plugins.len() >= 4,
                "expected at least 4 sample plugins, found {}",
                plugins.len()
            );

            let mcp = plugins
                .iter()
                .find(|p| p.id == "mcp-tools@zinc.example")
                .expect("mcp-tools@zinc.example sample should be discovered");
            assert_eq!(mcp.name, "MCP Tools");
            assert_eq!(mcp.version, "0.1.0");
            assert!(
                mcp.declared_permissions
                    .capabilities
                    .iter()
                    .any(|c| c == "mcp.expose"),
                "expected mcp.expose capability"
            );
            assert!(
                !mcp.permissions.is_empty(),
                "expected risk-tiered permission groups from zn-plugin-sup"
            );

            // Toggle enabled state on a custom isolated host to verify contributions & enable flag
            let isolated_cache = std::env::temp_dir().join("zn-wasm-runtime-plugin-test-cache");
            let mut isolated = PluginHostRuntime::discover_with_options(
                &[(samples_dir.clone(), true)],
                isolated_cache.clone(),
                None,
            )
            .expect("isolated discover should succeed");
            // A sample nobody has approved cannot be turned on: its required permissions are
            // approved first, as the plugin manager's permission prompt does.
            assert!(
                isolated
                    .set_enabled("mcp-tools@zinc.example", true)
                    .is_err(),
                "an unapproved plugin cannot be switched on"
            );
            let pending = isolated
                .get_plugin("mcp-tools@zinc.example")
                .expect("sample")
                .pending_approval;
            assert!(
                pending.iter().any(|id| id == "mcp.expose"),
                "the sample's required permissions wait for approval: {pending:?}"
            );
            assert!(isolated
                .approve_pending_plugin_permissions("mcp-tools@zinc.example", &pending)
                .expect("approve")
                .is_empty());
            assert!(isolated
                .set_enabled("mcp-tools@zinc.example", true)
                .unwrap());
            let contribs = isolated.contributions();
            assert!(
                contribs
                    .iter()
                    .any(|c| c.plugin_id == "mcp-tools@zinc.example"
                        && c.kind == ContributionKind::McpTool
                        && c.id == "count_tagged"),
                "expected static MCP tool contribution 'count_tagged'"
            );
            let _ = std::fs::remove_dir_all(&isolated_cache);
        }
        let _ = std::fs::remove_dir_all(&folders);
    }

    #[test]
    fn ssrf_guard_blocks_private_loopback_and_non_http_urls() {
        // Allowed public URLs
        assert!(is_safe_public_url("https://arxiv.org/abs/2401.00001"));
        assert!(is_safe_public_url("http://doi.org/10.1000/xyz123"));
        assert!(is_safe_public_url(
            "https://www.nature.com/articles/s41586-024-00001-1"
        ));
        assert!(is_safe_public_url("https://8.8.8.8/dns-query"));
        assert!(is_safe_public_url("https://[2606:4700:4700::1111]/"));

        // Rejected schemes
        assert!(!is_safe_public_url("file:///etc/passwd"));
        assert!(!is_safe_public_url("ftp://arxiv.org/pub/paper.pdf"));
        assert!(!is_safe_public_url("javascript:alert(1)"));
        assert!(!is_safe_public_url("data:text/html,<h1>hi</h1>"));

        // Rejected loopback / localhost / private names
        assert!(!is_safe_public_url("http://127.0.0.1:23119"));
        assert!(!is_safe_public_url("http://127.0.1.1/api"));
        assert!(!is_safe_public_url("http://localhost"));
        assert!(!is_safe_public_url("http://localhost:8080/items"));
        assert!(!is_safe_public_url("http://foo.localhost/"));
        assert!(!is_safe_public_url("http://printer.local/"));
        assert!(!is_safe_public_url("http://metadata.google.internal/"));
        assert!(!is_safe_public_url("http://[::1]:8080/"));
        assert!(!is_safe_public_url("http://[::ffff:127.0.0.1]/"));
        assert!(!is_safe_public_url("http://0.0.0.0/"));

        // Rejected RFC1918, link-local, CGNAT, IPv6 ULA/link-local
        assert!(!is_safe_public_url(
            "http://169.254.169.254/latest/meta-data/"
        ));
        assert!(!is_safe_public_url("http://10.0.0.1/admin"));
        assert!(!is_safe_public_url("http://172.16.5.10/"));
        assert!(!is_safe_public_url("http://192.168.1.1/"));
        assert!(!is_safe_public_url("http://100.64.0.1/"));
        assert!(!is_safe_public_url("http://[fc00::1]/"));
        assert!(!is_safe_public_url("http://[fd12:3456::1]/"));
        assert!(!is_safe_public_url("http://[fe80::1]/"));

        // Rejected obfuscated numeric/userinfo SSRF tricks
        assert!(!is_safe_public_url("http://2130706433/"));
        assert!(!is_safe_public_url("http://0x7f.0.0.1/"));
        assert!(!is_safe_public_url("http://arxiv.org@127.0.0.1/"));
    }

    #[test]
    fn quickjs_web_translator_runs_detect_and_do_web_with_dom_xpath_and_zu() {
        let translator_src = r#"{
            "translatorID": "11111111-2222-3333-4444-555555555555",
            "label": "Synthetic Scholar",
            "target": "^https?://scholar\\.example\\.org/articles/",
            "priority": 100,
            "translatorType": 4
        }

        function detectWeb(doc, url) {
            if (doc.querySelector("meta[name='citation_title']")) {
                return "journalArticle";
            }
            return false;
        }

        function doWeb(doc, url) {
            var item = new Zotero.Item("journalArticle");
            item.title = ZU.trimInternal(ZU.xpathText(doc, '//meta[@name="citation_title"]/@content'));
            item.publicationTitle = attr(doc, 'meta[name="citation_journal_title"]', 'content');
            item.date = ZU.strToISO(ZU.xpathText(doc, '//meta[@name="citation_date"]/@content'));
            item.DOI = text(doc, '.article-doi a');
            item.abstractNote = ZU.trimInternal(doc.querySelector('#abstract p').textContent);
            var authors = doc.querySelectorAll('.authors li');
            for (var i = 0; i < authors.length; i++) {
                var rawAuthor = authors[i].textContent;
                item.creators.push(ZU.cleanAuthor(rawAuthor, "author", rawAuthor.indexOf(",") !== -1));
            }
            item.tags = ZU.cleanTags(ZU.xpathText(doc, '//meta[@name="citation_keywords"]/@content'));
            item.url = url;
            Z.debug("Scraped synthetic article: " + item.title);
            item.complete();
        }
        "#;

        let html = r#"<!doctype html>
        <html>
        <head>
            <title>Synthetic Scholar Article</title>
            <meta name="citation_title" content="  Quantum   Error Correction at Scale  ">
            <meta name="citation_journal_title" content="Journal of Quantum Systems">
            <meta name="citation_date" content="March 14, 2025">
            <meta name="citation_keywords" content="quantum computing; error correction">
        </head>
        <body>
            <h1>Quantum Error Correction at Scale</h1>
            <ul class="authors">
                <li>Ada Lovelace</li>
                <li>Turing, Alan M.</li>
            </ul>
            <div class="article-doi"><a href="https://doi.org/10.1234/qec.2025.01">10.1234/qec.2025.01</a></div>
            <section id="abstract"><p>We demonstrate   fault-tolerant logical qubits.</p></section>
        </body>
        </html>"#;

        let res = run_web_translator_source(
            translator_src,
            "11111111-2222-3333-4444-555555555555",
            "Synthetic Scholar",
            "https://scholar.example.org/articles/qec-2025",
            html,
            false,
        )
        .expect("QuickJS web translator should succeed");

        assert_eq!(res.detected_type.as_deref(), Some("journalArticle"));
        assert_eq!(res.items.len(), 1);
        let item = &res.items[0];
        assert_eq!(item["itemType"], "journalArticle");
        assert_eq!(item["title"], "Quantum Error Correction at Scale");
        assert_eq!(item["publicationTitle"], "Journal of Quantum Systems");
        assert_eq!(item["date"], "2025-03-14");
        assert_eq!(item["DOI"], "10.1234/qec.2025.01");
        assert_eq!(
            item["abstractNote"],
            "We demonstrate fault-tolerant logical qubits."
        );
        assert_eq!(item["creators"][0]["firstName"], "Ada");
        assert_eq!(item["creators"][0]["lastName"], "Lovelace");
        assert_eq!(item["creators"][1]["firstName"], "Alan M.");
        assert_eq!(item["creators"][1]["lastName"], "Turing");
        assert!(res
            .logs
            .iter()
            .any(|l| l.contains("Scraped synthetic article")));
    }

    #[test]
    fn embedded_metadata_fallback_extracts_scholarly_meta_tags() {
        let html = r#"<!doctype html>
        <html>
        <head>
            <title>Fallback Page Title</title>
            <meta name="citation_title" content="Attention Is All You Need">
            <meta name="citation_author" content="Vaswani, Ashish">
            <meta name="citation_author" content="Noam Shazeer">
            <meta name="citation_journal_title" content="Advances in Neural Information Processing Systems">
            <meta name="citation_publication_date" content="2017/12/04">
            <meta name="citation_volume" content="30">
            <meta name="citation_firstpage" content="5998">
            <meta name="citation_lastpage" content="6008">
            <meta name="citation_doi" content="10.48550/arXiv.1706.03762">
            <meta name="citation_pdf_url" content="/pdf/1706.03762.pdf">
            <meta name="citation_keywords" content="transformers; self-attention">
        </head>
        <body><p>Body</p></body>
        </html>"#;

        let item = extract_embedded_metadata_fallback("https://arxiv.org/abs/1706.03762", html)
            .expect("embedded metadata fallback should extract item");
        assert_eq!(item["itemType"], "journalArticle");
        assert_eq!(item["title"], "Attention Is All You Need");
        assert_eq!(item["date"], "2017-12-04");
        assert_eq!(item["pages"], "5998-6008");
        assert_eq!(item["DOI"], "10.48550/arXiv.1706.03762");
        assert_eq!(item["creators"][0]["lastName"], "Vaswani");
        assert_eq!(item["creators"][0]["firstName"], "Ashish");
        assert_eq!(item["creators"][1]["lastName"], "Shazeer");
        assert_eq!(
            item["attachments"][0]["url"],
            "https://arxiv.org/pdf/1706.03762.pdf"
        );
    }

    fn require_catalog() -> Option<TranslatorCatalog> {
        let catalog = vendored_catalog();
        if catalog.is_empty() {
            if std::env::var_os("CI").is_some() {
                panic!(
                    "vendored Zotero translator catalog is empty under CI \
                     (fetch core/vendor/zotero via `bash scripts/zinc-vendor.sh fetch` \
                     or set ZN_TRANSLATORS_DIR)"
                );
            }
            return None;
        }
        Some(catalog)
    }

    #[test]
    fn real_zotero_translators_execute_offline_in_quickjs() {
        let Some(catalog) = require_catalog() else {
            return;
        };

        // 1. Real `arXiv.org.js`: detectWeb works purely from HTML DOM; detect_and_translate_page
        // falls back cleanly to embedded metadata when allow_network = false.
        if let Some(arxiv) = catalog.find_by_id("ecddda2e-4fc6-4aea-9f17-ef3b56d7377a") {
            let arxiv_html = r#"<!doctype html>
            <html>
            <head>
                <title>[2401.00001] Efficient Native Translators</title>
                <meta name="citation_title" content="Efficient Native Translators">
                <meta name="citation_author" content="Smith, Jane">
                <meta name="citation_date" content="2024/01/02">
                <meta name="citation_arxiv_id" content="2401.00001">
                <meta name="citation_pdf_url" content="https://arxiv.org/pdf/2401.00001">
            </head>
            <body>
                <h1 class="title">Efficient Native Translators</h1>
            </body>
            </html>"#;

            let direct = catalog
                .run_web_translator(
                    &arxiv.translator_id,
                    "https://arxiv.org/abs/2401.00001",
                    arxiv_html,
                    false,
                )
                .expect("real arXiv.org.js should evaluate cleanly offline");
            assert_eq!(direct.detected_type.as_deref(), Some("preprint"));

            let translated = catalog
                .detect_and_translate_page("https://arxiv.org/abs/2401.00001", arxiv_html, false)
                .expect("detect_and_translate_page should fall back cleanly when offline");
            assert_eq!(translated.items.len(), 1);
            assert_eq!(translated.items[0]["title"], "Efficient Native Translators");
            assert_eq!(translated.items[0]["itemType"], "preprint");
        }

        // 2. Real `Embedded Metadata.js`: runs full detectWeb + doWeb offline in QuickJS-NG!
        if let Some(em) = catalog.find_by_id("951c027d-74ac-47d4-a107-9c3069ab7b48") {
            let scholarly_html = r#"<!doctype html>
            <html>
            <head>
                <title>Direct Embedded Metadata Test</title>
                <meta name="citation_title" content="Direct Embedded Metadata Test">
                <meta name="citation_author" content="Curie, Marie">
                <meta name="citation_journal_title" content="Annales de Chimie et de Physique">
                <meta name="citation_publication_date" content="1904">
                <meta name="citation_doi" content="10.1000/curie.1904">
                <meta name="DC.title" content="Direct Embedded Metadata Test">
            </head>
            <body><article><p>Sample paper</p></article></body>
            </html>"#;

            let em_res = catalog
                .run_web_translator(
                    &em.translator_id,
                    "https://journal.example.org/curie-1904",
                    scholarly_html,
                    false,
                )
                .expect("real Embedded Metadata.js should succeed offline");
            assert_eq!(em_res.detected_type.as_deref(), Some("journalArticle"));
            assert_eq!(em_res.items.len(), 1);
            assert_eq!(em_res.items[0]["title"], "Direct Embedded Metadata Test");
            assert_eq!(em_res.items[0]["DOI"], "10.1000/curie.1904");
            assert_eq!(em_res.items[0]["creators"][0]["lastName"], "Curie");
        }

        // 3. Real `BAILII.js`: pure-DOM web translator produces a `case` item end-to-end offline!
        if let Some(bailii) = catalog.find_by_id("5ae63913-669a-4792-9f45-e089a37de9ab") {
            let bailii_html = r#"<!doctype html>
            <html>
            <head>
                <title>Example Corp v Regulator [2024] EWHC 42 (Comm) (15 January 2024)</title>
            </head>
            <body>
                <PANEL>MR JUSTICE SMITH</PANEL>
                <p>Judgment body.</p>
            </body>
            </html>"#;

            let bailii_res = catalog
                .run_web_translator(
                    &bailii.translator_id,
                    "https://www.bailii.org/ew/cases/EWHC/Comm/2024/42.html",
                    bailii_html,
                    false,
                )
                .expect("real BAILII.js should succeed offline");
            assert_eq!(bailii_res.detected_type.as_deref(), Some("case"));
            assert_eq!(bailii_res.items.len(), 1);
            assert_eq!(bailii_res.items[0]["itemType"], "case");
            assert_eq!(bailii_res.items[0]["dateDecided"], "15 January 2024");
            assert_eq!(bailii_res.items[0]["court"], "EWHC (Comm)");
        }
    }
}
