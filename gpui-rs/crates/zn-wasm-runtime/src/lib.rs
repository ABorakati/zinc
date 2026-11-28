//! Zinc Wasmtime 50.0.3 runtime crate (`zn-wasm-runtime`).
//!
//! Combines:
//! 1. **Zotero Translator Index (`TranslatorCatalog`)** — pure-Rust metadata indexer over
//!    all 752 Zotero translators in `core/vendor/zotero/translators/*.js` with priority-sorted
//!    URL regex/substring matching.
//! 2. **Wasmtime 50.0.3 Sandbox Engine (`WasmSandboxEngine`)** — fuel-metered, epoch-interruptible,
//!    memory-limited (`StoreLimitsBuilder`) sandbox with `.cwasm` AOT precompilation disk cache
//!    and Wizer-preinitialized QuickJS translator execution.
//! 3. **Fast-Path Pure-Rust Bibliographic I/O & Online Identifier Resolution** — auto-detecting
//!    BibTeX / RIS / CSL-JSON / EndNote / PubMed / MODS / RDF / CSV import & export via `zn-io`,
//!    plus DOI / arXiv / PMID / PMCID / ISBN resolution via `zn-connector::additems` + `ureq`.
//! 4. **WASM Plugin Host (`PluginHostRuntime`)** — discovers installed & sample Zinc WASM plugins,
//!    evaluates risk-tiered permissions via `zn-plugin-sup`, AOT-caches `.cwasm` artifacts, and
//!    inspects component/module exports and contributions.

pub mod io_bridge;
pub mod plugin_ui;
pub mod plugins;
pub mod sandbox;
pub mod translators;

pub use io_bridge::{
    UreqHttpBackend, export_items, import_text_auto, resolve_identifier_online,
};
pub use plugin_ui::{
    PluginMcpToolDef, PluginReaderHookEvent, PluginUiAction, PluginUiNode, PluginUiTree,
};
pub use plugins::{
    ContributionKind, PluginContribution, PluginHostRuntime, PluginSummary, WasmInspection,
};
pub use sandbox::{
    DEFAULT_FUEL_LIMIT, DEFAULT_MEMORY_LIMIT_BYTES, PrecompileArtifact, SandboxPolicy,
    SandboxState, TranslatorExecResult, WasmArtifactKind, WasmSandboxEngine,
};
pub use translators::{
    TRANSLATOR_EXPORT, TRANSLATOR_IMPORT, TRANSLATOR_SEARCH, TRANSLATOR_WEB, TranslatorCatalog,
    TranslatorMeta, extract_leading_json_object, parse_translator_file, parse_translator_header,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    /// Minimal valid WebAssembly core module exporting `(func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add)`.
    const ADD_WASM: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, // \0asm
        0x01, 0x00, 0x00, 0x00, // version 1
        // Type section (id=1): 1 type (i32, i32) -> i32
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
        // Function section (id=3): 1 func of type 0
        0x03, 0x02, 0x01, 0x00,
        // Export section (id=7): export "add" -> func 0
        0x07, 0x07, 0x01, 0x03, b'a', b'd', b'd', 0x00, 0x00,
        // Code section (id=10): 1 body: 0 locals, local.get 0, local.get 1, i32.add, end
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
    ];

    #[test]
    fn translator_catalog_discovers_real_zotero_translators() {
        let catalog = TranslatorCatalog::discover();
        let repo_translators = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../core/vendor/zotero/translators");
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
        assert_eq!(engine.policy().memory_limit_bytes, DEFAULT_MEMORY_LIMIT_BYTES);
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
        let roundtrip = import_text_auto(&endnote).expect("EndNote roundtrip import should succeed");
        assert_eq!(roundtrip.len(), 1);
        assert_eq!(
            roundtrip[0]["data"]["title"],
            "Outcomes after liver transplantation"
        );
    }

    #[test]
    fn plugin_host_runtime_discovers_sample_manifests_via_zn_plugin_sup() {
        let host = PluginHostRuntime::discover();
        let samples_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../plugin-api/samples");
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
            assert!(isolated.set_enabled("mcp-tools@zinc.example", true).unwrap());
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
    }
}
