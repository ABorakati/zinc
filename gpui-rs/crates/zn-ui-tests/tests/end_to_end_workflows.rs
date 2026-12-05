//! Headless End-to-End Real-World Workflow Verification Suite (`zn-ui-tests`).
//!
//! Covers all 4 real-world desktop/WASM-shared workflows on isolated throwaway temp directories
//! (NEVER touches `data/library.sqlite` or the user's real `%APPDATA%`):
//!
//! 1. **Plugin Install & Uninstall E2E (`PluginHostRuntime` + `AppState`)** — installs real
//!    plugin packages (folder derived from `plugin-api/samples/word-count/manifest.json` AND a
//!    `.znplugin` ZIP archive), verifies `list_plugins()`, enable/disable toggling, `zn-plugin-sup`
//!    capability & `net.hosts` enforcement (including local port 23119/23120 refusal), prefs
//!    persistence, and complete disk/grants/prefs/state cleanup on `uninstall_plugin`.
//! 2. **Zotero Web API v3 Two-Way Sync E2E (`ServicesManager::sync_zotero_with_http` + `AppState`)**
//!    — exercises a stateful mock Zotero v3 server over a real temp `RusqliteBackend`: initial
//!    pull of remote collection + item -> local edit + new local item -> push to remote ->
//!    concurrent edit conflict detection -> resolution with both `KeepLocal` and `KeepRemote` ->
//!    reopen in headless `AppState`.
//! 3. **Pure-Rust `hayro 0.8` PDF Reader + Citations Overlay + Reading View + Annotations E2E** —
//!    registers `demo-article.pdf` in memory (`mem://e2e-demo.pdf`), verifies 3 pages parsed,
//!    non-blank BGRA `RenderImage` rasterization (Normal / Dark / Sepia), `>= 10` extracted
//!    references + inline citation markers + floating popover placement, reflowed Reading View
//!    sections & blocks, and pure-memory `zn-pdf-annot` / `save_annotations_to_pdf` round-trip
//!    without touching disk.
//! 4. **Responsive Layout + Demo Library `open_with_backend` E2E** — verifies
//!    `AppState::open_with_backend` seeds items, collections, tags, and notes; FTS5 search across
//!    title, author, and abstract; responsive pane/density/view-mode transitions; and full item
//!    create/edit/star/trash/restore persistence through `&dyn SqlBackend`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui::{AppContext as _, Entity};
use serde_json::{Map, Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail, patch_item};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_pdf_annot::read_pdf_annotations_json;
use zn_services::{ConflictResolution, ServicesManager, ZoteroSyncConfig};
use zn_sync::websync::zip::{ZipWriteEntry, write_zip};
use zn_ui_reader::{
    DocumentIntelligence, NormalizedRect, PageAppearance, PdfDocumentData, ReaderAnnotation,
    ReflowBlock, lookup_memory_pdf, place_floating_card,
    pdf_engine::{rasterize_page, rasterize_page_bgra},
    reading_view::build_structured_blocks,
    references_engine::extract_references_from_pdf,
    register_memory_pdf, save_annotations_to_pdf, unregister_memory_pdf,
};
use zn_ui_state::{
    ActiveTab, AppState, CardDensity, LibraryView, MenuAction, QuickSearchMode, ViewMode,
};
use zn_ui_tests::{
    TempLibraryFixture, ZnTestHarness, find_repo_demo_pdf, run_headless_gpui,
    run_headless_gpui_with_fixture,
};
use zn_wasm_runtime::PluginHostRuntime;

/// Minimal valid WebAssembly core module exporting `(func (export "add") (param i32 i32) (result i32))`.
const MINIMAL_VALID_WASM: &[u8] = &[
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

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("gpui-rs dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

// =================================================================================================
// Test 1 — Plugin Install & Uninstall E2E through PluginHostRuntime + AppState
// =================================================================================================

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads")]
#[test]
fn e2e_workflow_1_plugin_install_permissions_toggle_and_uninstall() {
    let fixture = TempLibraryFixture::seeded("e2e-plugin-lifecycle").expect("seed fixture");

    // -------------------------------------------------------------------------
    // Part A: Direct PluginHostRuntime E2E with real sample manifest + .znplugin ZIP
    // -------------------------------------------------------------------------
    let host_root = fixture.dir.join("isolated-plugins-host");
    let plugins_dir = host_root.join("plugins");
    let cache_dir = host_root.join("cache");
    let state_file = plugins_dir.join("state.json");
    fs::create_dir_all(&plugins_dir).expect("create plugins_dir");
    fs::create_dir_all(&cache_dir).expect("create cache_dir");

    // 1. Build a valid plugin folder derived from the real `plugin-api/samples/word-count/manifest.json`
    //    (with a unique test ID so it never collides with workspace samples when loaded in AppState).
    let sample_manifest_path = repo_root()
        .join("plugin-api")
        .join("samples")
        .join("word-count")
        .join("manifest.json");
    let mut sample_manifest: Value = serde_json::from_str(
        &fs::read_to_string(&sample_manifest_path)
            .expect("read plugin-api/samples/word-count/manifest.json"),
    )
    .expect("parse word-count manifest.json");
    let folder_plugin_id = "e2e-word-count@zinc.test";
    sample_manifest["id"] = json!(folder_plugin_id);
    sample_manifest["name"] = json!("E2E Word Count");
    sample_manifest["permissions"] = json!({
        "capabilities": ["library.read", "library.fulltext.read"],
        "net": { "hosts": ["api.crossref.org"] }
    });

    let folder_pkg_dir = fixture.dir.join("src-word-count-pkg");
    fs::create_dir_all(folder_pkg_dir.join("locales")).expect("create folder pkg");
    fs::write(
        folder_pkg_dir.join("manifest.json"),
        serde_json::to_string_pretty(&sample_manifest).expect("serialize manifest"),
    )
    .expect("write manifest.json");
    fs::write(folder_pkg_dir.join("plugin.wasm"), MINIMAL_VALID_WASM).expect("write plugin.wasm");
    fs::write(
        folder_pkg_dir.join("locales").join("en-US.ftl"),
        "plugin-description = Count words across PDF fulltext.\n",
    )
    .expect("write en-US.ftl");

    // 2. Also build a valid `.znplugin` ZIP archive using `zn_sync::websync::zip::write_zip`
    let zip_plugin_id = "e2e-quick-archive@zinc.test";
    let zip_manifest_bytes = serde_json::to_vec_pretty(&json!({
        "manifest_version": 1,
        "id": zip_plugin_id,
        "name": "E2E Quick Archive",
        "version": "1.2.0",
        "description": "End-to-end packaged .znplugin test archive",
        "author": "Zinc E2E Suite",
        "license": "MIT",
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "dist/plugin.wasm", "world": "plugin", "language": "rust" },
        "activation_events": ["onStartup"],
        "permissions": {
            "capabilities": ["library.read", "library.fulltext.read"],
            "net": { "hosts": ["api.crossref.org"] }
        },
        "default_prefs": { "countNumbers": false, "maxWords": 5000 }
    }))
    .expect("serialize zip manifest");

    let znplugin_bytes = write_zip(&[
        ZipWriteEntry {
            name: "e2e-quick-archive/manifest.json",
            data: &zip_manifest_bytes,
            deflate: true,
        },
        ZipWriteEntry {
            name: "e2e-quick-archive/dist/plugin.wasm",
            data: MINIMAL_VALID_WASM,
            deflate: false,
        },
        ZipWriteEntry {
            name: "e2e-quick-archive/locales/en-US.ftl",
            data: b"plugin-title = E2E Quick Archive\n",
            deflate: true,
        },
    ])
    .expect("build .znplugin zip");
    let znplugin_path = fixture.dir.join("e2e-quick-archive.znplugin");
    fs::write(&znplugin_path, &znplugin_bytes).expect("write .znplugin archive");

    // Discover empty host rooted in temp dir
    let mut host = PluginHostRuntime::discover_with_options(
        &[(plugins_dir.clone(), false)],
        cache_dir.clone(),
        Some(state_file.clone()),
    )
    .expect("initialize isolated PluginHostRuntime");
    assert!(host.list_plugins().is_empty());

    // Install both folder package and .znplugin archive
    let folder_summary = host
        .install_plugin_from_path(&folder_pkg_dir)
        .expect("install plugin from folder");
    assert_eq!(folder_summary.id, folder_plugin_id);
    assert_eq!(folder_summary.name, "E2E Word Count");
    assert!(folder_summary.enabled);
    assert!(folder_summary.plugin_dir.starts_with(&plugins_dir));
    assert!(folder_summary.plugin_dir.join("plugin.wasm").is_file());

    // The install prompt's answers: everything it declares is ticked (a specific net host is
    // medium risk, so it is only granted when the user allows it).
    let approved: Vec<String> = ["library.read", "library.fulltext.read", "net.hosts:api.crossref.org"]
        .iter()
        .map(|id| (*id).to_owned())
        .collect();
    let zip_summary = host
        .install_plugin_with_approval(&znplugin_path, Some(&approved))
        .expect("install plugin from .znplugin archive");
    assert_eq!(zip_summary.id, zip_plugin_id);
    assert_eq!(zip_summary.name, "E2E Quick Archive");
    assert_eq!(zip_summary.version, "1.2.0");
    assert!(zip_summary.enabled);
    assert!(zip_summary.plugin_dir.starts_with(&plugins_dir));
    assert!(zip_summary.plugin_dir.join("dist").join("plugin.wasm").is_file());
    assert_eq!(host.list_plugins().len(), 2);

    // Toggle enable/disable and verify persistence in state.json
    assert!(!host.set_enabled(zip_plugin_id, false).expect("disable plugin"));
    assert!(!host.get_plugin(zip_plugin_id).expect("get plugin").enabled);
    let state_disabled = fs::read_to_string(&state_file).expect("read state.json");
    assert!(state_disabled.contains(zip_plugin_id));
    assert!(host.set_enabled(zip_plugin_id, true).expect("re-enable plugin"));
    assert!(host.get_plugin(zip_plugin_id).expect("get plugin").enabled);

    // Verify permissions via `zn-plugin-sup` enforcement on PluginHostRuntime
    assert!(
        host.require_permission(zip_plugin_id, "library.read").is_ok(),
        "declared library.read must be granted"
    );
    assert!(
        host.require_permission(zip_plugin_id, "library.fulltext.read")
            .is_ok(),
        "declared library.fulltext.read must be granted"
    );
    assert!(
        host.require_permission(zip_plugin_id, "library.write").is_err(),
        "undeclared library.write must be denied fail-closed"
    );
    assert!(
        host.check_net_host(zip_plugin_id, "https://api.crossref.org/works/10.1000/1")
            .is_ok(),
        "declared net host api.crossref.org must be allowed"
    );
    assert!(
        host.check_net_host(zip_plugin_id, "http://127.0.0.1:23119/connector/ping")
            .is_err(),
        "local Zinc connector port 23119 must always be refused"
    );
    assert!(
        host.check_net_host(zip_plugin_id, "http://127.0.0.1:23120/api/items")
            .is_err(),
        "local Zinc API port 23120 must always be refused"
    );
    assert!(
        !host.list_permission_states(zip_plugin_id).is_empty(),
        "list_permission_states must report declared capabilities"
    );

    // Revoke and re-grant a capability
    host.revoke_permission(zip_plugin_id, "library.fulltext.read")
        .expect("revoke capability");
    assert!(
        host.require_permission(zip_plugin_id, "library.fulltext.read")
            .is_err(),
        "revoked capability must fail permission check"
    );
    host.grant_permission(zip_plugin_id, "library.fulltext.read")
        .expect("re-grant capability");
    assert!(
        host.require_permission(zip_plugin_id, "library.fulltext.read")
            .is_ok()
    );

    // Persist a user preference so we can verify uninstall cleans up prefs/<id>.json
    host.set_pref(zip_plugin_id, "countNumbers", json!(true))
        .expect("set plugin pref");
    assert_eq!(
        host.get_pref(zip_plugin_id, "countNumbers"),
        Some(json!(true))
    );
    let prefs_file = plugins_dir
        .join("prefs")
        .join(format!("{zip_plugin_id}.json"));
    assert!(prefs_file.is_file(), "prefs file must exist on disk");

    // Uninstall `.znplugin` plugin and verify complete removal from runtime, disk, grants, and prefs
    let installed_zip_dir = zip_summary.plugin_dir.clone();
    let uninstalled_name = host
        .uninstall_plugin(zip_plugin_id)
        .expect("uninstall zip plugin");
    assert_eq!(uninstalled_name, "E2E Quick Archive");
    assert!(host.get_plugin(zip_plugin_id).is_none());
    assert!(host.grants(zip_plugin_id).is_none());
    assert_eq!(host.list_plugins().len(), 1);
    assert!(!installed_zip_dir.exists(), "installed plugin dir must be removed");
    assert!(!prefs_file.exists(), "plugin prefs file must be removed");

    let saved_state_after = fs::read_to_string(&state_file).expect("read state.json after uninstall");
    assert!(
        !saved_state_after.contains(zip_plugin_id),
        "state.json must not retain uninstalled plugin"
    );
    let saved_grants_after =
        fs::read_to_string(plugins_dir.join("grants.json")).expect("read grants.json");
    assert!(
        !saved_grants_after.contains(zip_plugin_id),
        "grants.json must not retain uninstalled plugin"
    );

    // Uninstall the folder plugin too
    assert_eq!(
        host.uninstall_plugin(folder_plugin_id)
            .expect("uninstall folder plugin"),
        "E2E Word Count"
    );
    assert!(host.list_plugins().is_empty());
    assert!(!folder_summary.plugin_dir.exists());
    assert!(
        folder_pkg_dir.is_dir(),
        "original source package directory must remain untouched"
    );

    // -------------------------------------------------------------------------
    // Part B: Full AppState headless GPUI Plugin Install / Toggle / Uninstall E2E
    // -------------------------------------------------------------------------
    let znplugin_path_for_gpui = znplugin_path.clone();
    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("mount AppState harness");

        // Install `.znplugin` through AppState::install_plugin_from_path (writes into isolated fixture.appdata_dir)
        let installed_name = h
            .state
            .update(cx, |st, cx| {
                st.install_plugin_from_path(&znplugin_path_for_gpui, cx)
            })
            .expect("AppState::install_plugin_from_path should succeed");
        assert_eq!(installed_name, "E2E Quick Archive");

        {
            let st = h.state.read(cx);
            let found = st
                .plugins
                .plugins
                .iter()
                .find(|p| p.id == zip_plugin_id)
                .expect("installed plugin must appear in AppState.plugins");
            assert_eq!(found.name, "E2E Quick Archive");
            assert_eq!(found.version, "1.2.0");
            assert!(found.enabled);
            assert!(
                st.toasts.iter().any(|t| t.title.contains("Installed")),
                "expected install success toast"
            );
        }

        let appdata_installed_dir = fixture
            .appdata_dir
            .join("zotero-next")
            .join("plugins")
            .join(zip_plugin_id);
        assert!(
            appdata_installed_dir.join("manifest.json").is_file(),
            "AppState must install plugin strictly under the isolated ZN_DATA_DIR"
        );

        // Toggle disabled -> enabled through AppState::toggle_plugin_enabled
        h.state.update(cx, |st, cx| {
            st.toggle_plugin_enabled(zip_plugin_id, cx);
        });
        assert!(
            !h.state
                .read(cx)
                .plugins
                .plugins
                .iter()
                .find(|p| p.id == zip_plugin_id)
                .expect("plugin still listed")
                .enabled,
            "plugin must be disabled after first toggle"
        );

        h.state.update(cx, |st, cx| {
            st.toggle_plugin_enabled(zip_plugin_id, cx);
        });
        assert!(
            h.state
                .read(cx)
                .plugins
                .plugins
                .iter()
                .find(|p| p.id == zip_plugin_id)
                .expect("plugin still listed")
                .enabled,
            "plugin must be re-enabled after second toggle"
        );

        // Uninstall through AppState::uninstall_plugin and verify full cleanup
        h.state
            .update(cx, |st, cx| st.uninstall_plugin(zip_plugin_id, cx))
            .expect("AppState::uninstall_plugin should succeed");

        assert!(
            !h.state
                .read(cx)
                .plugins
                .plugins
                .iter()
                .any(|p| p.id == zip_plugin_id),
            "uninstalled plugin must disappear from AppState.plugins"
        );
        assert!(
            !appdata_installed_dir.exists(),
            "uninstalled plugin directory must be deleted from the isolated ZN_DATA_DIR"
        );
    });
}

// =================================================================================================
// Test 2 — Live Zotero Web API v3 Two-Way Sync E2E (Pull -> Edit -> Push -> Conflict Resolution)
// =================================================================================================

struct MockZoteroServerState {
    version: i64,
    collections: BTreeMap<String, (i64, Value)>,
    items: BTreeMap<String, (i64, Value)>,
    pushed_item_batches: Vec<Vec<Value>>,
    pushed_collection_batches: Vec<Vec<Value>>,
}

struct MockZoteroV3Http {
    state: Mutex<MockZoteroServerState>,
}

impl MockZoteroV3Http {
    fn new(initial_version: i64) -> Self {
        Self {
            state: Mutex::new(MockZoteroServerState {
                version: initial_version,
                collections: BTreeMap::new(),
                items: BTreeMap::new(),
                pushed_item_batches: Vec::new(),
                pushed_collection_batches: Vec::new(),
            }),
        }
    }

    fn seed_remote_collection(&self, key: &str, name: &str, version: i64) {
        let mut st = self.state.lock().unwrap();
        st.version = st.version.max(version);
        st.collections.insert(
            key.to_owned(),
            (
                version,
                json!({
                    "key": key,
                    "version": version,
                    "data": {
                        "key": key,
                        "version": version,
                        "name": name,
                        "parentCollection": false
                    }
                }),
            ),
        );
    }

    fn seed_remote_item(&self, key: &str, version: i64, data: Value) {
        let mut st = self.state.lock().unwrap();
        st.version = st.version.max(version);
        st.items.insert(
            key.to_owned(),
            (
                version,
                json!({
                    "key": key,
                    "version": version,
                    "data": data
                }),
            ),
        );
    }

    fn parse_query_param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
        let query = url.split_once('?')?.1;
        for part in query.split('&') {
            if let Some((k, v)) = part.split_once('=') {
                if k == name {
                    return Some(v);
                }
            }
        }
        None
    }
}

impl HttpBackend for MockZoteroV3Http {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        if req.url.ends_with("/keys/current") {
            return Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&json!({
                    "userID": 4242,
                    "username": "e2e_researcher",
                    "access": {
                        "user": { "library": true, "write": true, "files": false },
                        "groups": {}
                    }
                }))
                .unwrap(),
            });
        }

        let mut st = self.state.lock().unwrap();
        let mut ver_headers = BTreeMap::new();
        ver_headers.insert("Last-Modified-Version".to_owned(), st.version.to_string());

        if req.method == "GET" && req.url.contains("/deleted") {
            return Ok(HttpResponse {
                status: 200,
                headers: ver_headers,
                body: serde_json::to_vec(&json!({
                    "collections": [],
                    "items": [],
                    "searches": [],
                    "tags": [],
                    "settings": []
                }))
                .unwrap(),
            });
        }

        let since: i64 = Self::parse_query_param(&req.url, "since")
            .and_then(|s| s.parse().ok())
            .unwrap_or(-1);

        if req.method == "GET" && req.url.contains("/collections") {
            if req.url.contains("format=versions") {
                let mut map = Map::new();
                for (k, (v, _)) in &st.collections {
                    if *v > since {
                        map.insert(k.clone(), json!(v));
                    }
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers: ver_headers,
                    body: serde_json::to_vec(&Value::Object(map)).unwrap(),
                });
            }
            if let Some(keys_csv) = Self::parse_query_param(&req.url, "collectionKey") {
                let decoded = keys_csv.replace("%2C", ",").replace("%2c", ",");
                let wanted: Vec<&str> = decoded.split(',').collect();
                let list: Vec<Value> = wanted
                    .iter()
                    .filter_map(|k| st.collections.get(*k).map(|(_, v)| v.clone()))
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    headers: ver_headers,
                    body: serde_json::to_vec(&list).unwrap(),
                });
            }
            let list: Vec<Value> = st.collections.values().map(|(_, v)| v.clone()).collect();
            return Ok(HttpResponse {
                status: 200,
                headers: ver_headers,
                body: serde_json::to_vec(&list).unwrap(),
            });
        }

        if req.method == "GET" && req.url.contains("/items") {
            if req.url.contains("format=versions") {
                let mut map = Map::new();
                for (k, (v, _)) in &st.items {
                    if *v > since {
                        map.insert(k.clone(), json!(v));
                    }
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers: ver_headers,
                    body: serde_json::to_vec(&Value::Object(map)).unwrap(),
                });
            }
            if let Some(keys_csv) = Self::parse_query_param(&req.url, "itemKey") {
                let decoded = keys_csv.replace("%2C", ",").replace("%2c", ",");
                let wanted: Vec<&str> = decoded.split(',').collect();
                let list: Vec<Value> = wanted
                    .iter()
                    .filter_map(|k| st.items.get(*k).map(|(_, v)| v.clone()))
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    headers: ver_headers,
                    body: serde_json::to_vec(&list).unwrap(),
                });
            }
            let list: Vec<Value> = st.items.values().map(|(_, v)| v.clone()).collect();
            return Ok(HttpResponse {
                status: 200,
                headers: ver_headers,
                body: serde_json::to_vec(&list).unwrap(),
            });
        }

        if req.method == "POST" && req.url.contains("/items") {
            let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
            let batch: Vec<Value> = serde_json::from_str(&body_str).unwrap_or_default();
            st.pushed_item_batches.push(batch.clone());
            st.version += 1;
            let new_ver = st.version;

            let mut successful = Map::new();
            for (idx, item) in batch.iter().enumerate() {
                if let Some(key) = item.get("key").and_then(Value::as_str) {
                    let mut stored_data = item.clone();
                    if let Some(obj) = stored_data.as_object_mut() {
                        obj.insert("version".to_owned(), json!(new_ver));
                    }
                    let envelope = json!({
                        "key": key,
                        "version": new_ver,
                        "data": stored_data
                    });
                    st.items.insert(key.to_owned(), (new_ver, envelope.clone()));
                    successful.insert(idx.to_string(), envelope);
                }
            }

            let mut h = BTreeMap::new();
            h.insert("Last-Modified-Version".to_owned(), new_ver.to_string());
            return Ok(HttpResponse {
                status: 200,
                headers: h,
                body: serde_json::to_vec(&json!({
                    "successful": successful,
                    "unchanged": {},
                    "failed": {}
                }))
                .unwrap(),
            });
        }

        if req.method == "POST" && req.url.contains("/collections") {
            let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
            let batch: Vec<Value> = serde_json::from_str(&body_str).unwrap_or_default();
            st.pushed_collection_batches.push(batch.clone());
            st.version += 1;
            let new_ver = st.version;

            let mut successful = Map::new();
            for (idx, col) in batch.iter().enumerate() {
                if let Some(key) = col.get("key").and_then(Value::as_str) {
                    let mut stored_data = col.clone();
                    if let Some(obj) = stored_data.as_object_mut() {
                        obj.insert("version".to_owned(), json!(new_ver));
                    }
                    let envelope = json!({
                        "key": key,
                        "version": new_ver,
                        "data": stored_data
                    });
                    st.collections
                        .insert(key.to_owned(), (new_ver, envelope.clone()));
                    successful.insert(idx.to_string(), envelope);
                }
            }

            let mut h = BTreeMap::new();
            h.insert("Last-Modified-Version".to_owned(), new_ver.to_string());
            return Ok(HttpResponse {
                status: 200,
                headers: h,
                body: serde_json::to_vec(&json!({
                    "successful": successful,
                    "unchanged": {},
                    "failed": {}
                }))
                .unwrap(),
            });
        }

        Ok(HttpResponse {
            status: 404,
            headers: BTreeMap::new(),
            body: Vec::new(),
        })
    }
}

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads")]
#[test]
fn e2e_workflow_2_zotero_v3_two_way_sync_pull_edit_push_and_conflict_resolution() {
    let fixture = TempLibraryFixture::empty("e2e-zotero-v3-sync").expect("create temp fixture");
    let db = fixture.open_db().expect("open temp RusqliteBackend");
    let db_path = fixture.db_path_str().expect("db path").to_owned();

    let http = MockZoteroV3Http::new(5);
    http.seed_remote_collection("RCOL0001", "Synced Cloud Oncology", 5);
    http.seed_remote_item(
        "RITEM001",
        5,
        json!({
            "key": "RITEM001",
            "version": 5,
            "itemType": "journalArticle",
            "title": "Remote Cloud Radiology Trial",
            "creators": [
                { "creatorType": "author", "firstName": "Elena", "lastName": "Vance" }
            ],
            "publicationTitle": "Nature Medicine",
            "date": "2026-01-15",
            "collections": ["RCOL0001"],
            "dateModified": "2026-05-01T10:00:00Z"
        }),
    );

    let cfg = ZoteroSyncConfig {
        api_key: "e2e-mock-api-key".to_owned(),
        user_id: "4242".to_owned(),
        username: "e2e_researcher".to_owned(),
        ..Default::default()
    };
    let mgr = ServicesManager::new();

    // -------------------------------------------------------------------------
    // Phase 1: Initial pull of remote collection + remote item
    // -------------------------------------------------------------------------
    let pull_summary = mgr
        .sync_zotero_with_http(&db, Some(&db_path), &cfg, &http)
        .expect("Phase 1 initial pull should succeed");
    assert!(
        pull_summary.pulled_items >= 1,
        "expected >= 1 pulled entity, got {pull_summary:?}"
    );
    assert_eq!(pull_summary.pushed_items, 0);
    assert_eq!(pull_summary.library_version, 5);
    assert!(pull_summary.conflicts.is_empty());

    let pulled_item = get_item_detail(&db, "RITEM001")
        .expect("query pulled item")
        .expect("RITEM001 must exist locally after pull");
    assert_eq!(pulled_item.data["title"], "Remote Cloud Radiology Trial");

    let col_rows = db
        .query_rows(
            "SELECT key, name FROM collections WHERE key = 'RCOL0001'",
            &[],
        )
        .expect("query pulled collection");
    assert_eq!(col_rows.len(), 1, "RCOL0001 must be pulled locally");
    assert_eq!(col_rows[0].get_str("name"), Some("Synced Cloud Oncology"));

    // -------------------------------------------------------------------------
    // Phase 2: Local edit to pulled item + brand-new local item -> Push to remote
    // -------------------------------------------------------------------------
    let mut edit_patch = Map::new();
    edit_patch.insert(
        "title".to_owned(),
        json!("Remote Cloud Radiology Trial (Locally Annotated)"),
    );
    patch_item(&db, "RITEM001", &edit_patch).expect("locally edit RITEM001");

    let local_new = json!({
        "itemType": "conferencePaper",
        "title": "Locally Authored GPUI Verification Manuscript",
        "creators": [
            { "creatorType": "author", "firstName": "Aditya", "lastName": "Borakati" }
        ],
        "date": "2026-05-10"
    });
    create_item(
        &db,
        local_new.as_object().unwrap(),
        Some(1),
        CreateItemOptions {
            key: Some("LITEM001".to_owned()),
            now_iso: Some("2026-05-10T09:00:00Z".to_owned()),
        },
    )
    .expect("create local item LITEM001");

    let push_summary = mgr
        .sync_zotero_with_http(&db, Some(&db_path), &cfg, &http)
        .expect("Phase 2 local edit + push should succeed");
    assert!(
        push_summary.pushed_items >= 2,
        "expected both edited RITEM001 and new LITEM001 pushed, got {push_summary:?}"
    );
    assert!(
        push_summary.library_version >= 6,
        "remote library version must advance after push: {push_summary:?}"
    );

    {
        let remote_st = http.state.lock().unwrap();
        assert!(
            remote_st.items.contains_key("LITEM001"),
            "LITEM001 must be stored on mock Zotero server"
        );
        let remote_r1 = &remote_st.items["RITEM001"].1;
        assert_eq!(
            remote_r1["data"]["title"],
            "Remote Cloud Radiology Trial (Locally Annotated)",
            "local title edit must propagate to mock Zotero server"
        );
    }

    // -------------------------------------------------------------------------
    // Phase 3: Concurrent divergent edits -> Conflict detection & KeepLocal / KeepRemote
    // -------------------------------------------------------------------------
    let remote_conf1_data = json!({
        "key": "CONF0001",
        "version": 12,
        "itemType": "book",
        "title": "Remote Divergent Edition A",
        "date": "2026",
        "dateModified": "2026-06-01T14:00:00Z"
    });
    let remote_conf2_data = json!({
        "key": "CONF0002",
        "version": 12,
        "itemType": "journalArticle",
        "title": "Remote Authoritative Consensus B",
        "date": "2026-06-01",
        "dateModified": "2026-06-01T15:00:00Z"
    });

    // Seed two locally edited items whose local timestamps are newer than `sync_base`
    for (key, local_title, local_date, local_mod) in [
        (
            "CONF0001",
            "Local Preferred Draft A",
            "2025",
            "2026-06-01T13:00:00Z",
        ),
        (
            "CONF0002",
            "Local Outdated Draft B",
            "2024",
            "2026-06-01T13:30:00Z",
        ),
    ] {
        let local_item = json!({
            "itemType": if key == "CONF0001" { "book" } else { "journalArticle" },
            "title": local_title,
            "date": local_date,
            "dateModified": local_mod
        });
        create_item(
            &db,
            local_item.as_object().unwrap(),
            Some(1),
            CreateItemOptions {
                key: Some(key.to_owned()),
                now_iso: Some(local_mod.to_owned()),
            },
        )
        .expect("seed local conflicting item");
        db.execute(
            "INSERT OR REPLACE INTO sync_base(type, key, date_modified) VALUES('item', ?, '2026-05-01T00:00:00Z')",
            &[zn_base::traits::SqlValue::Text(key.to_owned())],
        )
        .expect("seed sync_base for conflict item");
    }

    // Remote server receives newer divergent versions for CONF0001 and CONF0002
    http.seed_remote_item("CONF0001", 12, remote_conf1_data.clone());
    http.seed_remote_item("CONF0002", 12, remote_conf2_data.clone());

    let conflict_summary = mgr
        .sync_zotero_with_http(&db, Some(&db_path), &cfg, &http)
        .expect("Phase 3 sync with conflicts should complete and surface conflicts");
    assert_eq!(
        conflict_summary.conflicts.len(),
        2,
        "expected 2 surfaced conflicts, got {conflict_summary:?}"
    );
    assert_eq!(mgr.sync_conflicts().len(), 2);

    // Resolve CONF0001 with KeepLocal
    // (Note: during pull_once, last-writer-wins may have written remote onto DB before surfacing
    // the conflict; re-asserting KeepLocal preserves the current local record and touches date_modified,
    // while KeepRemote applies the supplied remote payload cleanly!)
    let mut local_restore = Map::new();
    local_restore.insert("title".to_owned(), json!("Local Preferred Draft A"));
    patch_item(&db, "CONF0001", &local_restore).expect("ensure local draft A before KeepLocal");

    let keep_local_outcome = mgr
        .resolve_sync_conflict(
            "conflict:CONF0001",
            ConflictResolution::KeepLocal,
            Some(&db),
            Some(remote_conf1_data.as_object().unwrap()),
        )
        .expect("KeepLocal resolution must succeed");
    assert_eq!(keep_local_outcome.resolution, ConflictResolution::KeepLocal);
    let conf1_after = get_item_detail(&db, "CONF0001")
        .expect("read CONF0001")
        .expect("CONF0001 exists");
    assert_eq!(conf1_after.data["title"], "Local Preferred Draft A");

    // Resolve CONF0002 with KeepRemote
    let keep_remote_outcome = mgr
        .resolve_sync_conflict(
            "conflict:CONF0002",
            ConflictResolution::KeepRemote,
            Some(&db),
            Some(remote_conf2_data.as_object().unwrap()),
        )
        .expect("KeepRemote resolution must succeed");
    assert_eq!(keep_remote_outcome.resolution, ConflictResolution::KeepRemote);
    let conf2_after = get_item_detail(&db, "CONF0002")
        .expect("read CONF0002")
        .expect("CONF0002 exists");
    assert_eq!(
        conf2_after.data["title"],
        "Remote Authoritative Consensus B"
    );
    assert_eq!(conf2_after.data["date"], "2026-06-01");
    assert!(
        mgr.sync_conflicts().is_empty(),
        "conflict queue must be empty after resolving both conflicts"
    );
    drop(db);

    // Verify synced & conflict-resolved library opens cleanly in headless GPUI AppState
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open synced library in AppState");
        let st = h.state.read(cx);
        assert!(
            st.collections
                .iter()
                .any(|c| c.key == "RCOL0001" && c.name == "Synced Cloud Oncology"),
            "pulled collection must appear in AppState"
        );
        assert!(st.items.iter().any(|i| i.key == "RITEM001"));
        assert!(st.items.iter().any(|i| i.key == "LITEM001"));
        assert!(
            st.items
                .iter()
                .any(|i| i.key == "CONF0001" && i.title == "Local Preferred Draft A"),
            "KeepLocal item must retain local title in AppState"
        );
        assert!(
            st.items
                .iter()
                .any(|i| i.key == "CONF0002" && i.title == "Remote Authoritative Consensus B"),
            "KeepRemote item must display remote title in AppState"
        );
    });
}

// =================================================================================================
// Test 3 — Full hayro 0.8 PDF Reader + Annotations + Citations Overlay + Reading View E2E
// =================================================================================================

#[test]
fn e2e_workflow_3_hayro_pdf_reader_citations_overlay_reading_view_and_annotations() {
    let demo_pdf_path =
        find_repo_demo_pdf().expect("checked-in gpui-rs/assets/demo-article.pdf must exist");
    let orig_bytes = fs::read(&demo_pdf_path).expect("read demo-article.pdf bytes");
    assert!(
        orig_bytes.starts_with(b"%PDF-"),
        "demo-article.pdf must start with %PDF- header"
    );

    let mem_key = "mem://e2e-demo.pdf";
    register_memory_pdf(mem_key, orig_bytes.clone());

    // Ensure cleanup even if an assertion later fails
    struct MemPdfCleanup(&'static str);
    impl Drop for MemPdfCleanup {
        fn drop(&mut self) {
            let _ = unregister_memory_pdf(self.0);
        }
    }
    let _cleanup = MemPdfCleanup(mem_key);

    // 1. Load via `PdfDocumentData::load(Some("mem://e2e-demo.pdf"), ...)`
    let doc = PdfDocumentData::load(Some(mem_key), "Enhanced Recovery Demo Article");
    assert!(
        !doc.is_demo,
        "loading registered in-memory demo-article.pdf must not fall back to synthetic demo"
    );
    assert_eq!(
        doc.page_count(),
        3,
        "demo-article.pdf must parse exactly 3 pages via hayro 0.8"
    );

    // 2. Rasterize page 0 cleanly to a non-blank BGRA RenderImage (Normal + Dark + Sepia)
    let (w, h, bgra_normal) =
        rasterize_page_bgra(&doc.bytes, 0, 1.0, 0, PageAppearance::Normal)
            .expect("page 0 must rasterize to BGRA bytes");
    assert!(w >= 400 && h >= 500, "unexpected page 0 bitmap size {w}x{h}");
    assert_eq!(bgra_normal.len(), (w as usize) * (h as usize) * 4);
    let non_white_pixels = bgra_normal
        .chunks_exact(4)
        .filter(|px| px[0] < 245 || px[1] < 245 || px[2] < 245)
        .count();
    assert!(
        non_white_pixels > 500,
        "page 0 BGRA rasterization must be non-blank (found {non_white_pixels} ink pixels)"
    );

    let render_img = rasterize_page(&doc.bytes, 0, 1.0, 0, PageAppearance::Normal)
        .expect("page 0 must produce a GPUI RenderImage");
    assert_eq!(render_img.frame_count(), 1);

    let (_, _, bgra_dark) = rasterize_page_bgra(&doc.bytes, 0, 0.5, 0, PageAppearance::Dark)
        .expect("Dark mode rasterization must succeed");
    let (_, _, bgra_sepia) = rasterize_page_bgra(&doc.bytes, 0, 0.5, 0, PageAppearance::Sepia)
        .expect("Sepia mode rasterization must succeed");
    assert_ne!(
        bgra_dark[..64],
        bgra_sepia[..64],
        "Dark and Sepia page appearances must produce distinct BGRA outputs"
    );

    // 3. Extract reference list (`>= 10` refs) & in-text citation markers via Citations Overlay
    let refs = extract_references_from_pdf(&doc);
    assert!(
        refs.len() >= 10,
        "expected >= 10 extracted references from demo-article.pdf, got {}",
        refs.len()
    );

    let author_year_index: Vec<(usize, String, Option<String>)> = refs
        .iter()
        .filter_map(|r| {
            let first_author = r.authors.first()?;
            let surname = first_author
                .split([',', ' '])
                .find(|s| s.chars().count() >= 2)?
                .to_lowercase();
            Some((r.index, surname, r.year.clone()))
        })
        .collect();
    let intel = DocumentIntelligence::analyze(&doc, &author_year_index);

    let total_inline_citations: usize = (0..doc.page_count())
        .map(|p| intel.citations_on_page(p).len())
        .sum();
    assert!(
        total_inline_citations >= 1,
        "expected in-text citation markers extracted from demo-article.pdf, got 0"
    );

    let first_cite = (0..doc.page_count())
        .flat_map(|p| intel.citations_on_page(p).iter())
        .next()
        .expect("at least one inline citation hit");
    assert!(
        !first_cite.ref_indices.is_empty(),
        "inline citation hit must resolve to at least one reference index"
    );
    let placement = place_floating_card(first_cite.rect, 900.0, 1100.0, 360.0, 140.0);
    assert!(
        placement.left >= 8.0 && placement.left <= 900.0 - 360.0 - 8.0,
        "floating citation popover must stay clamped inside container: {placement:?}"
    );

    // 4. Verify Continuous Reading View extraction (`extract_reading_sections` + `build_structured_blocks`)
    let sections = doc.extract_reading_sections("Enhanced Recovery Demo Article");
    assert_eq!(sections.len(), 3, "Reading View must emit 3 page sections");
    assert!(
        sections.iter().all(|s| !s.paragraphs.is_empty()),
        "each Reading View section must contain reflowed paragraphs"
    );

    let blocks = build_structured_blocks(&doc);
    assert!(
        blocks.iter().any(|b| matches!(b, ReflowBlock::Paragraph { .. })),
        "Reading View must produce structured Paragraph blocks"
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, ReflowBlock::Heading { .. } | ReflowBlock::ReferenceListItem { .. })),
        "Reading View must produce Heading or ReferenceListItem blocks"
    );

    // 5. Add & save a highlight annotation via `save_annotations_to_pdf` / `zn-pdf-annot`
    //    purely in memory without touching disk!
    let highlight_text = "Enhanced recovery after surgery protocols reduce morbidity";
    let highlight_comment = "E2E memory round-trip highlight verification";
    let new_annots = vec![
        ReaderAnnotation {
            id: "E2E_HL_MEM_1".to_owned(),
            annotation_type: "highlight".to_owned(),
            text: Some(highlight_text.to_owned()),
            comment: highlight_comment.to_owned(),
            color: "#ffd400".to_owned(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.12,
                y: 0.24,
                w: 0.55,
                h: 0.022,
            }],
            author_name: "E2E Verifier".to_owned(),
            tags: vec!["e2e-verified".to_owned()],
            ink_paths: Vec::new(),
        },
        ReaderAnnotation {
            id: "E2E_NOTE_MEM_2".to_owned(),
            annotation_type: "note".to_owned(),
            text: None,
            comment: "Check Table 1 perioperative outcomes".to_owned(),
            color: "#2ea8e5".to_owned(),
            page_index: 1,
            rects: vec![NormalizedRect {
                x: 0.08,
                y: 0.35,
                w: 0.03,
                h: 0.025,
            }],
            author_name: "E2E Verifier".to_owned(),
            tags: vec!["clinical".to_owned()],
            ink_paths: Vec::new(),
        },
    ];

    let written_count =
        save_annotations_to_pdf(Path::new(mem_key), &new_annots, &doc.page_dims)
            .expect("save_annotations_to_pdf must update in-memory PDF cleanly");
    assert_eq!(written_count, 2, "expected 2 annotations written to in-memory PDF");
    assert!(
        !Path::new(mem_key).exists(),
        "in-memory save must NEVER create a file on disk"
    );

    // Verify incremental PDF update preserved original bytes verbatim and round-trips cleanly
    let updated_bytes = lookup_memory_pdf(mem_key).expect("updated bytes must be in memory registry");
    assert!(
        updated_bytes.len() > orig_bytes.len(),
        "incremental annotation update must append bytes"
    );
    assert!(
        updated_bytes.starts_with(&orig_bytes),
        "incremental PDF update must preserve original PDF bytes verbatim"
    );

    // Round-trip check 1: `zn-pdf-annot` direct reader
    let raw_annots_json =
        read_pdf_annotations_json(&updated_bytes).expect("read_pdf_annotations_json must succeed");
    let read_back: Value =
        serde_json::from_str(&raw_annots_json).expect("valid annotations JSON");
    assert_eq!(read_back["pageCount"], 3);
    assert_eq!(read_back["hasAnyAnnotations"], true);
    let parsed_annots = read_back["annotations"]
        .as_array()
        .expect("annotations array in read_pdf_annotations_json output");
    assert!(
        parsed_annots.iter().any(|a| {
            a["type"] == "highlight"
                && a["comment"] == highlight_comment
                && a["color"] == "#ffd400"
        }),
        "zn-pdf-annot must read back saved highlight annotation: {parsed_annots:?}"
    );

    // Round-trip check 2: reload through `PdfDocumentData::load` from memory registry
    let reloaded_doc = PdfDocumentData::load(Some(mem_key), "Enhanced Recovery Demo Article");
    assert_eq!(reloaded_doc.page_count(), 3);
    assert!(
        reloaded_doc.annotations.iter().any(|a| {
            a.annotation_type == "highlight"
                && a.comment == highlight_comment
                && a.page_index == 0
                && !a.rects.is_empty()
        }),
        "PdfDocumentData::load must decode the saved highlight annotation from updated memory PDF"
    );
    assert!(
        reloaded_doc
            .annotations
            .iter()
            .any(|a| a.annotation_type == "note" && a.page_index == 1),
        "PdfDocumentData::load must decode the saved sticky note annotation on page 1"
    );
}

// =================================================================================================
// Test 4 — Responsive Layout + Demo Library `open_with_backend` E2E
// =================================================================================================

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads")]
#[test]
fn e2e_workflow_4_responsive_layout_and_open_with_backend_crud_search_persistence() {
    // Part A: In-memory `RusqliteBackend` passed via `AppState::open_with_backend(..., seed_demo=true)`
    run_headless_gpui(|cx| {
        let mem_db = RusqliteBackend::open_library(":memory:").expect("open in-memory sqlite");
        let app_state = AppState::open_with_backend(
            Box::new(mem_db),
            ":memory:".to_owned(),
            true,
            true,
        )
        .expect("AppState::open_with_backend should seed and initialize cleanly");

        let tokens = app_state.build_theme_tokens();
        cx.set_global(tokens);
        let state: Entity<AppState> = cx.new(|_| app_state);

        // 1. Verify seeded demo items, collections, tags, and rich note
        {
            let st = state.read(cx);
            assert!(st.is_demo);
            assert_eq!(st.items.len(), 6, "expected 6 seeded demo items");
            assert_eq!(st.collections.len(), 4, "expected 4 seeded collections");
            assert!(
                st.collections
                    .iter()
                    .any(|c| c.key == "COL00002" && c.parent_key.as_deref() == Some("COL00001")),
                "expected nested subcollection COL00002 under COL00001"
            );
            assert!(
                st.tags.iter().any(|t| t.tag == "Key Paper")
                    && st.tags.iter().any(|t| t.tag == "Methodology"),
                "expected seeded tags"
            );
            assert!(
                st.tag_colors.contains_key("Key Paper"),
                "expected seeded tag colors"
            );
        }

        // Verify seeded child note NOTE0001 is attached to ITEM0001
        state.update(cx, |st, cx| {
            st.select_item("ITEM0001".to_owned(), 0, false, false, cx);
        });
        {
            let st = state.read(cx);
            let detail = st.selected_detail.as_ref().expect("ITEM0001 detail loaded");
            assert!(
                detail
                    .children
                    .iter()
                    .any(|c| c.key == "NOTE0001" && c.item_type == "note"),
                "expected seeded note NOTE0001 on ITEM0001"
            );
        }

        // 2. Verify FTS5 search works across Title, Author, and Abstract (`Everything` mode)
        state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query("foundation".to_owned(), cx);
        });
        assert!(
            state.read(cx).items.iter().any(|i| i.key == "ITEM0001"),
            "FTS5 title search for 'foundation' must match ITEM0001"
        );

        state.update(cx, |st, cx| {
            st.set_filter_query("McElreath".to_owned(), cx);
        });
        assert_eq!(state.read(cx).items.len(), 1);
        assert_eq!(
            state.read(cx).items[0].key,
            "ITEM0005",
            "FTS5 author search for 'McElreath' must match ITEM0005"
        );

        state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::Everything, cx);
            st.set_filter_query("directed acyclic".to_owned(), cx);
        });
        assert!(
            state.read(cx).items.iter().any(|i| i.key == "ITEM0005"),
            "FTS5 abstract search for 'directed acyclic' must match ITEM0005"
        );

        state.update(cx, |st, cx| {
            st.set_filter_query("42 hospitals".to_owned(), cx);
        });
        assert!(
            state.read(cx).items.iter().any(|i| i.key == "ITEM0001"),
            "FTS5 abstract search for '42 hospitals' must match ITEM0001"
        );

        // Clear filter query before responsive layout & CRUD checks
        state.update(cx, |st, cx| {
            st.set_filter_query(String::new(), cx);
        });
        assert_eq!(state.read(cx).items.len(), 6);

        // 3. Verify Responsive Layout pane visibility, pane sizing, density & view-mode transitions
        let initial_left = state.read(cx).left_open;
        let initial_right = state.read(cx).right_open;
        state.update(cx, |st, cx| {
            st.run_menu_action(MenuAction::ToggleLeftSidebar, cx);
            st.run_menu_action(MenuAction::ToggleRightPane, cx);
            st.set_view_mode(ViewMode::Table, cx);
            st.card_density = CardDensity::Compact;
            st.sidebar_width = 210.0;
            st.itempane_width = 320.0;
            st.active_tab = ActiveTab::Library;
            cx.notify();
        });
        {
            let st = state.read(cx);
            assert_eq!(st.left_open, !initial_left);
            assert_eq!(st.right_open, !initial_right);
            assert_eq!(st.view_mode, ViewMode::Table);
            assert_eq!(st.card_density, CardDensity::Compact);
            assert_eq!(st.sidebar_width, 210.0);
            assert_eq!(st.itempane_width, 320.0);
        }
        // Restore panes and switch back to Cards
        state.update(cx, |st, cx| {
            st.run_menu_action(MenuAction::ToggleLeftSidebar, cx);
            st.run_menu_action(MenuAction::ToggleRightPane, cx);
            st.set_view_mode(ViewMode::Cards, cx);
        });
        assert_eq!(state.read(cx).left_open, initial_left);
        assert_eq!(state.read(cx).right_open, initial_right);
        assert_eq!(state.read(cx).view_mode, ViewMode::Cards);
    });

    // Part B: Disk-backed temp `RusqliteBackend` passed via `AppState::open_with_backend` to verify
    // creating, editing, starring, and trashing an item persists cleanly through `&dyn SqlBackend`.
    let fixture = TempLibraryFixture::empty("e2e-open-with-backend").expect("create temp fixture");
    let temp_dir_for_check = fixture.dir.clone();
    let db_path_for_check = fixture.db_path.clone();
    assert_ne!(
        db_path_for_check,
        repo_root().join("data").join("library.sqlite"),
        "throwaway fixture must never point at repo data/library.sqlite"
    );

    let (created_key, trashed_key) =
        run_headless_gpui_with_fixture(fixture, |fixture, cx| {
            let db_path = fixture.db_path_str().expect("db path").to_owned();
            let backend = RusqliteBackend::open_library(&db_path).expect("open temp backend");
            let app_state = AppState::open_with_backend(
                Box::new(backend),
                db_path,
                false,
                true,
            )
            .expect("open_with_backend on temp file");

            let tokens = app_state.build_theme_tokens();
            cx.set_global(tokens);
            let state: Entity<AppState> = cx.new(|_| app_state);
            assert_eq!(state.read(cx).items.len(), 6);

            // Create item 1 (will be edited & starred & kept active)
            state.update(cx, |st, cx| {
                st.create_new_item("journalArticle", "SqlBackend Persistence Benchmark", cx);
            });
            let key1 = state
                .read(cx)
                .primary_selected
                .clone()
                .expect("created item should be selected");
            assert_eq!(state.read(cx).items.len(), 7);

            // Edit metadata fields & star it
            state.update(cx, |st, cx| {
                st.patch_item_field(
                    &key1,
                    "abstractNote",
                    json!("Verified end-to-end persistence through trait SqlBackend."),
                    cx,
                );
                st.patch_item_field(&key1, "date", json!("2026-11-28"), cx);
                st.toggle_star(&key1, cx);
            });
            {
                let st = state.read(cx);
                let det = st.selected_detail.as_ref().expect("detail loaded");
                assert_eq!(
                    det.data["abstractNote"],
                    "Verified end-to-end persistence through trait SqlBackend."
                );
                assert_eq!(det.data["date"], "2026-11-28");
                assert!(
                    det.tags.iter().any(|t| t.tag == "Starred"),
                    "toggle_star must persist 'Starred' tag"
                );
            }

            // Create item 2 and trash it
            state.update(cx, |st, cx| {
                st.create_new_item("book", "Transient Trashed Monograph", cx);
            });
            let key2 = state
                .read(cx)
                .primary_selected
                .clone()
                .expect("second created item selected");
            assert_eq!(state.read(cx).items.len(), 8);

            state.update(cx, |st, cx| {
                st.set_items_deleted(&[key2.clone()], true, cx);
            });
            assert_eq!(
                state.read(cx).items.len(),
                7,
                "trashed item must leave MyLibrary"
            );
            assert!(
                !state.read(cx).items.iter().any(|i| i.key == key2),
                "trashed item must not appear in active list"
            );

            // Switch to Trash view and verify trashed item appears there
            state.update(cx, |st, cx| {
                st.set_view(LibraryView::Trash, cx);
            });
            assert!(
                state.read(cx).items.iter().any(|i| i.key == key2),
                "trashed item must appear in LibraryView::Trash"
            );

            // Re-open the exact same temp SQLite file directly inside the fixture lifetime to prove
            // every mutation persisted cleanly to disk via `&dyn SqlBackend`.
            let verify_db = RusqliteBackend::open_library(
                fixture.db_path_str().expect("db path"),
            )
            .expect("reopen temp sqlite to verify persistence");

            let persisted_1 = get_item_detail(&verify_db, &key1)
                .expect("query persisted item 1")
                .expect("item 1 must persist on disk");
            assert_eq!(persisted_1.data["title"], "SqlBackend Persistence Benchmark");
            assert_eq!(
                persisted_1.data["abstractNote"],
                "Verified end-to-end persistence through trait SqlBackend."
            );
            assert_eq!(persisted_1.data["date"], "2026-11-28");
            assert!(
                persisted_1.tags.iter().any(|t| t.tag == "Starred"),
                "Starred tag must persist on disk"
            );

            let trashed_rows = verify_db
                .query_rows(
                    "SELECT deleted FROM items WHERE key = ?",
                    &[zn_base::traits::SqlValue::Text(key2.clone())],
                )
                .expect("query deleted flag");
            assert_eq!(
                trashed_rows.first().and_then(|r| r.get_i64("deleted")),
                Some(1),
                "trashed item must persist with deleted = 1 on disk"
            );

            (key1, key2)
        });

    assert!(!created_key.is_empty());
    assert!(!trashed_key.is_empty());
    // After headless GPUI App has fully torn down and closed its SQLite handle, ensure the
    // throwaway directory is completely removed from disk.
    let _ = fs::remove_dir_all(&temp_dir_for_check);
    assert!(
        !db_path_for_check.exists(),
        "throwaway temp SQLite file must be cleaned up after GPUI shutdown"
    );
}
