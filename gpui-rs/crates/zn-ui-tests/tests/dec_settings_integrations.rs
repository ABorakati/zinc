//! Headless GPUI UI-harness tests for the Dec 5–9 Settings & Integrations features:
//!
//! 1. Settings > Plugins: WASM web-extractors (`plugin-extractor` world) & optional user-synced
//!    Zotero site translators panel, `WebExtractorsStatus`, and `prefer_site_translators`
//!    persistence across restarts.
//! 2. Settings > Integrations: Word add-in & Zinc Browser Connector cards kept separate from the
//!    official Zotero Connector card, startup reminder (`ConnectorSetupNotice` + "Never ask again"
//!    / `prompt_missing_connectors`), and MCP server (HTTP + stdio) setup cards.
//! 3. Settings > Updates (channel, automatic checks/downloads, opt-in updater configuration, and
//!    manifest/version helpers) & Settings > About (Zinc Apache-2.0 metadata, bundled
//!    components, and virtualised open-source Rust libraries list).
//!
//! Every test runs 100% offline against an isolated throwaway [`TempLibraryFixture`] and
//! [`EnvIsolationGuard`] — never touching `data/library.sqlite` or the user's real config folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::{Value, json};
use zn_gpui_app::ZincApp;
use zn_engine_ctl::integrations::{
    ChromeIntegrationStatus,
    ConnectorSetupNotice,
    IntegrationsStatus,
    WordIntegrationStatus,
    detect_missing_connectors,
};
use zn_engine_ctl::{DEFAULT_CONNECTOR_PORT, DEFAULT_WORD_PROCESSOR_PORT};
use zn_engine_ctl::zotero_compat::{ZoteroPortState, load_zotero_compat_settings};
use zn_ui_settings::SettingsView;
use zn_ui_state::{ActiveTab, AppState, ToolAgreement, ToolAudience, WebExtractorsStatus};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::ThemeMode;
use zn_updater::updater::{UpdateManifest, display_version, is_newer, validate_manifest_shape};

struct SettingsRig<'a> {
    cx: &'a mut VisualTestContext,
    settings: Entity<SettingsView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_settings_rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    section: &str,
    before_open: impl FnOnce(&TempLibraryFixture),
) -> SettingsRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    before_open(&fixture);
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    let rig = SettingsRig {
        cx: vcx,
        settings,
        state,
        fixture,
        _env: env,
    };
    let sec = section.to_owned();
    rig.state
        .update(rig.cx, |s, cx| s.open_settings(Some(sec.as_str()), cx));
    rig
}

impl SettingsRig<'_> {
    fn draw(&mut self) {
        self.draw_at(1280.0, 800.0);
    }

    fn draw_at(&mut self, width: f32, height: f32) {
        self.cx.run_until_parked();
        let settings = self.settings.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(width), px(height)),
            move |_, _| settings.into_element(),
        );
        self.cx.run_until_parked();
    }

    fn switch_section(&mut self, section: &str) {
        let sec = section.to_owned();
        self.state
            .update(self.cx, |s, cx| s.open_settings(Some(sec.as_str()), cx));
        self.draw();
    }

    fn set_query(&mut self, query: &str) {
        let q = query.to_owned();
        self.state.update(self.cx, |s, cx| {
            s.settings_query = q;
            cx.notify();
        });
        self.draw();
    }

    fn set_theme(&mut self, mode: ThemeMode) {
        self.state.update(self.cx, |s, cx| {
            s.theme_mode = mode;
            s.apply_theme(cx);
        });
        self.draw();
    }

    fn web_extractors_status(&self) -> WebExtractorsStatus {
        self.cx.read(|cx| self.state.read(cx).web_extractors_status())
    }
}

fn write_web_extractor_package(
    dir: &Path,
    id: &str,
    name: &str,
    label: &str,
    url_patterns: &[&str],
    priority: u16,
) {
    fs::create_dir_all(dir).expect("create plugin package dir");
    let manifest = json!({
        "manifest_version": 1,
        "id": id,
        "name": name,
        "version": "1.0.0",
        "description": format!("Sandboxed web extractor for {label}"),
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "plugin.wasm", "world": "plugin-extractor", "language": "rust" },
        "activation_events": ["onWebExtract"],
        "web_extractor": {
            "label": label,
            "url_patterns": url_patterns,
            "priority": priority
        }
    });
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest.json");
    // Minimal valid WASM binary header so manifest validation passes offline.
    fs::write(dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("write plugin.wasm");
}

fn seed_user_translators(appdata_dir: &Path) {
    let dir = appdata_dir.join("translators");
    fs::create_dir_all(&dir).expect("create user translators dir");

    let web_translator = r#"{
	"translatorID": "11111111-1111-4111-8111-111111111111",
	"label": "Sample Scholarly Site",
	"creator": "Zinc Test",
	"target": "^https?://example\\.org/articles/",
	"minVersion": "5.0",
	"maxVersion": "",
	"priority": 100,
	"inRepository": true,
	"translatorType": 4,
	"browserSupport": "gcsibv",
	"lastUpdated": "2026-12-09 00:00:00"
}

function detectWeb(doc, url) { return "journalArticle"; }
function doWeb(doc, url) {}
"#;
    let import_translator = r#"{
	"translatorID": "22222222-2222-4222-8222-222222222222",
	"label": "Sample BibTeX Import",
	"creator": "Zinc Test",
	"target": "bib",
	"minVersion": "5.0",
	"maxVersion": "",
	"priority": 100,
	"inRepository": true,
	"translatorType": 1,
	"lastUpdated": "2026-12-09 00:00:00"
}

function detectImport() { return false; }
function doImport() {}
"#;
    fs::write(dir.join("SampleScholarly.js"), web_translator).expect("write web translator");
    fs::write(dir.join("SampleImport.js"), import_translator).expect("write import translator");

    let source_info = json!({
        "source": "https://api.github.com/repos/zotero/translators/tarball/master",
        "commit": "9d04f4b123456789",
        "fetchedAt": "2026-12-09T02:10:00Z",
        "count": 2
    });
    fs::write(
        dir.join(".source.json"),
        serde_json::to_string_pretty(&source_info).expect("serialize source info"),
    )
    .expect("write .source.json");
}

// =================================================================================================
// 1. Settings > Plugins: WASM web-extractors & optional Zotero site translators panel
// =================================================================================================

#[gpui::test]
fn plugins_section_renders_wasm_web_extractors_and_synced_translators(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "dec-plugins-extractors", "plugins", |fixture| {
        seed_user_translators(&fixture.appdata_dir);
    });

    // Wait briefly for TranslatorCatalog::discover_background() to finish indexing the seeded dir.
    let mut synced_status = rig.web_extractors_status();
    for _ in 0..400 {
        if synced_status.is_user_synced_dir && synced_status.translator_count >= 2 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
        synced_status = rig.web_extractors_status();
    }
    assert!(
        synced_status.is_user_synced_dir,
        "expected user-synced translators dir to be discovered: {synced_status:?}"
    );
    assert_eq!(synced_status.translator_count, 2);
    assert_eq!(synced_status.web_translator_count, 1);
    assert_eq!(
        synced_status.translator_commit.as_deref(),
        Some("9d04f4b123456789")
    );
    assert_eq!(
        synced_status.translator_fetched_at.as_deref(),
        Some("2026-12-09T02:10:00Z")
    );
    assert!(synced_status.translator_dir.is_some());
    assert!(synced_status.default_translators_dir.is_some());
    assert!(!synced_status.sync_busy);
    assert!(synced_status.last_sync_error.is_none());
    assert!(!synced_status.prefer_site_translators);

    // Render empty WASM extractors state alongside populated user-synced Zotero translators.
    rig.draw();

    // Install two WASM web-extractor plugins with different priorities and URL rule counts.
    let yt_dir = rig.fixture.dir.join("pkg-youtube-extractor");
    write_web_extractor_package(
        &yt_dir,
        "youtube-extractor@zinc.test",
        "YouTube Extractor",
        "YouTube Extractor",
        &[
            r"^https://(www\.)?youtube\.com/watch",
            r"^https://youtu\.be/",
        ],
        50,
    );
    let opac_dir = rig.fixture.dir.join("pkg-opac-extractor");
    write_web_extractor_package(
        &opac_dir,
        "opac-extractor@zinc.test",
        "Library OPAC",
        "Library OPAC",
        &[],
        90,
    );

    rig.state.update(rig.cx, |st, cx| {
        st.install_plugin_from_path(&opac_dir, cx)
            .expect("install opac extractor");
        st.install_plugin_from_path(&yt_dir, cx)
            .expect("install youtube extractor");
    });

    let populated = rig.web_extractors_status();
    assert_eq!(
        populated.wasm_extractors.len(),
        2,
        "both enabled web-extractor plugins should register: {:?}",
        populated.wasm_extractors
    );
    assert_eq!(
        populated.wasm_extractors[0].plugin_id,
        "youtube-extractor@zinc.test",
        "lower priority number runs first"
    );
    assert_eq!(populated.wasm_extractors[0].label, "YouTube Extractor");
    assert_eq!(populated.wasm_extractors[0].default_priority, 50);
    assert_eq!(populated.wasm_extractors[0].url_patterns.len(), 2);
    assert!(populated.wasm_extractors[0].matches_url("https://www.youtube.com/watch?v=abc123"));
    assert!(!populated.wasm_extractors[0].matches_url("https://example.org/paper"));

    assert_eq!(
        populated.wasm_extractors[1].plugin_id,
        "opac-extractor@zinc.test"
    );
    assert_eq!(populated.wasm_extractors[1].default_priority, 90);
    assert!(populated.wasm_extractors[1].url_patterns.is_empty());
    assert!(populated.wasm_extractors[1].matches_url("https://any.example.edu/catalog"));

    // Render populated Plugins section at desktop and narrow viewports.
    rig.draw();
    rig.draw_at(620.0, 800.0);

    // Exercise translator sync busy and error banner branches cleanly.
    rig.state.update(rig.cx, |st, cx| {
        st.translator_sync_busy = true;
        cx.notify();
    });
    assert!(rig.web_extractors_status().sync_busy);
    rig.draw();

    rig.state.update(rig.cx, |st, cx| {
        st.translator_sync_busy = false;
        st.translator_sync_error = Some("offline in test harness".to_owned());
        cx.notify();
    });
    assert_eq!(
        rig.web_extractors_status().last_sync_error.as_deref(),
        Some("offline in test harness")
    );
    rig.draw();

    // Remove the user-synced translators folder and verify clean state & re-render.
    rig.state.update(rig.cx, |st, cx| {
        st.remove_optional_zotero_translators(cx);
    });
    assert!(
        !rig.fixture.appdata_dir.join("translators").exists(),
        "user translators directory should be removed"
    );
    assert!(rig.web_extractors_status().last_sync_error.is_none());
    rig.draw();

    // Disabling an extractor removes it from WebExtractorsStatus; uninstalling cleans up.
    rig.state.update(rig.cx, |st, cx| {
        st.toggle_plugin_enabled("youtube-extractor@zinc.test", cx);
    });
    let after_disable = rig.web_extractors_status();
    assert_eq!(after_disable.wasm_extractors.len(), 1);
    assert_eq!(
        after_disable.wasm_extractors[0].plugin_id,
        "opac-extractor@zinc.test"
    );
    rig.draw();

    rig.state.update(rig.cx, |st, cx| {
        st.uninstall_plugin("youtube-extractor@zinc.test", cx)
            .expect("uninstall youtube extractor");
        st.uninstall_plugin("opac-extractor@zinc.test", cx)
            .expect("uninstall opac extractor");
    });
    assert!(rig.web_extractors_status().wasm_extractors.is_empty());
    rig.draw();
}

#[gpui::test]
fn plugins_prefer_site_translators_toggle_persists_across_restart(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "dec-prefer-translators", "plugins", |_| {});
    assert!(!rig.cx.read(|cx| rig.state.read(cx).prefer_site_translators));
    assert!(!rig.web_extractors_status().prefer_site_translators);
    rig.draw();

    // Toggle on and verify live AppState + WebExtractorsStatus + SettingsView re-render.
    rig.state.update(rig.cx, |st, cx| {
        st.set_prefer_site_translators(true, cx);
    });
    assert!(rig.cx.read(|cx| rig.state.read(cx).prefer_site_translators));
    assert!(rig.web_extractors_status().prefer_site_translators);
    rig.draw();

    // Re-setting the same value is a clean no-op.
    rig.state.update(rig.cx, |st, cx| {
        st.set_prefer_site_translators(true, cx);
    });
    assert!(rig.web_extractors_status().prefer_site_translators);

    // Reopen a fresh AppState against the same isolated fixture and verify persistence.
    let db_path = rig.fixture.db_path_str().unwrap().to_owned();
    let reopened = AppState::open(Some(db_path.clone()), false).expect("reopen library");
    assert!(
        reopened.prefer_site_translators,
        "prefer_site_translators=true must survive a restart"
    );
    assert!(reopened.web_extractors_status().prefer_site_translators);
    drop(reopened);

    // Toggle back off, re-render, and verify false persists too.
    rig.state.update(rig.cx, |st, cx| {
        st.set_prefer_site_translators(false, cx);
    });
    assert!(!rig.web_extractors_status().prefer_site_translators);
    rig.draw();

    let reopened_off = AppState::open(Some(db_path), false).expect("reopen library off");
    assert!(
        !reopened_off.prefer_site_translators,
        "prefer_site_translators=false must survive a restart"
    );
}

// =================================================================================================
// 2. Settings > Integrations: Word/Browser install buttons, startup reminder & MCP setup cards
// =================================================================================================

#[gpui::test]
fn integrations_section_renders_connector_states_and_mcp_cards_without_panics(
    cx: &mut TestAppContext,
) {
    let mut rig = open_settings_rig(cx, "dec-integrations-states", "integrations", |_| {});

    // 1. Initial unloaded state ("Checking…") renders cleanly.
    rig.state.update(rig.cx, |st, cx| {
        st.integrations_loaded = false;
        st.integrations_busy = None;
        cx.notify();
    });
    rig.draw();

    // 2. Neither Zinc Word add-in nor Zinc Browser Connector installed, installers available,
    //    local ports active on :23119 / :23116 and MCP running.
    rig.state.update(rig.cx, |st, cx| {
        st.integrations_loaded = true;
        st.integrations_busy = None;
        st.integrations_status = IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: false,
                available: true,
                word_running: false,
                problem: None,
            },
            chrome: ChromeIntegrationStatus {
                host_installed: false,
                available: true,
                extension_dir: "/tmp/zinc-extension".to_owned(),
                problem: None,
                chrome_found: true,
                edge_found: false,
                chrome_host: false,
                edge_host: false,
            },
        };
        st.service_status.connector_running = true;
        st.service_status.connector_port = DEFAULT_CONNECTOR_PORT;
        st.service_status.zotero_port_state = ZoteroPortState::Active;
        st.service_status.word_processor_running = true;
        st.service_status.word_processor_port = DEFAULT_WORD_PROCESSOR_PORT;
        st.service_status.word_processor_port_state = ZoteroPortState::Active;
        st.service_status.mcp_enabled = true;
        cx.notify();
    });
    rig.draw();

    // 3. Both installed with Word running (exercises Reinstall/Uninstall + close-Word copy).
    rig.state.update(rig.cx, |st, cx| {
        st.integrations_status.word.installed = true;
        st.integrations_status.word.word_running = true;
        st.integrations_status.chrome.host_installed = true;
        st.integrations_status.chrome.chrome_host = true;
        st.integrations_status.chrome.edge_found = true;
        st.integrations_status.chrome.edge_host = true;
        cx.notify();
    });
    rig.draw();

    // 4. Missing installers with diagnostic problems, busy Zotero ports, and MCP offline.
    rig.state.update(rig.cx, |st, cx| {
        st.integrations_status = IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: false,
                available: false,
                word_running: true,
                problem: Some("Word add-in DLL is not staged in this build.".to_owned()),
            },
            chrome: ChromeIntegrationStatus {
                host_installed: false,
                available: false,
                extension_dir: String::new(),
                problem: Some("Native messaging host installer was not found.".to_owned()),
                chrome_found: false,
                edge_found: false,
                chrome_host: false,
                edge_host: false,
            },
        };
        st.service_status.connector_running = true;
        st.service_status.connector_port = 49_152;
        st.service_status.zotero_port_state = ZoteroPortState::BusyByOther;
        st.service_status.word_processor_running = false;
        st.service_status.word_processor_port_state = ZoteroPortState::BusyByOther;
        st.service_status.mcp_enabled = false;
        cx.notify();
    });
    rig.draw();

    // 5. In-flight install/uninstall busy indicators for Word and Browser connector, dark mode.
    rig.set_theme(ThemeMode::Dark);
    for target in ["word", "chrome"] {
        rig.state.update(rig.cx, |st, cx| {
            st.integrations_busy = Some(target.to_owned());
            cx.notify();
        });
        rig.draw();
    }

    // 6. Unsupported status & narrow viewport layout.
    rig.state.update(rig.cx, |st, cx| {
        st.integrations_busy = None;
        st.integrations_status.unsupported = Some(true);
        st.service_status.connector_running = false;
        st.service_status.zotero_port_state = ZoteroPortState::Disabled;
        st.service_status.word_processor_port_state = ZoteroPortState::Disabled;
        cx.notify();
    });
    rig.draw_at(620.0, 800.0);

    // 7. Cross-section search matches Integrations cards (MCP, Zotero Connector, Word).
    for query in ["mcp", "claude desktop", "zotero connector", "word add-in"] {
        rig.set_query(query);
    }
    rig.set_query("");
}

#[gpui::test]
fn connector_setup_notice_detection_overlay_rendering_and_dismiss_transitions(
    cx: &mut TestAppContext,
) {
    // Pure detection matrix across Windows and non-Windows hosts.
    let missing_both = IntegrationsStatus {
        unsupported: None,
        word: WordIntegrationStatus {
            installed: false,
            available: true,
            word_running: false,
            problem: None,
        },
        chrome: ChromeIntegrationStatus {
            host_installed: false,
            available: true,
            extension_dir: String::new(),
            problem: None,
            chrome_found: true,
            edge_found: false,
            chrome_host: false,
            edge_host: false,
        },
    };
    let win_both = detect_missing_connectors(&missing_both, true).expect("windows missing both");
    assert!(win_both.word_missing && win_both.browser_missing);
    assert!(win_both.word_available && win_both.browser_available);
    assert_eq!(
        win_both.title(),
        "Zinc Word add-in & Zinc Browser Connector not installed"
    );
    assert!(win_both.description().contains("Microsoft Word add-in"));

    let linux_browser_only =
        detect_missing_connectors(&missing_both, false).expect("non-windows missing browser");
    assert!(!linux_browser_only.word_missing);
    assert!(!linux_browser_only.word_available);
    assert!(linux_browser_only.browser_missing && linux_browser_only.browser_available);
    assert_eq!(
        linux_browser_only.title(),
        "Zinc Browser Connector not installed"
    );

    let mut word_only_missing = missing_both.clone();
    word_only_missing.chrome.host_installed = true;
    let win_word =
        detect_missing_connectors(&word_only_missing, true).expect("windows missing word");
    assert!(win_word.word_missing && !win_word.browser_missing);
    assert_eq!(win_word.title(), "Zinc Microsoft Word add-in not installed");
    assert!(
        detect_missing_connectors(&word_only_missing, false).is_none(),
        "Linux/macOS must not prompt when browser host is installed (no Word COM add-in)"
    );

    let mut all_installed = word_only_missing;
    all_installed.word.installed = true;
    assert!(detect_missing_connectors(&all_installed, true).is_none());

    let mut unsupported = missing_both;
    unsupported.unsupported = Some(true);
    assert!(detect_missing_connectors(&unsupported, true).is_none());

    // Mount full ZincApp (which hosts both SettingsView and OverlayHostView for the banner).
    let fixture = TempLibraryFixture::empty("dec-connector-notice").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.suppress_startup_connector_prompt();
    app_state.integrations_loaded = true;
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));

    let draw_app = |vcx: &mut VisualTestContext, app: &Entity<ZincApp>| {
        vcx.run_until_parked();
        let app_clone = app.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(1280.), px(800.)),
            move |_, _| app_clone.into_element(),
        );
        vcx.run_until_parked();
    };

    // Open Integrations settings and show the startup reminder banner simultaneously.
    state.update(vcx, |s, cx| {
        s.open_settings(Some("integrations"), cx);
        s.connector_setup_notice = Some(ConnectorSetupNotice {
            word_missing: true,
            browser_missing: true,
            word_available: true,
            browser_available: true,
        });
        cx.notify();
    });
    assert!(vcx.read(|cx| state.read(cx).zotero_compat_settings().prompt_missing_connectors));
    draw_app(vcx, &app);

    // Render busy states inside the startup notice banner too.
    for target in ["word", "chrome"] {
        state.update(vcx, |s, cx| {
            s.integrations_busy = Some(target.to_owned());
            cx.notify();
        });
        draw_app(vcx, &app);
    }
    state.update(vcx, |s, cx| {
        s.integrations_busy = None;
        cx.notify();
    });

    // Session-only dismiss hides the banner without disabling future startup reminders.
    state.update(vcx, |s, cx| s.dismiss_connector_setup_notice(false, cx));
    assert!(vcx.read(|cx| state.read(cx).connector_setup_notice.is_none()));
    assert!(vcx.read(|cx| state.read(cx).zotero_compat_settings().prompt_missing_connectors));
    draw_app(vcx, &app);

    // "Never ask again" dismisses the banner AND persists prompt_missing_connectors = false.
    state.update(vcx, |s, cx| {
        s.connector_setup_notice = Some(ConnectorSetupNotice {
            word_missing: false,
            browser_missing: true,
            word_available: false,
            browser_available: true,
        });
        s.dismiss_connector_setup_notice(true, cx);
    });
    assert!(vcx.read(|cx| state.read(cx).connector_setup_notice.is_none()));
    assert!(!vcx.read(|cx| state.read(cx).zotero_compat_settings().prompt_missing_connectors));
    assert!(
        !load_zotero_compat_settings().prompt_missing_connectors,
        "Never ask again must persist to zotero-compat.json"
    );
    draw_app(vcx, &app);

    // Re-enabling from Settings > Integrations restores the startup prompt setting.
    state.update(vcx, |s, cx| s.set_prompt_missing_connectors(true, cx));
    assert!(vcx.read(|cx| state.read(cx).zotero_compat_settings().prompt_missing_connectors));
    assert!(load_zotero_compat_settings().prompt_missing_connectors);

    // Turning prompt_missing_connectors off while a banner is visible clears the banner immediately.
    state.update(vcx, |s, cx| {
        s.connector_setup_notice = Some(ConnectorSetupNotice {
            word_missing: true,
            browser_missing: false,
            word_available: false,
            browser_available: false,
        });
        s.set_prompt_missing_connectors(false, cx);
    });
    assert!(vcx.read(|cx| state.read(cx).connector_setup_notice.is_none()));
    draw_app(vcx, &app);
}

// =================================================================================================
// 3. Settings > Updates & Settings > About
// =================================================================================================

#[gpui::test]
fn updates_and_about_sections_switch_render_and_search_cleanly(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "dec-updates-about", "updates", |_| {});
    assert_eq!(
        rig.cx.read(|cx| rig.state.read(cx).active_tab.clone()),
        ActiveTab::Settings
    );
    assert_eq!(
        rig.cx.read(|cx| rig.state.read(cx).settings_section.clone()),
        "updates"
    );

    // Start the auto-update scheduler (must compile and run cleanly regardless of velopack feature).
    let settings = rig.settings.clone();
    rig.cx
        .update(|_, cx| settings.update(cx, |view, cx| view.start_auto_update_checks(cx)));

    // Render Updates at desktop & narrow viewports in Light and Dark themes.
    rig.draw();
    rig.draw_at(620.0, 800.0);
    rig.set_theme(ThemeMode::Dark);
    rig.set_theme(ThemeMode::Light);

    // Verify updater version formatting and manifest shape checks used by the Updates view.
    assert_eq!(
        display_version("0.3.2+1a2b3c4d-20261209"),
        "0.3.2 (2026-12-09)"
    );
    assert!(is_newer("0.3.2", "0.3.1"));
    assert!(!is_newer("0.3.1", "0.3.2"));
    let manifest = UpdateManifest {
        version: "0.3.2+1a2b3c4d-20261209".to_owned(),
        released_at: "2026-12-09T12:00:00Z".to_owned(),
        notes: "Download progress bar and Velopack opt-in updater.".to_owned(),
        url: "https://releases.zinc.example/zinc-0.3.2.exe".to_owned(),
        sha256: "a".repeat(64),
        size: 42_000_000,
        min_version: Some("0.2.0".to_owned()),
        platform: Some("win-x64".to_owned()),
        signature: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==".to_owned(),
    };
    let validated = validate_manifest_shape(&manifest).expect("valid update manifest shape");
    assert_eq!(validated.size, 42_000_000);

    // Switch to About (and its section aliases) and render the virtualised Rust crates list.
    for alias in ["about", "licences", "licenses", "credits"] {
        rig.switch_section(alias);
    }
    rig.draw_at(620.0, 800.0);
    rig.set_theme(ThemeMode::Dark);

    // Cross-section Settings search queries for Updates and About rows.
    for query in [
        "automatic downloads",
        "update channel",
        "mit",
        "apache",
        "open-source rust libraries",
        "bundled",
    ] {
        rig.set_query(query);
    }
    rig.set_query("");

    // Round-trip switching across all four Dec 5–9 sections.
    for sec in ["plugins", "ai", "integrations", "updates", "about"] {
        rig.switch_section(sec);
    }
}

#[gpui::test]
fn the_pages_that_ai_settings_left_link_to_the_ai_page(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "ai-page-links", "general", |_| {});
    for page in ["general", "integrations", "plugins"] {
        rig.switch_section(page);
        for moved in ["settings-search-by-meaning", "settings-ai-chat-enabled"] {
            assert!(rig.cx.debug_bounds(moved).is_none(), "{moved} on {page}");
        }
        let link = rig
            .cx
            .debug_bounds("settings-open-ai-page")
            .unwrap_or_else(|| panic!("no link on {page}"));
        rig.cx.simulate_click(link.center(), gpui::Modifiers::default());
        rig.draw();
        assert_eq!(rig.cx.read(|cx| rig.state.read(cx).settings_section.clone()), "ai");
        for moved in ["settings-search-by-meaning", "settings-ai-chat-enabled"] {
            assert!(rig.cx.debug_bounds(moved).is_some(), "{moved} is missing");
        }
        assert!(rig.cx.debug_bounds("settings-open-ai-page").is_none());
    }

    // The switches work on their new page, also in a narrow window.
    rig.cx.simulate_resize(size(px(480.), px(2400.)));
    for (switch, on) in [("settings-semantic-enabled", false), ("settings-ai-chat-enabled", true)] {
        rig.cx.run_until_parked();
        let bounds = rig.cx.debug_bounds(switch).expect(switch);
        assert!(bounds.right() <= px(480.0), "{switch} is cut off: {bounds:?}");
        rig.cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        rig.cx.run_until_parked();
        let now = rig.cx.read(|cx| {
            let st = rig.state.read(cx);
            match switch {
                "settings-semantic-enabled" => st.semantic.enabled,
                _ => st.ai_chat.enabled,
            }
        });
        assert_eq!(now, on, "{switch}");
    }
}

#[gpui::test]
fn each_plugin_has_a_switch_for_the_chat_and_one_for_other_apps(cx: &mut TestAppContext) {
    const ID: &str = "counter@zinc.test";
    let mut rig = open_settings_rig(cx, "ai-plugin-tools", "ai", |_| {});
    let package = rig.fixture.dir.join("counter");
    fs::create_dir_all(&package).expect("folder");
    let write = |version: &str, tools: serde_json::Value| {
        let manifest = json!({
            "manifest_version": 1, "id": ID, "name": "Counter", "version": version,
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-mcp" },
            "permissions": { "capabilities": ["mcp.expose"] },
            "mcp": { "tools": tools }
        });
        fs::write(package.join("manifest.json"), manifest.to_string()).expect("manifest");
    };
    write("0.1.0", json!([{ "name": "count", "description": "Counts." }]));
    fs::write(package.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("module");
    rig.state.update(rig.cx, |st, cx| {
        st.approve_plugin_install(&package, &["mcp.expose".into()], cx)
            .expect("install");
    });
    let chat: &'static str = "settings-plugin-tools-chat-counter@zinc.test";
    let apps: &'static str = "settings-plugin-tools-apps-counter@zinc.test";
    rig.cx.simulate_resize(size(px(480.), px(2400.)));
    for _ in 0..200 {
        rig.cx.run_until_parked();
        if rig.cx.debug_bounds(chat).is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let offered = |rig: &mut SettingsRig| {
        rig.cx.read(|cx| {
            let state = rig.state.read(cx);
            let shown = state.plugins.plugins.iter().find(|p| p.id == ID).expect("plugin");
            let host = state.plugin_host().lock().expect("host");
            let saved = [ToolAudience::Chat, ToolAudience::OtherApps].map(|to| host.offers_tools(ID, to));
            assert_eq!([shown.tools_in_chat, shown.tools_for_apps], saved);
            saved
        })
    };
    assert_eq!(offered(&mut rig), [false, false], "off at first");
    for (switch, now) in [(chat, [true, false]), (apps, [true, true]), (chat, [false, true])] {
        let bounds = rig.cx.debug_bounds(switch).expect(switch);
        assert!(bounds.right() <= px(480.0), "{switch} is cut off: {bounds:?}");
        rig.cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        rig.cx.run_until_parked();
        assert_eq!(offered(&mut rig), now, "{switch}");
    }

    // An update brings a tool and changes one: other apps get neither until the user agrees.
    let more: &'static str = "settings-plugin-tools-more-counter@zinc.test";
    assert!(rig.cx.debug_bounds(more).is_none());
    write("0.2.0", json!([
        { "name": "count", "description": "Counts and sends." },
        { "name": "send", "description": "Sends." }
    ]));
    rig.state.update(rig.cx, |st, cx| {
        st.approve_plugin_install(&package, &["mcp.expose".into()], cx)
            .expect("update");
    });
    for _ in 0..200 {
        rig.cx.run_until_parked();
        if rig.cx.debug_bounds(more).is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let agreements = |rig: &mut SettingsRig| {
        rig.cx.read(|cx| {
            let host = rig.state.read(cx).plugin_host().lock().expect("host");
            let tools = host.tools_to_offer(ID).into_iter();
            tools.map(|tool| tool.for_apps).collect::<Vec<_>>()
        })
    };
    assert_eq!(offered(&mut rig), [false, true]);
    assert_eq!(agreements(&mut rig), [ToolAgreement::Changed, ToolAgreement::New]);
    let bounds = rig.cx.debug_bounds(more).expect(more);
    assert!(bounds.right() <= px(480.0), "cut off: {bounds:?}");
    rig.cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    rig.cx.run_until_parked();
    assert_eq!(agreements(&mut rig), [ToolAgreement::Agreed; 2]);
    assert!(rig.cx.debug_bounds(more).is_none());
}

#[gpui::test]
fn the_switch_for_other_ai_apps_is_saved_and_shows_their_setup_only_when_on(
    cx: &mut TestAppContext,
) {
    let mut rig = open_settings_rig(cx, "ai-other-apps", "ai", |_| {});
    for (width, on) in [(480., false), (1200., true)] {
        rig.cx.simulate_resize(size(px(width), px(2400.)));
        rig.cx.run_until_parked();
        assert_eq!(rig.cx.debug_bounds("settings-mcp-setup").is_some(), !on);
        let switch = rig.cx.debug_bounds("settings-other-ai-apps").expect("switch");
        assert!(switch.right() <= px(width), "cut off: {switch:?}");
        rig.cx.simulate_click(switch.center(), gpui::Modifiers::default());
        rig.draw();
        assert_eq!(rig.cx.read(|cx| rig.state.read(cx).other_ai_apps), on);
        assert_eq!(zn_engine_ctl::ai_apps::allowed(), on, "saved");
        assert_eq!(rig.cx.debug_bounds("settings-mcp-setup").is_some(), on);
    }

    // Another window of Zinc changed it: opening the page again shows that.
    zn_engine_ctl::ai_apps::set_allowed(false).unwrap();
    rig.state.update(rig.cx, |st, cx| st.open_settings(Some("ai"), cx));
    rig.draw();
    assert!(rig.cx.debug_bounds("settings-mcp-setup").is_none());
}

#[gpui::test]
fn updates_section_loads_channel_and_auto_download_extra_settings(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "dec-updates-extra-ini", "updates", |fixture| {
        fs::write(
            fixture.appdata_dir.join("settings-extra.ini"),
            "sync_conflict_policy=both\nupdate_channel=beta\nauto_update_check=false\nauto_update_download=true\n",
        )
        .expect("write settings-extra.ini");
    });
    rig.draw();
    rig.switch_section("about");
    rig.switch_section("updates");
}

#[test]
fn about_embedded_rust_crates_metadata_lists_mit_and_apache_licenses() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_json = manifest_dir
        .parent()
        .expect("crates dir")
        .parent()
        .expect("gpui-rs dir")
        .join("assets")
        .join("third-party")
        .join("rust-crates.json");
    let raw = fs::read_to_string(&crates_json)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", crates_json.display()));
    let entries: Vec<Value> = serde_json::from_str(&raw).expect("valid rust-crates.json array");

    assert!(
        entries.len() > 500,
        "expected > 500 third-party Rust crates for Settings > About, got {}",
        entries.len()
    );
    let mut has_mit_or_apache = false;
    let mut has_apache = false;
    for entry in &entries {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        let version = entry.get("version").and_then(Value::as_str).unwrap_or("");
        let license = entry.get("license").and_then(Value::as_str).unwrap_or("");
        assert!(!name.trim().is_empty(), "empty crate name in {entry}");
        assert!(!version.trim().is_empty(), "empty version for {name}");
        assert!(!license.trim().is_empty(), "empty license for {name}");
        if license.contains("MIT OR Apache-2.0") {
            has_mit_or_apache = true;
        }
        if license.contains("Apache-2.0") {
            has_apache = true;
        }
    }
    assert!(has_mit_or_apache, "expected MIT OR Apache-2.0 entries");
    assert!(has_apache, "expected Apache-2.0 entries");
}

#[gpui::test]
fn the_pointer_glow_is_off_until_chosen_and_is_kept(cx: &mut TestAppContext) {
    let rig = open_settings_rig(cx, "settings-pointer-glow", "appearance", |_| {});
    let glow = |cx: &gpui::App| cx.global::<zn_ui_theme::ThemeTokens>().glass.pointer_glow;
    assert!(!rig.cx.read(glow));
    rig.state.update(rig.cx, |s, cx| s.set_pointer_glow(true, cx));
    assert!(rig.cx.read(glow));

    let reopened = AppState::open(Some(rig.fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen");
    assert!(reopened.pointer_glow);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn the_touchpad_scrolling_speed_applies_at_once_and_is_kept(cx: &mut TestAppContext) {
    let mut rig = open_settings_rig(cx, "settings-touchpad-speed", "appearance", |_| {});
    rig.set_query("touchpad scrolling speed");
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).touchpad_scroll_scale), 4.0);
    let eight = rig
        .cx
        .debug_bounds("settings-touchpad-scroll-5")
        .expect("the choices are shown");
    rig.cx.simulate_click(eight.center(), gpui::Modifiers::default());
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).touchpad_scroll_scale), 8.0);

    let reopened = AppState::open(Some(rig.fixture.db_path_str().unwrap().to_owned()), false)
        .expect("reopen");
    assert_eq!(reopened.touchpad_scroll_scale, 8.0);
}

#[gpui::test]
fn the_app_that_opens_pdfs_is_chosen_and_kept(cx: &mut TestAppContext) {
    use zn_ui_state::PdfOpenWith::{App, System, Zinc};

    let mut rig = open_settings_rig(cx, "settings-open-with", "reader", |_| {});
    let choose = |rig: &mut SettingsRig, n: usize| {
        rig.set_query("open pdfs with");
        let choice = rig.cx.debug_bounds(["settings-reader-open-with-0", "settings-reader-open-with-1", "settings-reader-open-with-2"][n]);
        rig.cx.simulate_click(choice.expect("the choices are shown").center(), gpui::Modifiers::default());
        rig.cx.run_until_parked();
        rig.cx.read(|cx| rig.state.read(cx).pdf_open_with)
    };
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).pdf_open_with), Zinc);
    assert_eq!(choose(&mut rig, 1), System);
    // No app yet: Zinc asks for one, and nothing changes until there is an answer.
    assert_eq!(choose(&mut rig, 2), System);

    let program = std::env::current_exe().unwrap();
    let document = rig.fixture.dir.join("paper.pdf");
    std::fs::write(&document, b"%PDF-1.4").unwrap();
    rig.state.update(rig.cx, |s, cx| {
        s.use_pdf_app(&document, cx);
        assert_eq!((s.pdf_open_with, &s.pdf_app), (System, &None), "a document is no app");
        s.use_pdf_app(&program, cx);
        assert_eq!(s.pdf_open_with, App);
    });
    rig.draw();
    assert!(rig.cx.debug_bounds("settings-reader-app").is_some(), "the app is shown");

    // The app is still there after a while with Zinc.
    assert_eq!(choose(&mut rig, 0), Zinc);
    assert_eq!(choose(&mut rig, 2), App);
    let reopened = AppState::open(Some(rig.fixture.db_path_str().unwrap().to_owned()), false).expect("reopen");
    assert_eq!(reopened.pdf_open_with, App);
    assert_eq!(reopened.pdf_app.as_deref(), Some(&*program.to_string_lossy()));
}

#[gpui::test]
fn integrations_ai_skill_row_renders_states_and_toggles_in_temp_home(cx: &mut TestAppContext) {
    use zn_engine_ctl::ai_skill::{AiSkill, SkillPlace};
    use zn_engine_ctl::terminal_command::BundledCommand;

    let mut rig = open_settings_rig(cx, "dec-integrations-ai-skill", "ai", |_| {});
    let temp_home = rig.fixture.dir.join("fake-home");
    fs::create_dir_all(&temp_home).expect("create fake home");
    let fake_zinc = rig.fixture.dir.join("bin").join("zinc.exe");

    // 1. Unavailable state ("Not in this copy") hides the Add/Remove button.
    rig.state.update(rig.cx, |st, cx| {
        st.ai_skill = AiSkill::Unavailable;
        cx.notify();
    });
    rig.set_query("ai assistant skill");
    assert!(
        rig.cx.debug_bounds("settings-ai-skill").is_none(),
        "Unavailable state must not show the Add/Remove skill button"
    );

    // 2. Wire isolated temp home + bundled command, refresh → Off, button visible.
    rig.state.update(rig.cx, |st, cx| {
        st.ai_skill_test_place = Some(SkillPlace::new(
            temp_home.clone(),
            BundledCommand::Direct(fake_zinc.clone()),
        ));
        st.refresh_integrations_status(false, cx);
    });
    rig.draw();
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).ai_skill), AiSkill::Off);

    let claude_skill = temp_home
        .join(".claude")
        .join("skills")
        .join("zinc")
        .join("SKILL.md");
    let agents_skill = temp_home
        .join(".agents")
        .join("skills")
        .join("zinc")
        .join("SKILL.md");
    assert!(!claude_skill.exists());
    assert!(!agents_skill.exists());

    // 3. Click "Add skill" → writes both SKILL.md files into temp home.
    let btn = rig
        .cx
        .debug_bounds("settings-ai-skill")
        .expect("Add skill button must be rendered");
    rig.cx
        .simulate_click(btn.center(), gpui::Modifiers::default());
    rig.draw();
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).ai_skill), AiSkill::On);
    assert!(claude_skill.is_file());
    assert!(agents_skill.is_file());

    // 4. Edit one file outside Zinc, click "Remove skill" → unedited sibling is removed,
    //    edited file stays intact, and an error toast explains why.
    let edited = format!(
        "{}\nUser edit.\n",
        fs::read_to_string(&claude_skill).expect("read skill")
    );
    fs::write(&claude_skill, &edited).expect("edit claude skill");

    let btn = rig
        .cx
        .debug_bounds("settings-ai-skill")
        .expect("Remove skill button must be rendered");
    rig.cx
        .simulate_click(btn.center(), gpui::Modifiers::default());
    rig.draw();
    assert_eq!(rig.cx.read(|cx| rig.state.read(cx).ai_skill), AiSkill::Off);
    assert_eq!(fs::read_to_string(&claude_skill).unwrap(), edited);
    assert!(!agents_skill.exists());
    assert!(!agents_skill.parent().unwrap().exists());
    let has_error_toast = rig.cx.read(|cx| {
        rig.state
            .read(cx)
            .visible_toasts()
            .iter()
            .any(|t| t.description.as_deref().is_some_and(|d| d.contains("edited outside Zinc")))
    });
    assert!(
        has_error_toast,
        "expected plain-language error toast when leaving an edited skill file behind"
    );
}
