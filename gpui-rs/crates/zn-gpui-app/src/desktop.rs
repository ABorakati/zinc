//! Zinc on the desktop: command-line modes, opening the library, and the main window.

use gpui::{
    App, Focusable, Menu, MenuItem, OsAction, SystemMenuType, Window,
    WindowOptions, actions, prelude::*, px, size,
};
use std::path::{Path, PathBuf};
use crate::{
    ImportLibrary, OpenSettings, OpenShortcutHelp, OpenSyncStatus, Quit, StartupError, SyncNow,
    ToggleItemPane, ToggleLayoutEdit, ToggleMenubar, ToggleSidebar, WINDOW_MIN_SIZE, ZincApp,
    build_app_owns_titlebar_drag, build_titlebar_options, build_window_decorations,
    OpeningMainWindows, open_counted_main_window, open_main_window_count,
    single_instance::{self, Claim, Instance},
    sync_native_window_theme, win_native, window_frame,
    window_open::Attempt,
};
use crate::link_inbox::LinkInbox;
use crate::window_check::{Next, WindowCheck};
use zn_ui_state::{
    ActiveDialog, AppState, MenuAction, ToastKind, ViewMode,
    window_frame::{LaunchRequest, window_frame_disabled},
};
use zn_i18n::MsgId;
use zn_ui_theme::{
    ThemeMode, ZincAssets, bind_text_input_keys, platform, register_initial_bundled_fonts,
    telemetry,
    text_input::{
        Copy as TextCopy, Cut as TextCut, Paste as TextPaste, SelectAll as TextSelectAll,
    },
    tr,
};
#[cfg(all(debug_assertions, feature = "hot-reload"))]
use zn_ui_theme::register_hot_reload_handler;

actions!(
    zinc_menu,
    [
        HideApp,
        HideOtherApps,
        ShowAllApps,
        NewItem,
        AddByIdentifier,
        NewCollection,
        OpenBibFile,
        ExportLibrary,
        OpenDuplicates,
        OpenPluginManager,
        OpenWhatsNew,
        MinimizeActiveWindow,
        ZoomActiveWindow,
        CloseActiveWindow,
    ]
);

/// Native application menu bar (displayed natively in the macOS menu bar via `cx.set_menus`).
pub(crate) fn build_app_menus() -> Vec<Menu> {
    vec![
        Menu::new("Zinc").items(vec![
            MenuItem::action(tr(MsgId::MenuSettingsEllipsis), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(tr(MsgId::MenuServices), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuHideZinc), HideApp),
            MenuItem::action(tr(MsgId::MenuHideOthers), HideOtherApps),
            MenuItem::action(tr(MsgId::MenuShowAll), ShowAllApps),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuQuitZinc), Quit),
        ]),
        Menu::new(tr(MsgId::MenuFile)).items(vec![
            MenuItem::action(tr(MsgId::MenuNewItemEllipsis), NewItem),
            MenuItem::action(tr(MsgId::MenuAddByIdentifier), AddByIdentifier),
            MenuItem::action(tr(MsgId::MenuNewCollection), NewCollection),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuImportShort), ImportLibrary),
            MenuItem::action(tr(MsgId::MenuOpenBibFile), OpenBibFile),
            MenuItem::action(tr(MsgId::MenuExportLibrary), ExportLibrary),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuSyncNow), SyncNow),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuCloseWindow), CloseActiveWindow),
        ]),
        Menu::new(tr(MsgId::MenuEdit)).items(vec![
            MenuItem::os_action(tr(MsgId::MenuCut), TextCut, OsAction::Cut),
            MenuItem::os_action(tr(MsgId::MenuCopy), TextCopy, OsAction::Copy),
            MenuItem::os_action(tr(MsgId::MenuPaste), TextPaste, OsAction::Paste),
            MenuItem::separator(),
            MenuItem::os_action(tr(MsgId::MenuSelectAll), TextSelectAll, OsAction::SelectAll),
        ]),
        Menu::new(tr(MsgId::MenuView)).items(vec![
            MenuItem::action(tr(MsgId::MenuToggleSidebar), ToggleSidebar),
            MenuItem::action(tr(MsgId::MenuToggleItemPane), ToggleItemPane),
            MenuItem::action(tr(MsgId::MenuToggleMenuBar), ToggleMenubar),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuCustomizeLayout), ToggleLayoutEdit),
        ]),
        Menu::new(tr(MsgId::MenuTools)).items(vec![
            MenuItem::action(tr(MsgId::MenuSyncStatus), OpenSyncStatus),
            MenuItem::action(tr(MsgId::MenuMergeDuplicates), OpenDuplicates),
            MenuItem::separator(),
            MenuItem::action(tr(MsgId::MenuPluginsEllipsis), OpenPluginManager),
        ]),
        Menu::new(tr(MsgId::MenuWindow)).items(vec![
            MenuItem::action(tr(MsgId::MenuMinimize), MinimizeActiveWindow),
            MenuItem::action(tr(MsgId::MenuZoom), ZoomActiveWindow),
        ]),
        Menu::new(tr(MsgId::MenuHelp)).items(vec![
            MenuItem::action(tr(MsgId::MenuKeyboardShortcuts), OpenShortcutHelp),
            MenuItem::action(tr(MsgId::MenuWhatsNew), OpenWhatsNew),
        ]),
    ]
}

/// Run `f` on the active main window once the action has been handled: until then GPUI holds that
/// window, and updating it fails. Dialogs and the citation windows are left alone.
fn defer_in_active_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    cx.defer(move |cx| {
        if let Some(win) = cx.active_window().and_then(|w| w.downcast::<ZincApp>()) {
            let _ = win.update(cx, |_, window, cx| f(window, cx));
        }
    });
}

/// Minimize `window` and tell `state` that the main window is now in the tray, so watched
/// documents wait until it is shown again. Shared by the close button and `HideApp`.
fn minimize_main_window_to_tray_with(
    window: &mut Window,
    state: &gpui::Entity<AppState>,
    minimize: impl FnOnce(&mut Window),
    cx: &mut App,
) {
    minimize(window);
    let open = open_main_window_count(cx);
    state.update(cx, |st, _| st.set_main_windows(open, Some(true)));
}

fn minimize_main_window_to_tray(
    window: &mut Window,
    state: &gpui::Entity<AppState>,
    cx: &mut App,
) {
    minimize_main_window_to_tray_with(window, state, |window| window.minimize_window(), cx);
}

/// Hide every main window on Windows and Linux: save pending edits, then send windows with an
/// active tray icon through [`minimize_main_window_to_tray_with`] and minimize the rest so there
/// is always a way back (including on Wayland).
#[cfg(not(target_os = "macos"))]
#[doc(hidden)]
pub fn hide_all_main_windows_with(
    cx: &mut App,
    tray_active_for: impl Fn(&ZincApp) -> bool,
    mut minimize: impl FnMut(&mut Window),
) {
    let windows: Vec<gpui::WindowHandle<ZincApp>> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<ZincApp>())
        .collect();
    for win in windows {
        let _ = win.update(cx, |view, window, cx| {
            view.flush_pending_edits(cx);
            if tray_active_for(view) {
                let state = view.state.clone();
                minimize_main_window_to_tray_with(window, &state, &mut minimize, cx);
            } else {
                minimize(window);
            }
        });
    }
}

pub fn register_window_menu_actions(cx: &mut App) {
    cx.on_action(|_: &HideApp, cx| {
        #[cfg(target_os = "macos")]
        cx.hide();
        #[cfg(not(target_os = "macos"))]
        cx.defer(|cx| {
            hide_all_main_windows_with(cx, ZincApp::has_active_tray, |window| {
                window.minimize_window();
            });
        });
    });
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &MinimizeActiveWindow, cx| {
        defer_in_active_window(cx, |window, _| window.minimize_window());
    });
    cx.on_action(|_: &ZoomActiveWindow, cx| {
        defer_in_active_window(cx, |window, _| window.zoom_window());
    });
    cx.on_action(|_: &CloseActiveWindow, cx| {
        // As the window's own close button does, which saves notes first.
        defer_in_active_window(cx, |window, cx| {
            window.dispatch_action(Box::new(zn_ui_theme::CloseWindow), cx);
        });
    });
}

fn register_library_menu_actions(cx: &mut App, app_state: &gpui::Entity<AppState>) {
    let st = app_state.clone();
    cx.on_action(move |_: &NewItem, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenNewItemDialog("journalArticle".to_owned()), cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &AddByIdentifier, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenAddByIdentifierDialog, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &NewCollection, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenNewCollectionDialog(None), cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &ImportLibrary, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenImportDialog, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &OpenBibFile, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenBibFile, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &ExportLibrary, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenExportDialog, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &OpenDuplicates, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenDuplicateMerge, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &OpenPluginManager, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenPluginManager, cx);
            });
        });
    });
    let st = app_state.clone();
    cx.on_action(move |_: &OpenWhatsNew, cx| {
        zn_ui_theme::hot_call(|| {
            st.update(cx, |s, cx| {
                s.run_menu_action(MenuAction::OpenWhatsNew, cx);
            });
        });
    });
}

/// Bridges installed & MCP-exposed WASM plugins into `zinc-gpui --mcp-stdio`, matching HTTP `/mcp`.
struct StdioPluginToolProvider {
    host: std::sync::Arc<std::sync::Mutex<zn_wasm_runtime::PluginHostRuntime>>,
}

impl StdioPluginToolProvider {
    fn discover(db_path: &str) -> Self {
        let mut ph = zn_wasm_runtime::PluginHostRuntime::discover();
        let cite_runtime = std::sync::Arc::new(zn_cite_runtime::CiteRuntime::new());
        ph.set_host_context(zn_wasm_runtime::PluginHostContext::new(
            Some(PathBuf::from(db_path)),
            cite_runtime,
            zn_services::mcp_effective_base_dir(Some(db_path), None).map(PathBuf::from),
            None,
        ));
        let _ = ph.start_enabled_plugins();
        Self {
            host: std::sync::Arc::new(std::sync::Mutex::new(ph)),
        }
    }

    /// The tools the user offers to other AI apps now: the app may have changed the switches.
    fn offered(&self) -> Vec<zn_wasm_runtime::OfferedTool> {
        let mut ph = self.host.lock().unwrap_or_else(|e| e.into_inner());
        ph.reload_tool_offers();
        ph.offered_tools(zn_wasm_runtime::ToolAudience::OtherApps)
    }
}

impl zn_mcp::mcp::plugin_tools::PluginToolProvider for StdioPluginToolProvider {
    fn list(
        &self,
    ) -> zn_base::error::CoreResult<Vec<zn_mcp::mcp::plugin_tools::PluginToolSource>> {
        let mut by_plugin: std::collections::BTreeMap<
            String,
            zn_mcp::mcp::plugin_tools::PluginToolSource,
        > = std::collections::BTreeMap::new();
        for zn_wasm_runtime::OfferedTool { plugin_name, def, .. } in self.offered() {
            let entry = by_plugin.entry(def.plugin_id.clone()).or_insert_with(|| {
                zn_mcp::mcp::plugin_tools::PluginToolSource {
                    id: def.plugin_id.clone(),
                    name: plugin_name,
                    tools: Vec::new(),
                }
            });
            entry.tools.push(zn_mcp::mcp::plugin_tools::PluginTool {
                name: def.name,
                description: def.description,
                input_schema: def.input_schema,
                output_schema: def.output_schema,
                annotations: Some(zn_mcp::mcp::plugin_tools::PluginToolAnnotations {
                    read_only: Some(def.annotations.read_only),
                    destructive: Some(def.annotations.destructive),
                    idempotent: Some(def.annotations.idempotent),
                }),
            });
        }
        Ok(by_plugin.into_values().collect())
    }

    fn call(
        &self,
        plugin: &str,
        tool: &str,
        args: &serde_json::Map<String, serde_json::Value>,
    ) -> zn_base::error::CoreResult<String> {
        let offered = self
            .offered()
            .into_iter()
            .find(|offered| offered.def.plugin_id == plugin && offered.def.name == tool)
            .ok_or_else(|| {
                zn_base::error::CoreError::InvalidInput(format!("no plugin offers '{tool}' now"))
            })?;
        let res = zn_wasm_runtime::PluginHostRuntime::call_tool_off_lock(
            &self.host,
            zn_wasm_runtime::ToolAudience::OtherApps,
            &offered,
            &serde_json::Value::Object(args.clone()),
        )
        .map_err(zn_base::error::CoreError::InvalidInput)?;
        match res {
            serde_json::Value::String(s) => Ok(s),
            other => Ok(other.to_string()),
        }
    }
}

struct LaunchArgs {
    db_path: Option<String>,
    initial_bib_path: Option<PathBuf>,
    /// A `zinc://` link to open. Windows and Linux start Zinc with it.
    link: Option<String>,
    demo: bool,
    open_reader: bool,
    reading_view: bool,
    demo_styled: bool,
    tray: bool,
    focus_dialog: bool,
    cite_picker: bool,
    edge_sidebar: bool,
    mode: Option<ThemeMode>,
    initial_tab: String,
    initial_view: Option<ViewMode>,
    width: Option<f32>,
    height: Option<f32>,
}

fn parse_args_from<I>(args: I) -> LaunchArgs
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut out = LaunchArgs {
        db_path: None,
        initial_bib_path: None,
        link: None,
        demo: false,
        open_reader: false,
        reading_view: false,
        demo_styled: false,
        tray: false,
        focus_dialog: false,
        cite_picker: false,
        edge_sidebar: false,
        mode: None,
        initial_tab: "library".into(),
        initial_view: None,
        width: None,
        height: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => out.db_path = args.next(),
            "--bib" => {
                if let Some(p) = args.next()
                    && !p.trim().is_empty()
                {
                    out.initial_bib_path = Some(PathBuf::from(p));
                }
            }
            "--demo" => out.demo = true,
            "--open-reader" => out.open_reader = true,
            "--reading-view" => out.reading_view = true,
            "--demo-styled" => out.demo_styled = true,
            "--tray" => out.tray = true,
            "--focus-dialog" => out.focus_dialog = true,
            "--cite-picker" => out.cite_picker = true,
            "--edge-sidebar" => out.edge_sidebar = true,
            "--dark" => out.mode = Some(ThemeMode::Dark),
            "--light" => out.mode = Some(ThemeMode::Light),
            "--tab" => {
                if let Some(t) = args.next() {
                    out.initial_tab = t;
                }
            }
            "--view" => {
                if let Some(v) = args.next() {
                    out.initial_view = match v.as_str() {
                        "table" | "classic" => Some(ViewMode::Table),
                        "cards" | "list" => Some(ViewMode::Cards),
                        _ => None,
                    };
                }
            }
            "--width" => {
                if let Some(w) = args.next().and_then(|s| s.parse().ok()) {
                    out.width = Some(w);
                }
            }
            "--height" => {
                if let Some(h) = args.next().and_then(|s| s.parse().ok()) {
                    out.height = Some(h);
                }
            }
            other => {
                if other
                    .get(..7)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("zinc://"))
                {
                    out.link = Some(other.to_owned());
                } else if !other.starts_with('-')
                    && Path::new(other)
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("bib"))
                {
                    out.initial_bib_path = Some(PathBuf::from(other));
                }
            }
        }
    }
    out
}

fn parse_args() -> LaunchArgs {
    parse_args_from(std::env::args().skip(1))
}

/// Arguments of the background engine, `zinc-gpui --serve`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ServeArgs {
    db: Option<String>,
    /// Started because an app needed it: take the sockets the OS passes, stop when idle.
    on_demand: bool,
}

fn parse_serve_args<I>(args: I) -> Result<Option<ServeArgs>, String>
where
    I: IntoIterator<Item = String>,
{
    let usage = || "usage: zinc-gpui --serve [--on-demand] [--db <library.sqlite>]".to_owned();
    let mut iter = args.into_iter();
    if iter.next().as_deref() != Some("--serve") {
        return Ok(None);
    }
    let mut out = ServeArgs::default();
    while let Some(arg) = iter.next() {
        let path = match arg.as_str() {
            "--on-demand" if !out.on_demand => {
                out.on_demand = true;
                continue;
            }
            "--db" => iter.next().ok_or_else(usage)?,
            flag if flag.starts_with("--") => return Err(usage()),
            _ => arg,
        };
        if path.trim().is_empty() || out.db.replace(path).is_some() {
            return Err(usage());
        }
    }
    Ok(Some(out))
}

fn load_daemon_hotkey_pref_from(path: Option<&Path>) -> (bool, String) {
    let fallback = || (true, zn_ui_state::default_universal_picker_hotkey());
    let Some(path) = path else {
        return fallback();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return fallback();
    };
    match serde_json::from_str::<zn_ui_state::PersistedPrefs>(&raw) {
        Ok(prefs) => {
            let shortcut = if prefs.universal_picker_hotkey.trim().is_empty() {
                zn_ui_state::default_universal_picker_hotkey()
            } else {
                prefs.universal_picker_hotkey
            };
            (prefs.universal_picker_hotkey_enabled, shortcut)
        }
        Err(_) => fallback(),
    }
}

fn load_daemon_hotkey_pref() -> (bool, String) {
    let path = zn_ui_state::backend::prefs_path();
    load_daemon_hotkey_pref_from(path.as_deref())
}

/// Keep the documents and note folders in the saved preferences current while no window is open.
/// Preferences that cannot be read right now change nothing.
fn configure_daemon_cite_watch(services: &mut zn_services::ServicesManager) {
    if let Some(config) = zn_ui_state::backend::saved_cite_watch_config() {
        services.configure_cite_watch(config);
    }
}

/// Look for the PDFs of browser saves where the saved preferences say.
fn configure_daemon_pdf_sources(services: &zn_services::ServicesManager) {
    if let Some(settings) = zn_ui_state::backend::saved_fulltext_settings() {
        services.set_fulltext_settings(settings);
    }
}

/// Without a display a window process would run, and count as showing its dialog, unseen.
fn ensure_display() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    anyhow::ensure!(
        gpui::guess_compositor() != "headless" || zn_engine_ctl::zotero_compat::on_demand::finds_display(),
        "no display to open a window on"
    );
    Ok(())
}

/// `zinc-gpui --confirm-prompt`: shows the question the engine has open, and sends the answer.
/// Ends when it is answered, or when the engine no longer asks.
fn run_prompt_window() {
    let Ok(key) = std::env::var(zn_engine_ctl::zotero_compat::PROMPT_KEY_ENV) else {
        eprintln!("zinc-gpui --confirm-prompt: only Zinc's citation engine starts this");
        std::process::exit(2);
    };
    let api_port = zn_engine_ctl::configured_api_port();
    let Some(prompt) = zn_engine_ctl::zotero_compat::engine_prompt(api_port, &key) else {
        return;
    };
    win_native::set_process_app_user_model_id(win_native::VELOPACK_AUMID);
    gpui_platform::application()
        .with_assets(ZincAssets::discover())
        .run(move |cx: &mut App| {
            let system_dark = matches!(
                cx.window_appearance(),
                gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
            );
            let (theme, font_choice, title_font) = load_initial_upgrade_theme(None, system_dark);
            register_initial_bundled_fonts(cx, font_choice);
            let ui_sans = gpui::SharedString::from(font_choice.family());
            zn_ui_theme::ensure_font_family_loaded(cx, title_font.font_family(&ui_sans).as_ref());
            cx.set_global(theme);

            let id = prompt.id().to_owned();
            let answer_key = key.clone();
            let answer_id = id.clone();
            crate::prompt_window::open_prompt_window(
                &prompt,
                move |answer, cx| {
                    if let Err(err) = zn_engine_ctl::zotero_compat::answer_engine_prompt(
                        api_port, &answer_key, &answer_id, answer,
                    ) {
                        eprintln!("zinc-gpui --confirm-prompt: {err:#}");
                    }
                    cx.quit();
                },
                cx,
                |opened, _| {
                    if let Err(err) = opened {
                        eprintln!("zinc-gpui --confirm-prompt: could not open a window: {err:#}");
                        std::process::exit(1);
                    }
                },
            )
            .detach();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let key = key.clone();
                    let open = cx
                        .background_executor()
                        .spawn(async move { zn_engine_ctl::zotero_compat::engine_prompt(api_port, &key) })
                        .await;
                    if open.is_none_or(|open| open.id() != id) {
                        cx.update(|cx| cx.quit());
                        return;
                    }
                }
            })
            .detach();
        });
}

/// The `zinc` command of AI Chat's assistant asks before it changes something, by the same rules as
/// the tools of the chat.
fn ask_before_command(
    db: &dyn zn_base::traits::SqlBackend,
    tool: &str,
    args: &serde_json::Value,
) -> Result<(), String> {
    // A plugin says itself what its tools do, so for them there is always a question.
    let def = zn_mcp::mcp::tools::builtin_tool_defs()
        .iter()
        .find(|def| def.name == tool)
        .and_then(|def| serde_json::to_value(def).ok())
        .unwrap_or_else(|| serde_json::json!({ "name": tool }));
    let Some((title, details)) = zn_chat_broker::change_to_allow(db, &def, args) else {
        return Ok(());
    };
    // The question is in the user's language; what goes back to the assistant is not.
    let language = zn_ui_state::backend::prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<zn_ui_state::PersistedPrefs>(&s).ok())
        .and_then(|p| p.ui_locale);
    zn_i18n::init_from_os(language.as_deref());
    let title = crate::question_words::say(&title);
    let details = crate::question_words::say_lines(&details);
    zn_i18n::set_locale_preference(None);
    zn_engine_ctl::assistant_command::ask(&title, &details)
}

/// Things besides open requests that keep an on-demand engine running.
fn engine_has_work(services: &zn_services::ServicesManager) -> bool {
    services.has_active_integration_transaction()
        || services.is_watching_documents()
        || zn_engine_ctl::zotero_compat::open_child_windows() > 0
}

/// Runs the engine without a window until the desktop app asks for its ports or, when started
/// on demand, until nothing has used it for a while.
///
/// Exit codes: 0 also when another Zinc already serves the ports, 2 only for bad arguments or
/// no library (the Word add-in relies on both), 1 for any other failure.
fn mcp_page_resolver() -> std::sync::Arc<dyn zn_services::mcp_add::PageResolver> {
    let prefer_site_translators = zn_ui_state::backend::prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<zn_ui_state::PersistedPrefs>(&s).ok())
        .is_some_and(|p| p.prefer_site_translators);
    std::sync::Arc::new(zn_ui_state::backend::AppPageResolver::new(
        None,
        zn_wasm_runtime::TranslatorCatalog::discover_lazy(),
        prefer_site_translators,
    ))
}

/// How often the headless engine looks at the preferences, and whether it still has work. Requests
/// and the shortcut wake it at once.
const DAEMON_CHECK: std::time::Duration = std::time::Duration::from_secs(2);
/// The shortest time between two of its checks.
const DAEMON_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

fn run_headless_daemon(args: ServeArgs) -> ! {
    // Running from the folder the updater is about to rename would make the update fail. The
    // updated app answers in a moment.
    if zn_updater::update_marker::is_updating() {
        std::process::exit(0);
    }
    let passed = if args.on_demand {
        zn_engine_ctl::listen_sockets::ListenSockets::from_supervisor()
    } else {
        zn_engine_ctl::listen_sockets::ListenSockets::default()
    };
    // An app that asks for a library that is gone must not get an empty one.
    let db_path = resolve_default_db_path(args.db, false)
        .filter(|path| !args.on_demand || is_library(Path::new(path)));
    let Some(db_path) = db_path else {
        passed.refuse_waiting();
        eprintln!("zinc-gpui --serve: no library found; pass --db <library.sqlite>");
        std::process::exit(2);
    };

    let compat = zn_engine_ctl::zotero_compat::on_demand::engine_settings(
        zn_engine_ctl::zotero_compat::load_zotero_compat_settings(),
        zn_ui_state::backend::saved_prefs_watch_documents(),
        zn_services::on_demand::zotero_on_this_computer,
    );
    let started_by_os = !passed.is_empty();
    if started_by_os {
        passed.offer();
    } else {
        match zn_engine_ctl::zotero_compat::on_demand::claim_engine_ports(&compat) {
            zn_engine_ctl::zotero_compat::on_demand::EnginePorts::Taken => std::process::exit(0),
            zn_engine_ctl::zotero_compat::on_demand::EnginePorts::Claimed(sockets) => {
                let api_port = zn_engine_ctl::configured_api_port();
                if args.on_demand && api_port != 0 && !sockets.has(api_port) {
                    eprintln!("zinc-gpui --serve: another program uses port {api_port}");
                    std::process::exit(1);
                }
                sockets.offer();
            }
        }
    }

    let mut services = zn_services::ServicesManager::new();
    services.set_is_daemon(true);
    let news = std::sync::Arc::<zn_base::wake_signal::WakeSignal>::default();
    services.activity().tell_with(news.clone());

    let cite_runtime = std::sync::Arc::new(zn_cite_runtime::CiteRuntime::new());
    let _ = services.set_cite_runtime(cite_runtime);
    services.set_page_resolver(Some(mcp_page_resolver()));
    configure_daemon_pdf_sources(&services);

    let wake_db = db_path.clone();
    services.set_on_dialog_wake(Box::new(move || {
        ensure_display()?;
        zn_engine_ctl::zotero_compat::wake_gui_for_dialog(&std::env::current_exe()?, Some(&wake_db))
    }));
    if let Err(err) = services.set_on_prompt_wake(Box::new(|key| {
        ensure_display()?;
        zn_engine_ctl::zotero_compat::open_prompt_window(&std::env::current_exe()?, key)
    })) {
        eprintln!("zinc-gpui --serve: programs cannot ask for access: {err}");
    }

    if let Err(err) = services.start_with_compat(Some(db_path.clone()), compat.clone()) {
        eprintln!("zinc-gpui --serve: failed to start background services: {err}");
        std::process::exit(1);
    }

    let prefs_path = zn_ui_state::backend::prefs_path();
    configure_daemon_cite_watch(&mut services);
    let mut last_prefs_mtime = prefs_path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    let (mut hotkey_enabled, mut hotkey_shortcut) = load_daemon_hotkey_pref();
    let mut hotkey = if hotkey_enabled {
        Some(crate::global_hotkey::GlobalHotkeyHandle::start(
            &hotkey_shortcut,
            news.clone(),
        ))
    } else {
        None
    };
    let mut last_pref_check = std::time::Instant::now();
    let idle_limit = args
        .on_demand
        .then(zn_engine_ctl::zotero_compat::on_demand::idle_limit);

    loop {
        let seen = news.seen();
        if services.handoff_requested() {
            break;
        }
        if hotkey.as_ref().is_some_and(|h| h.take_triggered())
            && let Ok(exe) = std::env::current_exe()
            && let Err(err) = zn_engine_ctl::zotero_compat::spawn_cite_picker(&exe, Some(&db_path))
        {
            eprintln!("zinc-gpui --serve: failed to spawn citation picker: {err}");
        }

        if let Some(limit) = idle_limit {
            if engine_has_work(&services) {
                services.activity().touch();
            } else if services.activity().idle_for() >= limit {
                let sockets = services.park_ports();
                if !engine_has_work(&services) {
                    // The OS has its own handle to sockets it passed: clients that connect from
                    // now on wait there for the next engine.
                    if started_by_os {
                        zn_engine_ctl::zotero_compat::on_demand::listen_again_after_exit();
                    }
                    break;
                }
                // A citation began in the last moment, and needs this engine to go on.
                if started_by_os {
                    sockets.offer();
                } else {
                    drop(sockets);
                }
                if let Err(err) = services.start_with_compat(Some(db_path.clone()), compat.clone())
                {
                    eprintln!("zinc-gpui --serve: failed to resume: {err}");
                    std::process::exit(1);
                }
            }
        }

        if last_pref_check.elapsed() >= DAEMON_CHECK {
            last_pref_check = std::time::Instant::now();
            let current_mtime = prefs_path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok());
            if current_mtime != last_prefs_mtime {
                last_prefs_mtime = current_mtime;
                configure_daemon_cite_watch(&mut services);
                configure_daemon_pdf_sources(&services);
                let (next_enabled, next_shortcut) = load_daemon_hotkey_pref();
                if next_enabled != hotkey_enabled || next_shortcut != hotkey_shortcut {
                    hotkey_enabled = next_enabled;
                    hotkey_shortcut = next_shortcut;
                    drop(hotkey.take());
                    if hotkey_enabled {
                        hotkey = Some(crate::global_hotkey::GlobalHotkeyHandle::start(
                            &hotkey_shortcut,
                            news.clone(),
                        ));
                    }
                }
            }
        }

        let started = std::time::Instant::now();
        let left = idle_limit.map(|limit| limit.saturating_sub(services.activity().idle_for()));
        news.wait_since(seen, DAEMON_CHECK.min(left.unwrap_or(DAEMON_CHECK)));
        if services.handoff_requested() {
            break;
        }
        // However many requests come in.
        std::thread::sleep(DAEMON_PAUSE.saturating_sub(started.elapsed()));
    }

    // The desktop app watches documents itself.
    services.stop_cite_watch();

    // Release the OS global hotkey cleanly before the desktop app re-registers it.
    drop(hotkey);

    // Never drop an active word-processor TCP transaction mid-flight: keep serving until it
    // finishes (capped at 5 minutes), then exit cleanly so the GUI can claim the preferred ports.
    let drain_deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while services.has_active_integration_transaction()
        && std::time::Instant::now() < drain_deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if services.handoff_requested() {
        // The app that asked has the ports next, not the OS.
        zn_engine_ctl::zotero_compat::on_demand::keep_ports_after_exit();
    }

    services.close_ports();
    services.stop_db_watcher();
    std::process::exit(0);
}

fn handoff_to_headless_daemon(state: &gpui::Entity<AppState>, db_path: &str, cx: &mut App) {
    let trimmed = db_path.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return;
    }
    state.update(cx, |s, _| s.stop_services());
    if let Some(primary) = cx.try_global::<MainWindow>().map(|m| m.setup.app_state.clone())
        && primary.entity_id() != state.entity_id()
    {
        primary.update(cx, |s, _| s.stop_services());
    }
    // The engine started here has the ports next, not the OS.
    zn_engine_ctl::zotero_compat::on_demand::keep_ports_after_exit();
    if let Ok(exe) = std::env::current_exe()
        && let Err(err) = zn_engine_ctl::zotero_compat::spawn_headless_daemon(&exe, Some(trimmed))
    {
        log::warn!("zinc-gpui: failed to spawn headless daemon on close: {err}");
    }
}

fn spawn_edge_sidebar_after_handoff(db_path: &str) {
    let trimmed = db_path.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Err(err) = zn_engine_ctl::zotero_compat::spawn_edge_sidebar(&exe, Some(trimmed))
    {
        log::warn!("zinc-gpui: failed to spawn standalone edge sidebar on close: {err}");
    }
}

#[derive(Default)]
struct EdgeSidebarWindows {
    handle: Option<gpui::WindowHandle<zn_ui_chrome::EdgeCiteHandleView>>,
    sidebar: Option<gpui::WindowHandle<zn_ui_chrome::EdgeCiteSidebarView>>,
    last_sidebar_width: Option<f32>,
    closing: bool,
    /// Set while that window is opening; dropping one cancels its open.
    opening_handle: Option<gpui::Task<()>>,
    opening_sidebar: Option<gpui::Task<()>>,
    /// Runs once, when the first window has opened or failed to.
    on_first_open: Option<Box<dyn FnOnce(&mut App)>>,
}

fn close_standalone_edge_windows(
    windows: &std::rc::Rc<std::cell::RefCell<EdgeSidebarWindows>>,
    cx: &mut App,
) {
    let (handle, sidebar) = {
        let mut w = windows.borrow_mut();
        w.closing = true;
        w.last_sidebar_width = None;
        w.opening_handle = None;
        w.opening_sidebar = None;
        (w.handle.take(), w.sidebar.take())
    };
    if let Some(h) = handle {
        let _ = h.update(cx, |_, win, cx| {
            win.on_window_should_close(cx, |_, _| true);
            win.remove_window();
        });
    }
    if let Some(s) = sidebar {
        let _ = s.update(cx, |_, win, cx| {
            win.on_window_should_close(cx, |_, _| true);
            win.remove_window();
        });
    }
}

fn attach_edge_window_appearance<V: gpui::Render>(
    handle: &gpui::WindowHandle<V>,
    state: &gpui::Entity<AppState>,
    cx: &mut App,
) {
    let state_init = state.clone();
    let _ = handle.update(cx, |_view, window, cx| {
        let appearance = window.appearance();
        state_init.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
        let state_obs = state_init.clone();
        window
            .observe_window_appearance(move |window, cx| {
                zn_ui_theme::hot_call(|| {
                    let appearance = window.appearance();
                    state_obs.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                    sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                });
            })
            .detach();
    });
}

fn run_on_first_open(windows: &std::cell::RefCell<EdgeSidebarWindows>, cx: &mut App) {
    let on_first_open = windows.borrow_mut().on_first_open.take();
    if let Some(on_first_open) = on_first_open {
        on_first_open(cx);
    }
}

fn sync_standalone_edge_windows(
    state: &gpui::Entity<AppState>,
    windows: &std::rc::Rc<std::cell::RefCell<EdgeSidebarWindows>>,
    quit_flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    cx: &mut App,
) -> bool {
    if windows.borrow().closing {
        return true;
    }
    let (edge_enabled, sidebar_open, sidebar_width) = {
        let st = state.read(cx);
        (
            st.universal_picker_edge_tab_enabled,
            st.edge_cite_sidebar_open,
            st.edge_cite_sidebar_width,
        )
    };
    if !edge_enabled {
        close_standalone_edge_windows(windows, cx);
        quit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        telemetry::mark_clean_exit();
        cx.quit();
        return true;
    }

    if sidebar_open {
        windows.borrow_mut().opening_handle = None;
        let existing_sidebar = windows.borrow().sidebar;
        if let Some(s) = existing_sidebar {
            if s.update(cx, |_, _, _| ()).is_ok() {
                if let Some(h) = windows.borrow_mut().handle.take() {
                    let _ = h.update(cx, |_, win, cx| {
                        win.on_window_should_close(cx, |_, _| true);
                        win.remove_window();
                    });
                }
                let mut last_width = windows.borrow().last_sidebar_width;
                crate::sync_edge_cite_sidebar_window_width(
                    &s,
                    sidebar_width,
                    &mut last_width,
                    cx,
                );
                windows.borrow_mut().last_sidebar_width = last_width;
                sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                return false;
            }
            {
                let mut w = windows.borrow_mut();
                w.sidebar = None;
                w.last_sidebar_width = None;
            }
            state.update(cx, |st, cx| st.set_edge_cite_sidebar_open(false, cx));
            return false;
        }

        if windows.borrow().opening_sidebar.is_some() {
            return false;
        }
        // Open the resizable sidebar (honoring `edge_cite_sidebar_width` and
        // `edge_cite_sidebar_focus_on_open`) BEFORE closing the handle window so the standalone
        // `--edge-sidebar` process never drops to zero open windows during a Pinned Insert
        // `true -> false -> true` focus handoff.
        let state_open = state.clone();
        let windows_open = windows.clone();
        let opening =
            crate::open_edge_cite_sidebar_window(state.clone(), cx, move |opened, cx| {
                windows_open.borrow_mut().opening_sidebar = None;
                match opened {
                    Ok(s) => {
                        let old_handle = {
                            let mut w = windows_open.borrow_mut();
                            w.sidebar = Some(s);
                            w.last_sidebar_width =
                                Some(crate::clamp_edge_cite_sidebar_width(sidebar_width));
                            w.handle.take()
                        };
                        attach_edge_window_appearance(&s, &state_open, cx);
                        if let Some(h) = old_handle {
                            let _ = h.update(cx, |_, win, cx| {
                                win.on_window_should_close(cx, |_, _| true);
                                win.remove_window();
                            });
                        }
                        win_native::apply_window_icon();
                        sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                    }
                    Err(err) => log::warn!(
                        "zinc-gpui --edge-sidebar: failed to open edge citation sidebar: {err}"
                    ),
                }
                run_on_first_open(&windows_open, cx);
            });
        windows.borrow_mut().opening_sidebar = Some(opening);
    } else {
        windows.borrow_mut().opening_sidebar = None;
        let existing_handle = windows.borrow().handle;
        if let Some(h) = existing_handle {
            if h.update(cx, |_, _, _| ()).is_ok() {
                let old_sidebar = {
                    let mut w = windows.borrow_mut();
                    w.last_sidebar_width = None;
                    w.sidebar.take()
                };
                if let Some(s) = old_sidebar {
                    let _ = s.update(cx, |_, win, cx| {
                        win.on_window_should_close(cx, |_, _| true);
                        win.remove_window();
                    });
                }
                sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                return false;
            }
            windows.borrow_mut().handle = None;
        }

        if windows.borrow().opening_handle.is_some() {
            return false;
        }
        // Open the focus-free edge handle BEFORE removing the sidebar so `--edge-sidebar` stays
        // alive across the brief close window while a Pinned Insert hands focus back to the target
        // writing app and pastes.
        let state_open = state.clone();
        let windows_open = windows.clone();
        let opening =
            crate::open_edge_cite_handle_window(state.clone(), cx, move |opened, cx| {
                windows_open.borrow_mut().opening_handle = None;
                match opened {
                    Ok(h) => {
                        let old_sidebar = {
                            let mut w = windows_open.borrow_mut();
                            w.handle = Some(h);
                            w.last_sidebar_width = None;
                            w.sidebar.take()
                        };
                        attach_edge_window_appearance(&h, &state_open, cx);
                        if let Some(s) = old_sidebar {
                            let _ = s.update(cx, |_, win, cx| {
                                win.on_window_should_close(cx, |_, _| true);
                                win.remove_window();
                            });
                        }
                        win_native::apply_window_icon();
                        sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                    }
                    Err(err) => log::warn!(
                        "zinc-gpui --edge-sidebar: failed to open edge citation handle: {err}"
                    ),
                }
                run_on_first_open(&windows_open, cx);
            });
        windows.borrow_mut().opening_handle = Some(opening);
    }

    false
}

fn launch_standalone_edge_sidebar(
    app_state: gpui::Entity<AppState>,
    explicit_quit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    probe_desktop_app: bool,
    on_first_open: Box<dyn FnOnce(&mut App)>,
    cx: &mut App,
) {
    app_state.update(cx, |st, cx| {
        st.suppress_startup_connector_prompt();
        st.set_rich_clipboard_writer(std::sync::Arc::new(
            zn_clipboard::write_plain_and_html,
        ));
        st.set_rich_clipboard_reader(std::sync::Arc::new(
            zn_clipboard::read_plain_and_html,
        ));
        st.set_system_paste_fn(std::sync::Arc::new(
            crate::paste_into_previous_window,
        ));
        st.set_foreground_app_fn(std::sync::Arc::new(
            crate::foreground_app::foreground_app,
        ));
        st.universal_picker_edge_tab_enabled = true;
        crate::sidebar_instance::tell(st.window_news());
        if crate::sidebar_instance::take_asked() {
            st.set_edge_cite_sidebar_open(true, cx);
        }
    });
    let shortcuts = app_state.read(cx).shortcuts.clone();
    crate::apply_app_shortcuts(cx, &shortcuts);

    let windows = std::rc::Rc::new(std::cell::RefCell::new(EdgeSidebarWindows {
        on_first_open: Some(on_first_open),
        ..Default::default()
    }));
    if sync_standalone_edge_windows(&app_state, &windows, &explicit_quit, cx) {
        return;
    }

    let state_obs = app_state.clone();
    let windows_obs = windows.clone();
    let quit_obs = explicit_quit.clone();
    let sync_scheduled = std::rc::Rc::new(std::cell::Cell::new(false));
    let window_check = WindowCheck::new(app_state.read(cx).window_news(), cx);
    let check_input = window_check.clone();
    cx.observe_input(move || check_input.used()).detach();
    let check_obs = window_check.clone();
    cx.observe(&app_state, move |_state, cx| {
        check_obs.used();
        if sync_scheduled.replace(true) {
            return;
        }
        let state_ref = state_obs.clone();
        let windows_ref = windows_obs.clone();
        let quit_ref = quit_obs.clone();
        let scheduled = sync_scheduled.clone();
        cx.defer(move |cx| {
            scheduled.set(false);
            zn_ui_theme::hot_call(|| {
                let _ = sync_standalone_edge_windows(&state_ref, &windows_ref, &quit_ref, cx);
            });
        });
    })
    .detach();

    const DESKTOP_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
    let state_poll = app_state;
    let windows_poll = windows;
    let quit_poll = explicit_quit;
    let api_port = zn_engine_ctl::configured_api_port();
    let started_at = std::time::Instant::now();
    let mut last_desktop_probe = started_at;
    let mut services_stopped = false;
    let mut exited = false;
    let probe_in_flight = std::rc::Rc::new(std::cell::Cell::new(false));
    window_check
        .run(
            move |cx| {
                if exited {
                    return Next::WhenUsed;
                }
                let ready_to_probe =
                    services_stopped || started_at.elapsed() >= std::time::Duration::from_secs(4);
                if probe_desktop_app
                    && ready_to_probe
                    && !probe_in_flight.get()
                    && last_desktop_probe.elapsed() >= DESKTOP_PROBE_INTERVAL
                {
                    last_desktop_probe = std::time::Instant::now();
                    probe_in_flight.set(true);
                    let in_flight = probe_in_flight.clone();
                    let windows_probe = windows_poll.clone();
                    let quit_probe = quit_poll.clone();
                    cx.spawn(async move |cx| {
                        let desktop_running = cx
                            .background_executor()
                            .spawn(async move {
                                zn_engine_ctl::zotero_compat::is_desktop_app_running(api_port)
                            })
                            .await;
                        in_flight.set(false);
                        if desktop_running {
                            cx.update(|cx| {
                                zn_ui_theme::hot_call(|| {
                                    close_standalone_edge_windows(&windows_probe, cx);
                                    quit_probe.store(true, std::sync::atomic::Ordering::SeqCst);
                                    telemetry::mark_clean_exit();
                                    cx.quit();
                                });
                            });
                        }
                    })
                    .detach();
                }

                let (should_exit, next) = zn_ui_theme::hot_call(|| {
                    state_poll.update(cx, |st, cx| {
                        if crate::sidebar_instance::take_asked() {
                            st.set_edge_cite_sidebar_open(true, cx);
                        }
                        st.poll_service_events(cx);
                        if st.service_status.connector_running
                            || st.service_status.api_port != 0
                            || st.service_status.word_processor_running
                        {
                            st.stop_services();
                            services_stopped = true;
                        } else if !st.has_pending_startup_work() {
                            services_stopped = true;
                        }
                    });
                    let should_exit =
                        sync_standalone_edge_windows(&state_poll, &windows_poll, &quit_poll, cx);
                    let st = state_poll.read(cx);
                    let next = if st.has_pending_startup_work() {
                        Next::Soon
                    } else if st.edge_cite_sidebar_open || st.needs_frequent_polls() {
                        Next::Often
                    } else {
                        Next::WhenUsed
                    };
                    (should_exit, next)
                });
                if should_exit {
                    exited = true;
                    Next::WhenUsed
                } else {
                    next
                }
            },
            cx,
        )
        .detach();
}

/// After closing the window handed the library to the background service, nothing is left for
/// this process to do. Windows and Linux quit once their last window closes; a Mac app keeps
/// running, so quit here too. Clicking the Dock icon then starts Zinc afresh (taking the library
/// back from the background service) instead of reopening a window whose services were stopped.
fn quit_after_background_handoff(cx: &mut App) {
    if cfg!(target_os = "macos") {
        cx.defer(|cx| {
            telemetry::mark_clean_exit();
            cx.quit();
        });
    }
}

/// What the main library window is opened with. Kept after launch because on macOS Zinc keeps
/// running when that window is closed, as Mac apps do, and clicking the Dock icon opens it again
/// ([`reopen_main_window`]).
#[derive(Clone)]
struct MainWindowSetup {
    app_state: gpui::Entity<AppState>,
    explicit_quit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Open where the window was last time, and remember where it goes.
    remember_frame: bool,
    /// `--width` / `--height` win over the saved size, and such a one-off size is not remembered.
    width: Option<f32>,
    height: Option<f32>,
    /// Closing the window may hand the library to the background service or the tray (never
    /// for the demo library or an automated run).
    allow_background_handoff: bool,
}

/// The main library window: one `ZincApp` view for the whole run, and the window showing it.
struct MainWindow {
    setup: MainWindowSetup,
    view: gpui::Entity<ZincApp>,
    handle: std::rc::Rc<std::cell::Cell<gpui::WindowHandle<ZincApp>>>,
    /// Set while a reopened window is on its way, so that a second request does not open another.
    reopening: Option<gpui::Task<()>>,
}

impl gpui::Global for MainWindow {}

/// Answer a click on the Dock icon while Zinc has no open window ([`reopen_main_window`]).
fn with_dock_reopen(app: gpui::Application) -> gpui::Application {
    app.on_reopen(reopen_main_window);
    app
}

/// macOS: the Dock icon was clicked (or Zinc opened again from Finder, Launchpad or Spotlight)
/// while Zinc runs with no visible window. Closing the window with the red button leaves a Mac
/// app running, so show the library again: focus the window that still exists (a minimized one
/// is restored by AppKit's own reopen handling, which GPUI leaves on), or open a new window on
/// the same view, with the tabs and selection as they were. GPUI calls this on macOS only; on
/// Windows and Linux closing the window quits Zinc.
fn reopen_main_window(cx: &mut App) {
    zn_ui_theme::hot_call(|| {
        let Some((setup, view, handle, reopening)) = cx.try_global::<MainWindow>().map(|main| {
            (
                main.setup.clone(),
                main.view.clone(),
                main.handle.clone(),
                main.reopening.is_some(),
            )
        }) else {
            return;
        };
        if handle.get().update(cx, |_, _, _| ()).is_ok() {
            show_main_window(handle.get(), cx);
            return;
        }
        if reopening {
            return;
        }
        let opening = open_main_window(
            &setup,
            true,
            move |_, _| view,
            cx,
            move |opened, cx| {
                cx.global_mut::<MainWindow>().reopening = None;
                // A failed open is logged; the next Dock click tries again.
                if let Some((window, _)) = opened {
                    handle.set(window);
                    show_main_window(window, cx);
                }
            },
        );
        cx.global_mut::<MainWindow>().reopening = Some(opening);
    });
}

fn show_main_window(window: gpui::WindowHandle<ZincApp>, cx: &mut App) {
    let _ = window.update(cx, |view, window, cx| {
        let fh = view.focus_handle(cx);
        window.focus(&fh, cx);
        window.activate_window();
    });
    cx.activate(true);
    win_native::apply_window_icon();
    sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
}

/// Open the main library window on `view` and wire it up: the saved frame, the system's light
/// or dark appearance, and what closing the window does. `then` gets the window and its size,
/// or `None` (after logging why) when the window cannot be opened.
fn open_main_window(
    setup: &MainWindowSetup,
    focus: bool,
    view: impl FnOnce(&mut Window, &mut App) -> gpui::Entity<ZincApp> + 'static,
    cx: &mut App,
    then: impl FnOnce(Option<(gpui::WindowHandle<ZincApp>, (f32, f32))>, &mut App) + 'static,
) -> gpui::Task<()> {
    let app_state = setup.app_state.clone();
    let size_overridden = setup.width.is_some() || setup.height.is_some();
    let saved_frame = if setup.remember_frame {
        app_state.read(cx).window_frame.clone()
    } else {
        None
    };
    let (window_bounds, display_id, plan) = window_frame::initial_window_bounds(
        saved_frame.as_ref(),
        LaunchRequest {
            width: setup.width,
            height: setup.height,
            min_size: WINDOW_MIN_SIZE,
            can_position: window_frame::can_position_windows(cx),
        },
        cx,
    );
    let win_size = {
        let b = window_bounds.get_bounds();
        (f32::from(b.size.width), f32::from(b.size.height))
    };
    if plan.restored {
        telemetry::trace_mark("window_frame_restored", &format!("{:?}", plan.state));
    }

    let (custom_titlebar, show_menubar) = {
        let st = app_state.read(cx);
        (st.custom_titlebar, st.show_menubar)
    };
    app_state.update(cx, |s, _| s.active_custom_titlebar = custom_titlebar);

    let attempt = Attempt::new(
        WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            titlebar: Some(build_titlebar_options(custom_titlebar, show_menubar)),
            app_owns_titlebar_drag: build_app_owns_titlebar_drag(custom_titlebar),
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_min_size: Some(size(px(WINDOW_MIN_SIZE.0), px(WINDOW_MIN_SIZE.1))),
            window_decorations: Some(build_window_decorations(custom_titlebar)),
            tabbing_identifier: Some("org.zinc.app.main".to_owned()),
            focus,
            show: true,
            ..Default::default()
        },
        view,
    );
    let remember_frame = setup.remember_frame && !size_overridden;
    let explicit_quit = setup.explicit_quit.clone();
    let allow_background_handoff = setup.allow_background_handoff;
    let span = telemetry::TraceSpan::start("open_window_create", "")
        .with_slow_warn(std::time::Duration::from_millis(250));
    open_counted_main_window(vec![attempt], cx, move |opened, cx| {
        drop(span);
        let window = opened
            .map_err(|err| log::warn!("zinc-gpui: failed to open the main window: {err:#}"))
            .ok();
        if let Some(window) = &window {
            wire_main_window(
                window,
                app_state,
                remember_frame,
                explicit_quit,
                allow_background_handoff,
                cx,
            );
        }
        then(window.map(|window| (window, win_size)), cx);
    })
}

/// Menus, the saved frame, appearance and closing of a main window that has just opened.
fn wire_main_window(
    window: &gpui::WindowHandle<ZincApp>,
    app_state: gpui::Entity<AppState>,
    remember_frame: bool,
    explicit_quit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    allow_background_handoff: bool,
    cx: &mut App,
) {
    // Re-apply native menus now that `ZincApp::new` has loaded user shortcuts into the keymap.
    {
        let _span = telemetry::TraceSpan::start("set_app_menus", "")
            .with_slow_warn(std::time::Duration::from_millis(100));
        cx.set_menus(build_app_menus());
    }
    // The window's one "should close" handler also saves the window's frame, so the
    // frame tracker hands its closing step to the note-saving handler below.
    let save_frame_on_close: Box<dyn Fn(&mut Window, &mut App)> = if remember_frame {
        window_frame::track_window_frame(window, app_state.clone(), cx)
    } else {
        Box::new(|_, _| {})
    };
    let win_id = crate::window_session::register_window(window, app_state.clone(), false, cx);

    // The "System" theme follows the operating system's light or dark setting, now and
    // whenever it changes while Zinc is open.
    let _ = window.update(cx, |_view, window, cx| {
        let appearance = window.appearance();
        app_state.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
        let state = app_state.clone();
        window
            .observe_window_appearance(move |window, cx| {
                zn_ui_theme::hot_call(|| {
                    let appearance = window.appearance();
                    state.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                    sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                });
            })
            .detach();
    });

    // While Zinc runs on with its window closed (macOS) or in the tray, only what the user allowed
    // for that is refreshed.
    let open = open_main_window_count(cx);
    app_state.update(cx, |s, _| s.set_main_windows(open, Some(false)));
    let _ = window.update(cx, |_view, window, cx| {
        let state = app_state.clone();
        if window.is_window_active() {
            state.update(cx, |s, cx| s.note_window_activated(cx));
        } else {
            state.update(cx, |s, cx| s.sync_reader_page_registry(cx));
        }
        zn_wasm_runtime::set_app_in_focus(window.is_window_active());
        cx.observe_window_activation(window, move |_, window, cx| {
            // Later, because the window that takes over may not be active yet.
            let returned = state.clone();
            cx.defer(move |cx| {
                let in_focus = cx.active_window().is_some();
                let was_in_focus = zn_wasm_runtime::set_app_in_focus(in_focus);
                if in_focus && !was_in_focus {
                    returned.update(cx, |s, cx| s.sync_after_return(cx));
                }
            });
            if window.is_window_active() {
                let open = open_main_window_count(cx);
                state.update(cx, |s, cx| {
                    s.set_main_windows(open, Some(false));
                    s.note_window_activated(cx);
                });
            }
        })
        .detach();
    });

    // Closing the window saves a note edit still waiting for its save delay, saves the
    // window frame, and handles background-service handoff or minimize-to-tray (unless
    // the user explicitly triggered Quit).
    let state_close = app_state;
    let quit_flag_close = explicit_quit;
    let _ = window.update(cx, |view, window, cx| {
        let app_view = cx.entity().downgrade();
        let should_close: crate::CloseRequest = std::rc::Rc::new(move |window, cx| {
            zn_ui_theme::hot_call(|| {
                save_frame_on_close(window, cx);
                close_main_window_request(
                    win_id,
                    app_view.clone(),
                    state_close.clone(),
                    Some(quit_flag_close.clone()),
                    allow_background_handoff,
                    window,
                    cx,
                )
            })
        });
        // The desktop's close button, and the one Zinc draws where the desktop draws no title bar.
        view.set_close_request(should_close.clone());
        window.on_window_should_close(cx, move |window, cx| should_close(window, cx));
        view.poll_desktop_integrations(window, cx);
    });
}

/// Shared close-request handler for both the primary main window and secondary main windows so
/// whichever window closes last flushes edits, closes auxiliary windows, hands off to the tray or
/// daemon when configured, and waits for pre-quit sync.
pub(crate) fn close_main_window_request(
    win_id: u64,
    app_view: gpui::WeakEntity<ZincApp>,
    state_close: gpui::Entity<AppState>,
    explicit_quit: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    allow_background_handoff: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let _ = app_view.update(cx, |view, cx| view.flush_pending_edits(cx));

    let is_explicit_quit = explicit_quit
        .as_ref()
        .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
    let is_last_main_window = open_main_window_count(cx) <= 1;
    if !is_last_main_window && !is_explicit_quit {
        crate::window_session::on_window_closing(win_id, window, true, cx);
        state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
        return true;
    }

    let close_auxiliary_windows = |cx: &mut App| {
        let _ = app_view.update(cx, |v, cx| {
            v.close_edge_cite_windows(cx);
            v.close_integration_dialog_window(cx);
        });
        if let Some(primary_view) = cx.try_global::<MainWindow>().map(|m| m.view.clone())
            && app_view
                .upgrade()
                .is_none_or(|v| v.entity_id() != primary_view.entity_id())
        {
            primary_view.update(cx, |v, cx| {
                v.close_edge_cite_windows(cx);
                v.close_integration_dialog_window(cx);
            });
        }
    };

    if !allow_background_handoff || is_explicit_quit {
        crate::window_session::on_window_closing(win_id, window, true, cx);
        state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
        close_auxiliary_windows(cx);
        if !is_explicit_quit && !cfg!(target_os = "macos") {
            crate::last_sync::wait(cx);
        }
        return true;
    }

    let (bg_mode, db_path, keep_edge_tab) = {
        let st = state_close.read(cx);
        let mode = if st.has_pending_startup_work() {
            zn_engine_ctl::zotero_compat::load_zotero_compat_settings().background_mode
        } else {
            st.zotero_compat_settings().background_mode
        };
        (
            mode,
            st.db_path.clone(),
            st.universal_picker_edge_tab_enabled,
        )
    };

    let tray_active = app_view
        .upgrade()
        .is_some_and(|v| v.read(cx).has_active_tray())
        || cx
            .try_global::<MainWindow>()
            .is_some_and(|m| m.view.read(cx).has_active_tray());
    // Watched documents and note folders stay current after the window closes. On
    // macOS the app itself keeps running then.
    let watching = !cfg!(target_os = "macos") && state_close.read(cx).watches_while_closed();
    let minimize_to_tray = |window: &mut Window, cx: &mut App| {
        minimize_main_window_to_tray(window, &state_close, cx);
    };

    match bg_mode {
        zn_engine_ctl::zotero_compat::BackgroundServiceMode::HeadlessDaemon => {
            crate::window_session::on_window_closing(win_id, window, true, cx);
            state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
            close_auxiliary_windows(cx);
            handoff_to_headless_daemon(&state_close, &db_path, cx);
            if keep_edge_tab {
                spawn_edge_sidebar_after_handoff(&db_path);
            }
            quit_after_background_handoff(cx);
            true
        }
        zn_engine_ctl::zotero_compat::BackgroundServiceMode::SystemTray => {
            if tray_active {
                crate::window_session::on_window_closing(win_id, window, false, cx);
                minimize_to_tray(window, cx);
                false
            } else {
                crate::window_session::on_window_closing(win_id, window, true, cx);
                state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
                close_auxiliary_windows(cx);
                handoff_to_headless_daemon(&state_close, &db_path, cx);
                if keep_edge_tab {
                    spawn_edge_sidebar_after_handoff(&db_path);
                }
                quit_after_background_handoff(cx);
                true
            }
        }
        zn_engine_ctl::zotero_compat::BackgroundServiceMode::Off => {
            if tray_active {
                crate::window_session::on_window_closing(win_id, window, false, cx);
                minimize_to_tray(window, cx);
                false
            } else if watching
                || zn_engine_ctl::zotero_compat::on_demand::engine_start()
                    == zn_engine_ctl::zotero_compat::on_demand::EngineStart::AtLogin
            {
                // Apps may use the engine while Zinc is closed, and this computer
                // cannot start it for them.
                crate::window_session::on_window_closing(win_id, window, true, cx);
                state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
                close_auxiliary_windows(cx);
                handoff_to_headless_daemon(&state_close, &db_path, cx);
                quit_after_background_handoff(cx);
                true
            } else {
                // This ends Zinc, but not on a Mac.
                crate::window_session::on_window_closing(win_id, window, true, cx);
                state_close.update(cx, |st, cx| st.unregister_reader_window(cx));
                if !cfg!(target_os = "macos") {
                    close_auxiliary_windows(cx);
                    crate::last_sync::wait(cx);
                }
                true
            }
        }
    }
}

/// Close-request handler for secondary main windows; shares the full last-window shutdown path
/// with [`wire_main_window`] when a secondary window outlives the primary window.
pub(crate) fn close_secondary_main_window_request(
    win_id: u64,
    app_view: gpui::WeakEntity<ZincApp>,
    state_close: gpui::Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let (explicit_quit, allow_background_handoff) = cx
        .try_global::<MainWindow>()
        .map(|m| (Some(m.setup.explicit_quit.clone()), m.setup.allow_background_handoff))
        .unwrap_or_else(|| (crate::window_session::explicit_quit_flag(cx), false));
    let is_last = open_main_window_count(cx) <= 1;
    let should_close = close_main_window_request(
        win_id,
        app_view,
        state_close.clone(),
        explicit_quit,
        allow_background_handoff,
        window,
        cx,
    );
    if should_close && is_last && !crate::last_sync::is_waiting(cx) {
        state_close.update(cx, |st, _| st.stop_services());
        if let Some(primary) = cx.try_global::<MainWindow>().map(|m| m.setup.app_state.clone())
            && primary.entity_id() != state_close.entity_id()
        {
            primary.update(cx, |st, _| st.stop_services());
        }
    }
    should_close
}

/// While a restore is half done, the library is not in its place. Opening it finishes the restore.
fn is_library(path: &Path) -> bool {
    path.is_file() || AppState::is_half_restored(&path.to_string_lossy())
}

fn resolve_default_db_path_in(
    explicit: Option<String>,
    demo: bool,
    env_paths: [Option<String>; 2],
    data_dir: &Path,
    config_dir: &Path,
    setting_dir: &Path,
    older_config_dir: Option<&Path>,
) -> Option<String> {
    if demo {
        return None;
    }
    if let Some(path) = explicit.filter(|p| !p.trim().is_empty()) {
        return Some(path);
    }
    // Environment overrides (`ZN_DB`, then `ZN_LIBRARY`) and the saved choice are authoritative,
    // even if the file is gone: do not silently open a different library. No library then shows
    // the first-run page instead.
    if let Some(path) = env_paths
        .into_iter()
        .flatten()
        .find(|p| !p.trim().is_empty())
    {
        return is_library(Path::new(&path)).then_some(path);
    }
    if let Some(path) = library_pointer_path(setting_dir) {
        return is_library(&path).then(|| path.to_string_lossy().into_owned());
    }
    [Some(data_dir), Some(config_dir), older_config_dir]
        .into_iter()
        .flatten()
        .map(|dir| dir.join("library.sqlite"))
        // The default place a new library is created in (`fresh_library_path`).
        .chain(std::iter::once(
            data_dir.join("zotero-next").join("library.sqlite"),
        ))
        .find(|path| is_library(path))
        .map(|path| path.to_string_lossy().into_owned())
}

/// The library chosen in the first-run page or in Settings > Files: the shared setting
/// (`<settings_dir>/library.json`, read by the Word add-in too) points at it. A relative
/// path resolves against `settings_dir`. The caller checks whether it is a file.
fn library_pointer_path(setting_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(setting_dir.join("library.json")).ok()?;
    let path = zn_base::util::library_location::parse_library_setting(&text)?;
    Some(setting_dir.join(path.trim()))
}

fn resolve_default_db_path(explicit: Option<String>, demo: bool) -> Option<String> {
    let env_paths = [
        std::env::var("ZN_DB").ok(),
        std::env::var("ZN_LIBRARY").ok(),
    ];
    let data_dir = platform::app_data_dir();
    let config_dir = platform::app_config_dir();
    // The folder the first-run page and Settings save the choice in (core's `settings_file`).
    let setting_dir = PathBuf::from(zn_base::util::library_location::settings_dir(
        &zn_base::util::platform_dirs::DirInput::default(),
    ));
    let older_config_dir = zn_ui_state::backend::platform_config_dir("zotero-next");
    resolve_default_db_path_in(
        explicit,
        demo,
        env_paths,
        &data_dir,
        &config_dir,
        &setting_dir,
        older_config_dir.as_deref(),
    )
}

/// The app's state for the library at `path`. When it cannot be opened or backed up, an empty
/// in-memory state instead, with the reason to show in the window.
fn open_library_state(
    path: Option<String>,
    demo: bool,
    for_picker: bool,
) -> (AppState, Option<StartupError>) {
    let shown = path.clone().unwrap_or_default();
    let opened = if for_picker && !demo {
        AppState::open_for_picker(path)
    } else {
        AppState::open_fast(path, demo)
    };
    match opened {
        Ok(state) => (state, None),
        Err(err) => {
            log::error!("zinc-gpui: could not open the library {shown}: {err:#}");
            let state = AppState::open_fast(Some(":memory:".to_owned()), false)
                .expect("failed to initialize Zinc library state");
            let error = StartupError {
                title: zn_i18n::MsgId::AppDesktopOpenError.english(),
                path: shown,
                reason: format!("{err:#}"),
                offer_backup: true,
            };
            (state, Some(error))
        }
    }
}

/// Keep this process's claim on the library the window shows, and tell a second start where to
/// reach the window.
fn follow_library_claim(
    mut instance: Instance,
    app_state: &gpui::Entity<AppState>,
    cx: &mut App,
) {
    let mut follow = move |state: &gpui::Entity<AppState>, cx: &mut App| {
        let st = state.read(cx);
        match instance.follow(&st.db_path, st.service_status.api_port) {
            Ok(true) => {}
            Ok(false) => state.update(cx, |st, cx| {
                st.toast(
                    zn_i18n::t(zn_i18n::MsgId::AppDesktopAnotherWindowToast).as_ref(),
                    Some(zn_i18n::t(zn_i18n::MsgId::AppDesktopAnotherWindowDetail).to_string()),
                    ToastKind::Error,
                    cx,
                );
            }),
            Err(err) => log::warn!("zinc-gpui: could not mark the library as open: {err}"),
        }
    };
    follow(app_state, cx);
    cx.observe(app_state, move |state, cx| follow(&state, cx))
        .detach();
}

#[cfg(all(feature = "velopack", windows))]
mod velopack_hooks {
    use std::io::Write as _;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use zn_engine_ctl::terminal_command::remove_from_user_path;

    /// Win32 `CREATE_NO_WINDOW`: prevents console windows from flashing during silent hooks.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ZINC_PROTOCOL_KEY: &str = r"HKCU\Software\Classes\zinc";
    const LEGACY_UNINSTALL_KEY: &str =
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Zinc";

    // Setup gives a hook 30 seconds and calls anything else a partial install, so the hooks do
    // only what cannot wait. The Word add-in and browser connector are set up by the app's first
    // start (`velopack_finish_setup`), where a slow or failing step costs nobody the install.

    pub(super) fn velopack_windows_after_install() {
        setup_log("install hook: started");
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(exe_dir) = exe.parent() else {
            return;
        };
        // Migrate a legacy NSIS installation here: Setup overwrites its uninstall entry right
        // after this hook, and its uninstaller removes the `zinc:` handler registered below.
        migrate_legacy_nsis_install(exe_dir);
        register_zinc_url_protocol(&exe);
        crate::win_native::notify_shell_icon_change();
        setup_log("install hook: finished");
    }

    pub(super) fn velopack_windows_after_update() {
        setup_log("update hook: started");
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        register_zinc_url_protocol(&exe);
        crate::win_native::notify_shell_icon_change();
        // The updated app itself can start much later.
        zn_updater::update_marker::clear();
        setup_log("update hook: finished");
    }

    pub(super) fn velopack_windows_before_uninstall() {
        setup_log("uninstall hook: started");
        delete_zinc_url_protocol();
        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            match remove_from_user_path(&exe_dir.join("bin")) {
                Ok(true) => setup_log("took the zinc command off PATH"),
                Ok(false) => {}
                Err(err) => setup_log(&format!("could not take the zinc command off PATH: {err}")),
            }
            run_installer_helper(exe_dir, "PreUninstall");
        }
        setup_log("uninstall hook: finished");
    }

    /// Once per installed version, in the background: register the Word add-in and the browser
    /// connector. Does nothing for a portable or development copy.
    pub(super) fn velopack_finish_setup() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(exe_dir) = exe.parent().map(Path::to_path_buf) else {
            return;
        };
        let Some(root) = exe_dir.parent() else {
            return;
        };
        if !root.join("Update.exe").is_file() || root.join(".portable").exists() {
            return;
        }
        // An update replaces the whole folder, and this file with it.
        let done = exe_dir.join("installer").join("setup-done");
        if done.exists() {
            return;
        }
        std::thread::spawn(move || {
            // Written after any finished run: a step this computer cannot do (reported in the
            // log) is not retried at every start. Settings > Integrations can retry it.
            if run_installer_helper(&exe_dir, "PostInstall")
                && let Err(err) = std::fs::write(&done, b"")
            {
                setup_log(&format!("could not write {}: {err}", done.display()));
            }
            crate::win_native::notify_shell_icon_change();
        });
    }

    /// `%LOCALAPPDATA%\velopack\zinc-setup.log`, beside Setup's own log.
    fn open_setup_log() -> Option<std::fs::File> {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("velopack");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("zinc-setup.log");
        let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024);
        std::fs::OpenOptions::new()
            .create(true)
            .append(!full)
            .write(true)
            .truncate(full)
            .open(path)
            .ok()
    }

    fn setup_log(line: &str) {
        let Some(mut file) = open_setup_log() else {
            return;
        };
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{seconds} [{}] {line}", env!("CARGO_PKG_VERSION"));
    }

    fn run_reg_quiet(args: &[&str]) {
        let status = Command::new("reg.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args(args)
            .status();
        if !status.as_ref().is_ok_and(|s| s.success()) {
            setup_log(&format!("reg.exe {args:?} failed: {status:?}"));
        }
    }

    fn register_zinc_url_protocol(exe: &Path) {
        let exe_str = exe.to_string_lossy();
        let icon_value = format!("\"{exe_str}\",0");
        let open_command = format!("\"{exe_str}\" \"%1\"");

        run_reg_quiet(&[
            "add",
            ZINC_PROTOCOL_KEY,
            "/ve",
            "/t",
            "REG_SZ",
            "/d",
            "URL:Zinc Protocol",
            "/f",
        ]);
        run_reg_quiet(&[
            "add",
            ZINC_PROTOCOL_KEY,
            "/v",
            "URL Protocol",
            "/t",
            "REG_SZ",
            "/d",
            "",
            "/f",
        ]);
        run_reg_quiet(&[
            "add",
            r"HKCU\Software\Classes\zinc\DefaultIcon",
            "/ve",
            "/t",
            "REG_SZ",
            "/d",
            &icon_value,
            "/f",
        ]);
        run_reg_quiet(&[
            "add",
            r"HKCU\Software\Classes\zinc\shell\open\command",
            "/ve",
            "/t",
            "REG_SZ",
            "/d",
            &open_command,
            "/f",
        ]);
    }

    fn delete_zinc_url_protocol() {
        run_reg_quiet(&["delete", ZINC_PROTOCOL_KEY, "/f"]);
    }

    /// Whether the helper ran to its end. What it prints goes to the setup log.
    fn run_installer_helper(exe_dir: &Path, action: &str) -> bool {
        let helper = exe_dir
            .join("installer")
            .join("zinc-installer-helper.ps1");
        if !helper.is_file() {
            return false;
        }
        setup_log(&format!("{action}: started"));
        let output = || open_setup_log().map_or_else(Stdio::null, Stdio::from);
        let mut cmd = Command::new("powershell.exe");
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(output())
            .stderr(output())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]);
        cmd.arg(&helper);
        cmd.args(["-Action", action, "-InstallDir"]);
        cmd.arg(exe_dir);
        cmd.arg("-Silent");
        let status = cmd.status();
        setup_log(&format!("{action}: ended with {status:?}"));
        status.is_ok()
    }

    fn query_reg_value(key: &str, value_name: &str) -> Option<String> {
        let output = Command::new("reg.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .args(["query", key, "/v", value_name])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_reg_query_value(&stdout, value_name)
    }

    fn parse_reg_query_value(output: &str, value_name: &str) -> Option<String> {
        for line in output.lines() {
            let trimmed = line.trim();
            let Some(prefix) = trimmed.get(..value_name.len()) else {
                continue;
            };
            if !prefix.eq_ignore_ascii_case(value_name) {
                continue;
            }
            let rest = &trimmed[value_name.len()..];
            if !rest.starts_with(char::is_whitespace) {
                continue;
            }
            let rest = rest.trim_start();
            let after_type = rest
                .split_once(char::is_whitespace)
                .map(|(_, val)| val.trim())?;
            if !after_type.is_empty() {
                return Some(after_type.to_owned());
            }
        }
        None
    }

    fn normalize_windows_dir(path: &Path) -> String {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let raw = resolved.to_string_lossy();
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        stripped
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_owned()
    }

    fn migrate_legacy_nsis_install(current_exe_dir: &Path) {
        let Some(install_location) = query_reg_value(LEGACY_UNINSTALL_KEY, "InstallLocation")
        else {
            return;
        };
        let quiet_uninstall = query_reg_value(LEGACY_UNINSTALL_KEY, "QuietUninstallString");
        // Never invoke Velopack's own Update.exe if the uninstall entry already belongs to Velopack.
        if quiet_uninstall
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("update.exe"))
        {
            return;
        }

        let legacy_dir = PathBuf::from(install_location.trim().trim_matches('"'));
        let legacy_norm = normalize_windows_dir(&legacy_dir);
        let current_norm = normalize_windows_dir(current_exe_dir);
        if legacy_norm.is_empty() || legacy_norm.eq_ignore_ascii_case(&current_norm) {
            return;
        }
        if let Some(velopack_root) = current_exe_dir.parent()
            && legacy_norm.eq_ignore_ascii_case(&normalize_windows_dir(velopack_root))
        {
            return;
        }

        let uninstaller = legacy_dir.join("uninstall.exe");
        if !uninstaller.is_file() {
            return;
        }

        // Run the legacy NSIS uninstaller silently WITHOUT `/REMOVEDATA`, so SQLite libraries,
        // `storage/`, `library.json`, and settings are never touched. Passing `_?=` last (unquoted,
        // per NSIS rules) makes it wait synchronously before we register the new install.
        let mut cmd = Command::new(&uninstaller);
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let dir_arg = legacy_dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_owned();
        if !dir_arg.is_empty() && !dir_arg.contains(['"', '\r', '\n']) {
            cmd.raw_arg(format!("/S _?={dir_arg}"));
        } else {
            cmd.arg("/S");
        }
        let _ = cmd.status();
        // When run with `_?=`, NSIS cannot delete its own `uninstall.exe`; clean up the binary
        // and remove the legacy folder only if it is now empty.
        let _ = std::fs::remove_file(&uninstaller);
        let _ = std::fs::remove_dir(&legacy_dir);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parse_reg_query_extracts_install_location_and_quiet_uninstall() {
            let sample = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Zinc\r\n    InstallLocation    REG_SZ    C:\\Users\\Alice Smith\\AppData\\Local\\Programs\\Zinc\r\n    QuietUninstallString    REG_SZ    \"C:\\Users\\Alice Smith\\AppData\\Local\\Programs\\Zinc\\uninstall.exe\" /S\r\n";
            assert_eq!(
                parse_reg_query_value(sample, "InstallLocation").as_deref(),
                Some(r"C:\Users\Alice Smith\AppData\Local\Programs\Zinc")
            );
            assert_eq!(
                parse_reg_query_value(sample, "QuietUninstallString").as_deref(),
                Some(r#""C:\Users\Alice Smith\AppData\Local\Programs\Zinc\uninstall.exe" /S"#)
            );
            assert_eq!(parse_reg_query_value(sample, "MissingValue"), None);
        }

        #[test]
        fn normalize_windows_dir_strips_extended_prefix_and_trailing_slashes() {
            assert_eq!(
                normalize_windows_dir(Path::new(r"\\?\C:\Users\Alice\Programs\Zinc\")),
                r"C:\Users\Alice\Programs\Zinc"
            );
            assert_eq!(
                normalize_windows_dir(Path::new("C:/Users/Alice/Programs/Zinc/")),
                r"C:\Users\Alice\Programs\Zinc"
            );
        }
    }
}

#[cfg(all(feature = "velopack", windows))]
use velopack_hooks::{
    velopack_finish_setup, velopack_windows_after_install, velopack_windows_after_update,
    velopack_windows_before_uninstall,
};

struct StartupLaunchContext {
    launch: LaunchArgs,
    is_automation: bool,
    first_run: bool,
    instance: Option<Instance>,
    explicit_quit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    had_prev_crash: bool,
    started_at: std::time::Instant,
    /// The app `--cite-picker` was called from.
    source_app: Option<String>,
    first_picture_drawn: Option<extern "C" fn()>,
    /// `zinc://` links to open: the one Zinc was started with, and those macOS sends later.
    links: std::sync::Arc<LinkInbox>,
    /// `zinc-bench` presses the keys, see [`crate::scripted`].
    scripted: bool,
}

/// Logs how long ago the user started Zinc. Unlike the other marks, this counts loading the program.
fn trace_since_click(step: &str) {
    #[cfg(windows)]
    if let Some((wall, work)) = win_native::since_click() {
        telemetry::trace_mark("since_click", &format!("{step} {wall}ms work={work}ms"));
    }
    #[cfg(not(windows))]
    let _ = step;
}

/// Ends the start when `window` asks for its second frame: the first one is on screen then.
fn tell_first_picture(
    window: gpui::AnyWindowHandle,
    drawn: Option<extern "C" fn()>,
    cx: &mut App,
) {
    // Fails only when the window is already gone.
    window
        .update(cx, |_, window, _| {
            window.on_next_frame(move |_, _| {
                #[cfg(windows)]
                win_native::end_start_priority();
                zn_ui_state::first_picture::shown();
                trace_since_click("first_picture");
                if let Some(drawn) = drawn {
                    drawn();
                }
            });
        })
        .ok();
}

fn load_initial_upgrade_theme(
    mode_override: Option<ThemeMode>,
    system_dark: bool,
) -> (
    zn_ui_theme::ThemeTokens,
    zn_ui_theme::FontChoice,
    zn_ui_theme::TitleFontChoice,
) {
    let prefs = zn_ui_state::backend::prefs_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str::<zn_ui_state::PersistedPrefs>(&raw).ok())
        .unwrap_or_default();
    if prefs.ui_locale.is_some() {
        if let Some(dir) = zn_wasm_runtime::plugins::default_user_plugins_dir() {
            if dir.is_dir() {
                let _ = zn_wasm_runtime::plugins::load_enabled_language_packs_from_dir(&dir);
            }
        }
    }
    // Keeps prompt and upgrade windows in English when no language was explicitly chosen, while
    // respecting an explicit saved choice (`"system"` or a locale tag).
    zn_i18n::init_from_os(prefs.ui_locale.as_deref());
    let mode = mode_override.unwrap_or(prefs.theme_mode);
    let appearance = zn_ui_theme::ThemeAppearance {
        base_palette: prefs.base_palette,
        contrast: prefs.contrast_level,
        corners: prefs.corner_style,
        title_font: prefs.title_font,
        card_surface: prefs.card_surface,
        section_header: prefs.section_header,
        item_header: prefs.item_header_style,
        journal_color: prefs.journal_color_style,
        custom_journal: prefs.custom_journal,
        custom_theme: prefs.custom_theme,
    };
    let tokens = zn_ui_theme::ThemeTokens::build_with_appearance(
        mode,
        system_dark,
        prefs.color_scheme,
        &prefs.custom_accent,
        prefs.font_choice,
        prefs.base_font_size,
        appearance,
    );
    (tokens, prefs.font_choice, prefs.title_font)
}

fn apply_launch_state_overrides(
    st: &mut AppState,
    launch: &LaunchArgs,
    first_run: bool,
    startup_error: Option<&StartupError>,
    bib_open_error: Option<(PathBuf, String)>,
    cx: &mut gpui::Context<AppState>,
) {
    // Initialise UI language from saved preference or OS language list.
    st.init_ui_locale_from_os(cx);
    // Nothing added to the stand-in state would survive, so nothing may be added.
    if startup_error.is_some() {
        st.library_read_only = true;
        st.library_read_only_reason =
            Some(zn_i18n::t(zn_i18n::MsgId::AppDesktopNoLibraryOpen).to_string());
    }
    if let Some((bib_path, err)) = bib_open_error {
        st.toast(
            zn_ui_theme::tr(zn_i18n::MsgId::AppDesktopOpenBibErr),
            Some(format!("{}: {err}", bib_path.display())),
            ToastKind::Error,
            cx,
        );
    }
    if first_run {
        st.open_dialog = Some(ActiveDialog::FirstRun);
    }
    if let Some(m) = launch.mode {
        st.theme_mode = m;
    }
    if let Some(v) = launch.initial_view {
        st.view_mode = v;
    }
    if launch.reading_view {
        st.reader_open_reading_view = true;
    }
    if launch.demo && launch.demo_styled {
        st.collection_styles.pin("COL00001");
        st.collection_styles.pin("COL00003");
        st.collection_styles.set_color("COL00001", Some("blue"));
        st.collection_styles.set_icon("COL00001", Some("microscope"));
        st.collection_styles.set_color("COL00002", Some("green"));
        st.collection_styles
            .set_icon("COL00002", Some("flask-conical"));
        st.collection_styles.set_color("COL00003", Some("violet"));
        st.collection_styles.set_icon("COL00003", Some("zap"));
        st.collection_styles.set_color("COL00004", Some("amber"));
        st.collection_styles.set_icon("COL00004", Some("bookmark"));
    }
}

fn finish_startup_with_state(
    ctx: StartupLaunchContext,
    app_state: gpui::Entity<AppState>,
    startup_error: Option<StartupError>,
    warm_open: bool,
    on_first_window: Box<dyn FnOnce(&mut App)>,
    cx: &mut App,
) {
    let StartupLaunchContext {
        launch,
        is_automation,
        first_run,
        instance,
        explicit_quit,
        had_prev_crash,
        started_at,
        source_app,
        first_picture_drawn,
        links,
        scripted,
    } = ctx;

    // Register only the bundled fonts needed for the active UI font choice + heading
    // font + lightweight RTL fallbacks; secondary UI and reading fonts load on demand.
    {
        let (initial_font_choice, initial_title_font) = {
            let s = app_state.read(cx);
            (s.font_choice, s.title_font)
        };
        let _span = telemetry::TraceSpan::start("fonts_register", "");
        register_initial_bundled_fonts(cx, initial_font_choice);
        let ui_sans = gpui::SharedString::from(initial_font_choice.family());
        let title_family = initial_title_font.font_family(&ui_sans);
        zn_ui_theme::ensure_font_family_loaded(cx, title_family.as_ref());
    }
    telemetry::trace_mark("fonts_ready", "");
    trace_since_click("fonts_ready");

    // Ask the system for light or dark now: a window opened first would draw its first picture in
    // the light theme.
    let appearance = cx.window_appearance();
    app_state.update(cx, |state, cx| state.set_system_appearance(appearance, cx));

    // Initialize global Quiet Paper theme tokens
    let initial_theme = app_state.read(cx).build_theme_tokens();
    cx.set_global(initial_theme);
    register_library_menu_actions(cx, &app_state);
    if let Some(instance) = instance {
        follow_library_claim(instance, &app_state, cx);
    }
    // The picker, sidebar and dialog modes need a library; without one the main window
    // opens and says why.
    let has_library = !first_run && startup_error.is_none();

    // Standalone Universal Floating Citation Picker mode (`--cite-picker`):
    // Triggered via CLI / OS shortcut when no Zinc GUI is currently running. Opens ONLY
    // the frosted-translucent floating citation picker in Universal mode (never lifts or
    // opens the main library window!) and exits cleanly once the user copies or dismisses.
    if launch.cite_picker && has_library {
        app_state.update(cx, |st, cx| {
            st.suppress_startup_connector_prompt();
            st.set_rich_clipboard_writer(std::sync::Arc::new(
                zn_clipboard::write_plain_and_html,
            ));
            st.set_rich_clipboard_reader(std::sync::Arc::new(
                zn_clipboard::read_plain_and_html,
            ));
            st.set_system_paste_fn(std::sync::Arc::new(
                crate::paste_into_previous_window,
            ));
            st.set_foreground_app_fn(std::sync::Arc::new(move || source_app.clone()));
            st.open_universal_cite_picker(cx);
        });
        // Insert closes the window first, so that the writing app has the focus for the paste.
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        let shortcuts = app_state.read(cx).shortcuts.clone();
        crate::apply_app_shortcuts(cx, &shortcuts);

        let state_poll = app_state.clone();
        let quit_flag = explicit_quit.clone();
        crate::open_integration_dialog_window(
            app_state.clone(),
            zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND,
            Some(explicit_quit.clone()),
            cx,
            move |opened, cx| {
                let dialog_win =
                    opened.expect("failed to open Zinc universal citation picker window");
                let mut was_pinned = state_poll.read(cx).universal_picker_pinned;
                win_native::apply_window_icon();
                sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());

                cx.spawn(async move |cx| {
                    let mut window_closed = false;
                    // Changing the pin replaces the window; `swap` keeps that open going.
                    let dialog_win = std::rc::Rc::new(std::cell::Cell::new(dialog_win));
                    let swapping = std::rc::Rc::new(std::cell::Cell::new(false));
                    let mut swap: Option<gpui::Task<()>> = None;
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(60))
                            .await;
                        let should_exit = cx.update(|cx| {
                            zn_ui_theme::hot_call(|| {
                                state_poll.update(cx, |st, cx| st.poll_picker(cx));
                                let (still_open, now_pinned, want_edge_sidebar, pasting, db_path) = {
                                    let st = state_poll.read(cx);
                                    (
                                        matches!(
                                            st.open_dialog,
                                            Some(ActiveDialog::IntegrationDialog(_))
                                        ),
                                        st.universal_picker_pinned,
                                        st.edge_cite_sidebar_open,
                                        st.has_pending_paste(),
                                        st.db_path.clone(),
                                    )
                                };
                                if want_edge_sidebar || !still_open {
                                    if !window_closed {
                                        window_closed = true;
                                        drop(swap.take());
                                        let _ = dialog_win.get().update(cx, |_, win, cx| {
                                            win.on_window_should_close(cx, |_, _| true);
                                            win.remove_window();
                                        });
                                        // macOS keeps Zinc in front, even without a window.
                                        #[cfg(target_os = "macos")]
                                        cx.hide();
                                    }
                                    if pasting {
                                        return false;
                                    }
                                    if want_edge_sidebar {
                                        state_poll.update(cx, |st, _| st.stop_services());
                                        // The new process reads that it is at the side now.
                                        zn_ui_state::backend::flush_saved_prefs();
                                        let trimmed = db_path.trim();
                                        let db_opt = (!trimmed.is_empty() && trimmed != ":memory:")
                                            .then_some(trimmed);
                                        if let Ok(exe) = std::env::current_exe()
                                            && let Err(err) =
                                                zn_engine_ctl::zotero_compat::spawn_cite_picker(&exe, db_opt)
                                        {
                                            log::warn!(
                                                "zinc-gpui --cite-picker: failed to spawn edge sidebar on dock: {err}"
                                            );
                                        }
                                    }
                                    quit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                                    telemetry::mark_clean_exit();
                                    cx.quit();
                                    true
                                } else {
                                    if now_pinned != was_pinned && !swapping.get() {
                                        was_pinned = now_pinned;
                                        if cfg!(target_os = "windows") {
                                            win_native::set_window_topmost_by_title(
                                                "Zinc — ",
                                                now_pinned,
                                            );
                                        } else {
                                            let existing_view = dialog_win
                                                .get()
                                                .update(cx, |_view, win, cx| {
                                                    win.on_window_should_close(cx, |_, _| true);
                                                    win.remove_window();
                                                    cx.entity()
                                                })
                                                .ok();
                                            swapping.set(true);
                                            let dialog_win = dialog_win.clone();
                                            let swapping = swapping.clone();
                                            swap = Some(
                                                crate::open_integration_dialog_window_with_view(
                                                    state_poll.clone(),
                                                    zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND,
                                                    Some(quit_flag.clone()),
                                                    existing_view,
                                                    cx,
                                                    move |reopened, _| {
                                                        swapping.set(false);
                                                        if let Ok(reopened) = reopened {
                                                            dialog_win.set(reopened);
                                                        }
                                                    },
                                                ),
                                            );
                                        }
                                    }
                                    false
                                }
                            })
                        });
                        if should_exit {
                            break;
                        }
                    }
                })
                .detach();
                on_first_window(cx);
            },
        )
        .detach();
        return;
    }

    // Standalone Right-Edge Citation Tab mode (`--edge-sidebar`):
    // Keeps the docked right-edge pull tab and resizable slide-out citation sidebar running
    // cleanly alongside the headless `--serve` daemon without opening the main library
    // window. Exits automatically when the user hides the edge tab or launches the full
    // Zinc desktop app (which takes over owning the edge tab).
    if launch.edge_sidebar && has_library {
        launch_standalone_edge_sidebar(
            app_state,
            explicit_quit,
            !launch.demo && !is_automation,
            on_first_window,
            cx,
        );
        return;
    }

    // Standalone floating picker mode (`--focus-dialog`): woken on demand by the
    // headless `--serve` background daemon when WordCraft / LibreOffice / Word requests a
    // citation or Document Preferences. Opens ONLY the compact floating dialog window
    // (never the main desktop library) and exits cleanly once the interaction finishes,
    // leaving `--serve` running quietly in the background.
    if launch.focus_dialog && has_library {
        app_state.update(cx, |st, _| {
            st.suppress_startup_connector_prompt();
            st.show_daemon_dialogs();
        });
        let shortcuts = app_state.read(cx).shortcuts.clone();
        crate::apply_app_shortcuts(cx, &shortcuts);
        let api_port = zn_engine_ctl::configured_api_port();
        let initial_remote = zn_engine_ctl::zotero_compat::poll_remote_daemon_dialog(api_port);
        let initial_kind = initial_remote
            .as_ref()
            .map(|d| d.kind.clone())
            .unwrap_or_else(|| "citation".to_owned());
        if let Some(dlg) = initial_remote {
            app_state.update(cx, |st, cx| {
                st.set_remote_integration_dialog(dlg, cx);
            });
        }

        let state_poll = app_state.clone();
        let quit_flag = explicit_quit.clone();
        crate::open_integration_dialog_window(
            app_state.clone(),
            &initial_kind.clone(),
            Some(explicit_quit.clone()),
            cx,
            move |opened, cx| {
                let dialog_win =
                    opened.expect("failed to open Zinc floating citation dialog window");
                win_native::apply_window_icon();
                sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());

                cx.spawn(async move |cx| {
                    let mut saw_dialog = cx.update(|cx| {
                        matches!(
                            state_poll.read(cx).open_dialog,
                            Some(ActiveDialog::IntegrationDialog(_))
                        )
                    });
                    let mut last_id: Option<String> =
                        cx.update(|cx| match &state_poll.read(cx).open_dialog {
                            Some(ActiveDialog::IntegrationDialog(p)) => Some(p.id.clone()),
                            _ => None,
                        });
                    let mut last_kind: Option<String> =
                        if saw_dialog { Some(initial_kind) } else { None };
                    let mut idle_since: Option<std::time::Instant> = None;

                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(60))
                            .await;
                        let should_exit = cx.update(|cx| {
                            zn_ui_theme::hot_call(|| {
                                state_poll.update(cx, |st, cx| st.poll_service_events(cx));
                                let current = match state_poll.read(cx).open_dialog.clone() {
                                    Some(ActiveDialog::IntegrationDialog(p)) => Some(p),
                                    _ => None,
                                };
                                if let Some(pending) = current {
                                    saw_dialog = true;
                                    idle_since = None;
                                    let changed = last_id.as_deref() != Some(pending.id.as_str());
                                    let kind_changed =
                                        last_kind.as_deref() != Some(pending.kind.as_str());
                                    if changed {
                                        last_id = Some(pending.id.clone());
                                        last_kind = Some(pending.kind.clone());
                                        let editing_existing = pending
                                            .payload
                                            .get("items")
                                            .and_then(serde_json::Value::as_array)
                                            .is_some_and(|items| !items.is_empty());
                                        let is_note = pending
                                            .payload
                                            .get("isNote")
                                            .and_then(serde_json::Value::as_bool)
                                            .unwrap_or(false);
                                        let _ = dialog_win.update(cx, |view, win, cx| {
                                            let (_, w, h) =
                                                zn_ui_chrome::integration_dialog_window_spec(
                                                    &pending.kind,
                                                    editing_existing,
                                                    is_note,
                                                );
                                            let title =
                                                zn_ui_chrome::integration_dialog_window_title(
                                                    &pending.kind,
                                                    editing_existing,
                                                    is_note,
                                                );
                                            win.set_window_title(title.as_ref());
                                            if kind_changed || pending.kind == "citation" {
                                                win.resize(size(px(w), px(h)));
                                            }
                                            let fh = view.input_focus_handle(cx);
                                            win.focus(&fh, cx);
                                            win.activate_window();
                                            cx.activate(true);
                                            cx.notify();
                                        });
                                        win_native::force_show_and_lift_title("Zinc — ", false);
                                    }
                                    false
                                } else {
                                    let now = std::time::Instant::now();
                                    let since = *idle_since.get_or_insert(now);
                                    let timeout_ms = if !saw_dialog {
                                        5_000
                                    } else if last_kind.as_deref() == Some("prefs") {
                                        1_200
                                    } else {
                                        250
                                    };
                                    if now.duration_since(since)
                                        >= std::time::Duration::from_millis(timeout_ms)
                                    {
                                        let _ = dialog_win.update(cx, |_, win, _| {
                                            win.remove_window();
                                        });
                                        quit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                                        telemetry::mark_clean_exit();
                                        cx.quit();
                                        true
                                    } else {
                                        false
                                    }
                                }
                            })
                        });
                        if should_exit {
                            break;
                        }
                    }
                })
                .detach();
                on_first_window(cx);
            },
        )
        .detach();
        return;
    }

    let main_window_stays = startup_error.is_none()
        && !window_frame_disabled(
            launch.demo,
            std::env::var("ZN_AUTOMATION").ok().as_deref(),
        );
    if startup_error.is_none() {
        app_state.update(cx, |s, cx| s.read_files_after_restore(cx));
    }
    let (session_db_path, session_reopen_tabs) = {
        let st = app_state.read(cx);
        (st.db_path.clone(), st.reopen_tabs)
    };
    let saved_session = (main_window_stays && session_reopen_tabs)
        .then(|| zn_ui_state::backend::read_saved_session(&session_db_path))
        .flatten();
    if main_window_stays
        && launch.width.is_none()
        && launch.height.is_none()
        && let Some(frame) = saved_session
            .as_ref()
            .and_then(|s| s.windows.first())
            .and_then(|w| w.frame.clone())
    {
        app_state.update(cx, |st, _| st.window_frame = Some(frame));
    }
    crate::window_session::init(
        session_db_path,
        main_window_stays,
        Some(explicit_quit.clone()),
        cx,
    );

    // Apply initial tab selection if requested via CLI
    let initial_tab = if launch.open_reader {
        "reader"
    } else {
        launch.initial_tab.as_str()
    };
    match initial_tab {
        "settings" => {
            app_state.update(cx, |s, cx| s.open_settings(Some("appearance"), cx));
        }
        "reader" => {
            app_state.update(cx, |s, cx| {
                let first_att = s.items.iter().find_map(|it| {
                    it.primary_attachment
                        .as_ref()
                        .map(|a| (a.key.clone(), it.title.clone(), it.key.clone()))
                });
                if let Some((att_key, title, item_key)) = first_att {
                    s.open_attachment_tab(&att_key, &title, &item_key, cx);
                } else {
                    s.open_attachment_tab("DEMO_PDF", "Sample Paper", "ITEM0001", cx);
                }
            });
        }
        _ => {}
    }

    if !launch.demo
        && !is_automation
        && has_library
        && !launch.cite_picker
        && !launch.edge_sidebar
        && !launch.focus_dialog
    {
        app_state.update(cx, |st, cx| {
            st.check_and_show_whats_new_on_startup(first_run, cx);
        });
    }

    let main_setup = MainWindowSetup {
        app_state: app_state.clone(),
        explicit_quit: explicit_quit.clone(),
        // Reopen where the window was last time, unless this is the demo library or an
        // automated run (`ZN_AUTOMATION`).
        // A stand-in state must not overwrite the saved frame.
        remember_frame: main_window_stays,
        width: launch.width,
        height: launch.height,
        allow_background_handoff: !launch.demo && !is_automation && startup_error.is_none(),
    };

    let initial_tray = if launch.tray && !launch.demo && !is_automation {
        let initial_status = crate::tray::TrayStatus {
            zotero_port_active: false,
            word_port_active: false,
            tooltip: crate::tray::format_tray_tooltip(false, false),
        };
        match crate::tray::SystemTrayHandle::start(initial_status, app_state.read(cx).window_news()) {
            Ok(handle) if handle.is_active() => Some(handle),
            Ok(mut handle) => {
                handle.stop();
                None
            }
            Err(err) => {
                log::debug!(
                    "zinc-gpui --tray: system tray unavailable ({err}); opening window"
                );
                None
            }
        }
    } else {
        None
    };
    let started_in_tray = initial_tray.is_some() && !launch.focus_dialog;
    let restore_guard_held = main_window_stays && saved_session.is_some();
    if restore_guard_held {
        crate::window_session::begin_restore(cx);
    }

    cx.set_global(crate::last_sync::LastSync::new(app_state.clone(), explicit_quit.clone()));
    let app_state_view = app_state.clone();
    let explicit_quit_view = explicit_quit.clone();
    let setup = main_setup.clone();
    open_main_window(
        &setup,
        !started_in_tray,
        move |_window, cx| {
            cx.new(|cx| {
                let mut app = ZincApp::new(app_state_view, cx);
                app.set_explicit_quit_flag(explicit_quit_view);
                if let Some(error) = startup_error {
                    app.show_startup_error(error, cx);
                }
                if let Some(tray) = initial_tray {
                    app.install_initial_tray(tray, true);
                }
                app
            })
        },
        cx,
        move |opened, cx| {
            let (window, (win_w, win_h)) = opened.expect("failed to open Zinc GPUI window");
            if main_window_stays {
                // Start restoring saved tabs and secondary windows only after window 0 is
                // registered so window 0 is always at index 0 in `WindowSession`.
                crate::window_session::restore_after_first_picture(
                    &app_state,
                    saved_session,
                    had_prev_crash,
                    started_in_tray,
                    restore_guard_held,
                    cx,
                );
            }
            // The window that shows the library now; on macOS clicking the Dock icon replaces it
            // after it was closed (`reopen_main_window`), and the poll loop below follows it.
            let main_window = std::rc::Rc::new(std::cell::Cell::new(window));
            if let Ok(view) = window.update(cx, |_view, _window, cx| cx.entity()) {
                // Any main window counts, also further ones, in whichever order they open
                // and close, and while they are still opening.
                let state = app_state.downgrade();
                let count_windows = move |cx: &mut App| {
                    let open = open_main_window_count(cx);
                    let _ = state.update(cx, |s, _| s.set_main_windows(open, None));
                };
                let count = count_windows.clone();
                cx.on_window_closed(move |cx, _| count(cx)).detach();
                let count = count_windows.clone();
                cx.observe_global::<OpeningMainWindows>(count).detach();
                cx.observe_new(move |_: &mut ZincApp, _, cx| cx.defer(count_windows.clone()))
                    .detach();
                cx.set_global(MainWindow {
                    setup: main_setup,
                    view,
                    handle: main_window.clone(),
                    reopening: None,
                });
            }
            let state = app_state.clone();
            cx.spawn(async move |cx| {
                loop {
                    let links = links.take().await;
                    cx.update(|cx| {
                        // On a Mac the window may be closed.
                        reopen_main_window(cx);
                        state.update(cx, |s, cx| {
                            for link in links {
                                s.open_zinc_link(&link, cx);
                            }
                        });
                    });
                }
            })
            .detach();

            // Wire live `subsecond` hot-reload handler via an atomic generation counter
            // polled lightly on GPUI's foreground executor so patches trigger immediate repaints.
            // Disabled in release builds where `subsecond` hot-patching is inactive, avoiding
            // a 12.5 Hz idle wakeup loop.
            #[cfg(all(debug_assertions, feature = "hot-reload"))]
            {
                let patch_gen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                let patch_gen_bg = patch_gen.clone();
                register_hot_reload_handler(move || {
                    patch_gen_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                });
                cx.spawn(async move |cx| {
                    let mut seen = 0u64;
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(80))
                            .await;
                        let cur = patch_gen.load(std::sync::atomic::Ordering::SeqCst);
                        if cur != seen {
                            seen = cur;
                            let _ = cx.update(|cx| cx.refresh_windows());
                        }
                    }
                })
                .detach();
            }

            // On Windows, `cx.activate(true)` is a no-op; explicitly activate + lift the HWND,
            // apply native DWM titlebar/border colors and `.ico` app icon.
            if started_in_tray {
                let _span = telemetry::TraceSpan::start("window_activate_lift", "tray")
                    .with_slow_warn(std::time::Duration::from_millis(100));
                let _ = window.update(cx, |_view, window, cx| {
                    window.minimize_window();
                    let open = open_main_window_count(cx);
                    app_state.update(cx, |st, _| st.set_main_windows(open, Some(true)));
                });
                win_native::apply_window_icon();
                sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
            } else {
                {
                    let _span = telemetry::TraceSpan::start("window_activate_lift", "")
                        .with_slow_warn(std::time::Duration::from_millis(100));
                    let _ = window.update(cx, |view, window, cx| {
                        let fh = view.focus_handle(cx);
                        window.focus(&fh, cx);
                        window.activate_window();
                        cx.activate(true);
                    });
                    win_native::force_show_and_lift(launch.focus_dialog);
                    win_native::apply_window_icon();
                    sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                }

                let focus_dialog = launch.focus_dialog;
                let win_handle = window;
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(180))
                        .await;
                    let _ = cx.update(|cx| {
                        let _ = win_handle.update(cx, |_view, window, cx| {
                            window.activate_window();
                            if focus_dialog {
                                cx.activate(true);
                            }
                        });
                        win_native::force_show_and_lift(true);
                        win_native::apply_window_icon();
                        sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                    });
                })
                .detach();
            }

            // Pick up background startup hydration, Connector / MCP / Word reveal events, system
            // tray lifecycle / commands and standalone floating word-processor dialogs.
            // `window_check` says how often.
            let state_poll = app_state.clone();
            let window_poll = main_window;
            let app_entity_poll = window
                .update(cx, |_view, _window, cx| cx.entity())
                .expect("ZincApp entity available");
            let scripted_app = app_entity_poll.clone();
            // Mount the docked right-edge citation handle on initial startup when enabled.
            {
                let _span = telemetry::TraceSpan::start("edge_cite_init", "")
                    .with_slow_warn(std::time::Duration::from_millis(100));
                app_entity_poll.update(cx, |view, cx| {
                    view.sync_edge_cite_panel(cx);
                });
            }
            // React immediately to pin/edge-sidebar state changes without waiting for the poll tick.
            let app_entity_obs = app_entity_poll.clone();
            let panel_sync_scheduled = std::rc::Rc::new(std::cell::Cell::new(false));
            let window_check = WindowCheck::new(app_state.read(cx).window_news(), cx);
            let check_obs = window_check.clone();
            let check_scroll = window_check.clone();
            zn_ui_theme::on_scroll_activity(move || check_scroll.used());
            let check_input = window_check.clone();
            cx.observe_input(move || check_input.used()).detach();
            let check_new_win = window_check.clone();
            cx.observe_new(move |app: &mut ZincApp, _, cx| {
                let check_obs = check_new_win.clone();
                cx.observe(&app.state, move |_, _, _| check_obs.used())
                    .detach();
            })
            .detach();
            cx.observe(&app_state, move |_state, cx| {
                check_obs.used();
                if panel_sync_scheduled.replace(true) {
                    return;
                }
                let app_entity = app_entity_obs.clone();
                let scheduled = panel_sync_scheduled.clone();
                cx.defer(move |cx| {
                    scheduled.set(false);
                    zn_ui_theme::hot_call(|| {
                        app_entity.update(cx, |view, cx| {
                            view.sync_integration_dialog_window(cx);
                            view.sync_edge_cite_panel(cx);
                        });
                    });
                });
            })
            .detach();
            let sync_automatically = crate::last_sync::syncs_by_itself();
            let check = move |cx: &mut App| {
                zn_ui_theme::hot_call(|| {
                    state_poll.update(cx, |st, cx| {
                        st.poll_service_events(cx);
                        if sync_automatically {
                            st.poll_automatic_sync(cx);
                        }
                    });
                    let window_closed = window_poll
                        .get()
                        .update(cx, |view, window, cx| {
                            view.poll_desktop_integrations(window, cx);
                        })
                        .is_err();
                    // The Mac app keeps running with its window closed: a request to show Zinc
                    // opens it again.
                    if window_closed
                        && state_poll.update(cx, |st, _| st.take_pending_reveal_activate())
                    {
                        reopen_main_window(cx);
                    }
                    app_entity_poll.update(cx, |view, cx| {
                        view.sync_integration_dialog_window(cx);
                        view.sync_edge_cite_panel(cx);
                    });
                });
                let state = state_poll.read(cx);
                if state.has_pending_startup_work()
                    || app_entity_poll
                        .read(cx)
                        .has_active_integration_dialog_window(cx)
                {
                    Next::Soon
                } else if state.needs_frequent_polls() {
                    Next::Often
                } else {
                    Next::WhenUsed
                }
            };
            window_check.run(check, cx).detach();

            // Warm citeproc-js up for the default citation style once launch work has settled,
            // so the first Copy Citation / Create Bibliography does not wait for it.
            let state_warm = app_state.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let _ = cx.update(|cx| state_warm.update(cx, |st, _| st.prewarm_citations()));
            })
            .detach();

            // Pre-compile Vello GPU compute pipelines in the background shortly after startup so
            // opening the first PDF never stalls on shader compilation.
            zn_ui_reader::gpu_render::allow_pdf_gpu();
            zn_ui_reader::gpu_render::set_pdf_gpu_enabled(app_state.read(cx).effective_pdf_gpu());
            if !launch.demo {
                let state_gpu = app_state.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(800))
                        .await;
                    let enabled = cx.update(|cx| state_gpu.read(cx).effective_pdf_gpu());
                    zn_ui_reader::gpu_render::set_pdf_gpu_enabled(enabled);
                    if enabled {
                        zn_ui_reader::gpu_render::prewarm_pdf_gpu_renderer();
                    }
                })
                .detach();
            }

            if !launch.demo && had_prev_crash {
                app_state.update(cx, |st, cx| {
                    st.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::AppDesktopPrevCrashTitle),
                        Some(zn_i18n::t(zn_i18n::MsgId::AppDesktopPrevCrashDesc).to_string()),
                        ToastKind::Info,
                        cx,
                    );
                });
            }

            let mode_tag = if launch.initial_bib_path.is_some() {
                "bib"
            } else if launch.demo {
                "demo"
            } else {
                "local"
            };
            tell_first_picture(window.into(), first_picture_drawn, cx);
            telemetry::trace_mark(
                "window_ready",
                &format!("{}x{} {mode_tag}", win_w as i32, win_h as i32),
            );
            eprintln!(
                "[zinc-gpui] Window ready ({}x{}, {})",
                win_w as i32,
                win_h as i32,
                if launch.initial_bib_path.is_some() {
                    "standalone .bib"
                } else if launch.demo {
                    "demo library"
                } else {
                    "local library"
                }
            );
            if warm_open {
                let warm_ms = started_at.elapsed().as_millis();
                eprintln!("[zinc-gpui] warm open ready in {warm_ms}ms");
                log::info!("[zinc-gpui] warm open ready in {warm_ms}ms");
                telemetry::trace_mark("warm_open_ready", &format!("{warm_ms}ms"));
            }
            if scripted {
                crate::scripted::start(window.into(), scripted_app, app_state, cx);
            }
            on_first_window(cx);
        },
    )
    .detach();
}

/// Runs Zinc: the desktop app, or the mode its arguments ask for. Call it on the first thread.
///
/// `first_picture_drawn` is called once Zinc's window shows something, for the Windows starter
/// program that covers the wait until then (`zn-starter`).
pub fn run(first_picture_drawn: Option<extern "C" fn()>) {
    let app_started_at = std::time::Instant::now();
    // Velopack must run first so its lifecycle hook flags (`--veloapp-install`,
    // `--veloapp-updated`, `--veloapp-obsolete`, `--veloapp-uninstall`) execute and exit
    // before logging, windowing, or library access.
    //
    // Auto-apply on startup is disabled so Zinc applies downloaded updates only when the
    // user clicks "Restart to Update" (and never hijacks `--mcp-stdio` or `--precompile-js`).
    #[cfg(feature = "velopack")]
    {
        let mut app = velopack::VelopackApp::build().set_auto_apply_on_startup(false);
        #[cfg(windows)]
        {
            app = app
                .on_after_install_fast_callback(|_v| velopack_windows_after_install())
                .on_after_update_fast_callback(|_v| velopack_windows_after_update())
                .on_before_uninstall_fast_callback(|_v| velopack_windows_before_uninstall());
        }
        app.run();
    }

    // Keeps one copy on the clipboard after the Zinc that made it has closed. Runs first: it is
    // started at every copy, and needs nothing below.
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).is_some_and(|arg| arg == zn_clipboard::clipboard_owner::OWNER_ARG)
    {
        std::process::exit(zn_clipboard::clipboard_owner::run());
    }

    // One-shot AOT compiler fast-path: compiles `translator_guest.wasm.gz` to a native `.cwasm`
    // artifact and exits immediately so Cranelift's peak compilation RSS is returned to the OS
    // instead of lingering in the desktop app process.
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some("--compile-translator-aot") {
            let (Some(in_wasm_gz), Some(out_cwasm), None) = (args.next(), args.next(), args.next())
            else {
                eprintln!("usage: zinc-gpui --compile-translator-aot <in_wasm_gz> <out_cwasm>");
                std::process::exit(2);
            };
            match zn_wasm_runtime::translator_wasm::compile_translator_aot_file(
                Path::new(&in_wasm_gz),
                Path::new(&out_cwasm),
            ) {
                Ok(()) => std::process::exit(0),
                Err(err) => {
                    eprintln!("compile-translator-aot failed: {err:#}");
                    std::process::exit(1);
                }
            }
        }
    }

    // Packaging mode: precompile every shipped JavaScript file (citeproc-js, Zotero translators)
    // to QuickJS bytecode (plus a V8 startup snapshot of citeproc-js when built with V8) and
    // exit. Runs before logging, windowing and any library access.
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some("--precompile-js") {
            let (Some(dir), None) = (args.next(), args.next()) else {
                eprintln!("usage: zinc-gpui --precompile-js <vendor-dir>");
                std::process::exit(2);
            };
            match zn_wasm_runtime::precompile_vendor_js(std::path::Path::new(&dir)) {
                Ok(summary) => {
                    print!("{summary}");
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("precompile-js failed: {err:#}");
                    std::process::exit(1);
                }
            }
        }
    }
    // MCP over stdio: AI apps that launch a command (rather than connect to a URL) start
    // `zinc-gpui --mcp-stdio [library.sqlite]`. Serves the library on stdin/stdout without a
    // window, so it works while Zinc is closed, and exits when the AI app closes the pipe or the
    // person turns other AI apps off. `--command-stdio` is the same for the `zinc` command, which
    // that switch does not concern.
    {
        let mut args = std::env::args().skip(1);
        let mode = args.next();
        let for_ai_app = mode.as_deref() == Some("--mcp-stdio");
        if for_ai_app || mode.as_deref() == Some("--command-stdio") {
            let mode = mode.unwrap_or_default();
            let refused = || -> ! {
                eprintln!("{}", zn_engine_ctl::ai_apps::OTHER_APPS_OFF);
                std::process::exit(1);
            };
            if for_ai_app && std::env::var_os(zn_engine_ctl::assistant_command::ASSISTANT_ENV).is_some() {
                eprintln!(
                    "This assistant runs in AI Chat, which already gives it Zinc's tools and asks \
                     the user before each change."
                );
                std::process::exit(1);
            }
            if for_ai_app && !zn_engine_ctl::ai_apps::allowed() {
                refused();
            }
            let path = match (args.next(), args.next()) {
                (Some(p), None) => p,
                // Use the same library selection as desktop startup.
                (None, None) => match resolve_default_db_path(None, false) {
                    Some(p) => p,
                    None => {
                        eprintln!("zinc-gpui {mode}: no library found; pass its path");
                        std::process::exit(2);
                    }
                },
                _ => {
                    eprintln!("usage: zinc-gpui {mode} [library.sqlite]");
                    std::process::exit(2);
                }
            };
            // stdout carries the protocol, so nothing else may print there.
            let formatter = crate::mcp_cite::CiteBibliographyFormatter::new();
            let adder = zn_services::mcp_add::ServiceItemAdder::public_web(Some(path.clone()))
                .with_page_resolver(Some(mcp_page_resolver()))
                .with_fulltext_settings(
                    zn_ui_state::backend::saved_fulltext_settings().unwrap_or_default(),
                );
            let ref_updates = zn_services::mcp_ref_updates::ServiceReferenceUpdater::public_web_stdio(
                Some(path.clone()),
                platform::app_data_dir().join(zn_services::mcp_ref_updates::PROPOSALS_FILENAME),
            );
            let base_dir_resolver = || zn_services::mcp_effective_base_dir(Some(&path), None);
            let forbidden_dirs = || zn_services::mcp_forbidden_output_dirs(Some(&path), None);
            let plugin_provider = StdioPluginToolProvider::discover(&path);
            let ask_first = !for_ai_app && zn_engine_ctl::assistant_command::run_by_assistant();
            let opts = zn_mcp::mcp::tools::McpOptions {
                may_call: ask_first.then_some(&ask_before_command as _),
                base_dir_resolver: Some(&base_dir_resolver),
                forbidden_output_dirs: Some(&forbidden_dirs),
                allow_relative_output_paths: true,
                cite: Some(&formatter),
                add: Some(&adder),
                ref_updates: Some(&ref_updates),
                plugin_tools: Some(&plugin_provider),
                use_global_plugin_tools: false,
                ..Default::default()
            };
            let served = if for_ai_app {
                let requests = crate::ai_apps::WhileAllowed::stdin(zn_engine_ctl::ai_apps::allowed);
                zn_mcp::mcp::stdio::run_db_with_reader(&path, &opts, requests)
            } else {
                zn_mcp::mcp::stdio::run_stdio_db_with_options(&path, &opts)
            };
            match served {
                Ok(()) if for_ai_app && !zn_engine_ctl::ai_apps::allowed() => refused(),
                Ok(()) => std::process::exit(0),
                Err(err) => {
                    eprintln!("zinc-gpui {mode}: {err}");
                    std::process::exit(1);
                }
            }
        }
    }
    // Headless background daemon: `zinc-gpui --serve [--db <path>]` serves Zotero connector,
    // Better BibTeX, Local API, MCP, and Word Processor integration ports without GPUI/GPU
    // initialization, waking the GUI on demand for interactive dialogs and exiting cleanly once
    // a newly launched desktop Zinc requests port handoff.
    match parse_serve_args(std::env::args().skip(1)) {
        Ok(Some(args)) => run_headless_daemon(args),
        Err(usage) => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
        Ok(None) => {}
    }

    // The engine's question window. It opens no library.
    if std::env::args().nth(1).as_deref() == Some("--confirm-prompt") {
        return run_prompt_window();
    }

    let mut launch = parse_args();
    // Asked before Zinc shows anything and becomes the app in front itself.
    let source_app = launch
        .cite_picker
        .then(crate::foreground_app::foreground_app)
        .flatten();
    let is_automation = std::env::var("ZN_AUTOMATION").is_ok();
    #[cfg(all(feature = "velopack", windows))]
    if !is_automation {
        velopack_finish_setup();
    }
    let initial_bib_path = launch.initial_bib_path.clone();
    let resolved_db_path = if initial_bib_path.is_some() {
        None
    } else {
        resolve_default_db_path(launch.db_path.clone(), launch.demo)
    };
    // Before anything of this start leaves a trace: later starts would take a new user for an old one.
    crate::ai_apps::settle_first_start(resolved_db_path.as_deref());
    let scripted = crate::scripted::requested(resolved_db_path.as_deref());

    // One main window per library. A second start raises the first one and ends here, before it
    // touches the log or the crash marker the running app owns.
    let mut instance = None;
    let mut already_open = None;
    let mut instance_error = None;
    if !launch.demo
        && !is_automation
        && initial_bib_path.is_none()
        && !launch.cite_picker
        && !launch.edge_sidebar
        && !launch.focus_dialog
    {
        let dir = platform::app_data_dir().join("instances");
        match resolved_db_path.as_deref().filter(|path| *path != ":memory:") {
            // No library yet: claim the one the first-run page opens.
            None => instance = Some(Instance::new(dir)),
            Some(library) => {
                // A start into the tray (at login) leaves a running Zinc as it is.
                let wait = std::time::Duration::from_secs(if launch.tray { 0 } else { 10 });
                let raise = |port: u16| {
                    !launch.tray && {
                        win_native::allow_foreground_handover();
                        single_instance::request_show_window(port, launch.link.as_deref())
                    }
                };
                match single_instance::claim(dir.clone(), library, wait, raise) {
                    Ok(Claim::Owned(claim)) => instance = Some(claim),
                    Ok(Claim::Raised) => return,
                    Ok(Claim::NotResponding) if launch.tray => return,
                    Ok(Claim::NotResponding) => {
                        already_open = Some(StartupError {
                            title: zn_i18n::MsgId::AppDesktopAlreadyOpen.english(),
                            path: library.to_owned(),
                            reason: zn_i18n::t(zn_i18n::MsgId::AppDesktopAlreadyOpenReason)
                                .to_string(),
                            offer_backup: false,
                        });
                        instance = Some(Instance::new(dir));
                    }
                    Err(err) => instance_error = Some(err),
                }
            }
        }
    }

    let prev_crash = telemetry::init_logging();
    let _exit_guard = telemetry::CleanExitGuard;
    telemetry::trace_mark("app_start", "");
    trace_since_click("app_start");
    if let Some(err) = instance_error {
        log::warn!("zinc-gpui: could not check for another running Zinc: {err}");
    }

    if launch.cite_picker && !launch.demo && !is_automation {
        let api_port = zn_engine_ctl::configured_api_port();
        if zn_engine_ctl::zotero_compat::request_running_app_open_cite_picker(api_port) {
            telemetry::trace_mark("cite_picker_ipc_wake", "ok");
            return;
        }
        if zn_ui_state::backend::saved_citation_manager_docked() {
            launch.cite_picker = false;
            launch.edge_sidebar = true;
            crate::sidebar_instance::ask_to_open();
        }
    }

    if launch.edge_sidebar && !launch.demo && !is_automation {
        let api_port = zn_engine_ctl::configured_api_port();
        if zn_engine_ctl::zotero_compat::is_desktop_app_running(api_port) {
            telemetry::trace_mark("edge_sidebar_desktop_active", "skip");
            return;
        }
        if let Some(library) = resolved_db_path.as_deref().filter(|path| *path != ":memory:")
            && !crate::sidebar_instance::claim(
                platform::app_data_dir().join("citation-sidebar"),
                library,
            )
        {
            return;
        }
    }

    if !launch.demo
        && launch.initial_bib_path.is_none()
        && !is_automation
        && !launch.focus_dialog
        && !launch.cite_picker
        && !launch.edge_sidebar
    {
        zn_updater::update_marker::clear();
        zn_engine_ctl::zotero_compat::on_demand::manage_registration();
        // Without a library no server starts, and nobody would answer on the ports.
        if resolved_db_path.is_some() {
            let _span = telemetry::TraceSpan::start("take_over_ports", "");
            zn_engine_ctl::zotero_compat::on_demand::take_over_ports(&zn_engine_ctl::zotero_compat::load_zotero_compat_settings());
        }
    }

    if !is_automation {
        crate::linux_desktop::ensure_desktop_integration();
        if zn_ui_theme::platform::config_dir_override().is_none() {
            #[cfg(unix)]
            zn_engine_ctl::terminal_command::refresh_on_startup();
            zn_engine_ctl::ai_skill::refresh_on_startup();
        }
        // Bind the Windows process AppUserModelID before GPUI creates any HWND so Windows 11's
        // taskbar matches Zinc's Start Menu shortcut (`velopack.Zinc`) and icon on first show.
        win_native::set_process_app_user_model_id(win_native::VELOPACK_AUMID);
    }

    // A start into the tray (at login) shows no window that anybody waits for.
    #[cfg(windows)]
    if !launch.tray {
        win_native::begin_start_priority();
    }
    let links = std::sync::Arc::<LinkInbox>::default();
    links.put(launch.link.clone());
    let app = with_dock_reopen(
        gpui_platform::application()
            .with_assets(ely_core::Assets::before(ZincAssets::discover())),
    );
    // macOS sends the links here, also the one that started Zinc.
    let inbox = links.clone();
    app.on_open_urls(move |urls| inbox.put(urls));
    app.run(move |cx: &mut App| {
            telemetry::trace_mark("gpui_ready", "");
            trace_since_click("gpui_ready");
            // The main window ends it with its first picture. This is for the other windows and for
            // a start that shows none.
            #[cfg(windows)]
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(10))
                    .await;
                win_native::end_start_priority();
            })
            .detach();
            #[cfg(target_os = "windows")]
            if !is_automation {
                cx.set_app_identity(win_native::VELOPACK_AUMID, "Zinc");
            }
            // Text-box keys now; the app's own shortcuts (with the person's changes) are bound
            // by `ZincApp::new` once the saved preferences are loaded, and again on every change.
            bind_text_input_keys(cx);
            cx.set_reduce_motion(zn_ui_theme::platform::system_reduces_motion());
            register_window_menu_actions(cx);
            cx.set_menus(build_app_menus());
            let explicit_quit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let quit_flag_action = explicit_quit.clone();
            cx.on_action(move |_: &Quit, cx| {
                zn_ui_theme::hot_call(|| {
                    quit_flag_action.store(true, std::sync::atomic::Ordering::SeqCst);
                    cx.defer(crate::last_sync::quit);
                });
            });
            let quit_flag_app = explicit_quit.clone();
            cx.on_app_quit(move |_cx| {
                quit_flag_app.store(true, std::sync::atomic::Ordering::SeqCst);
                crate::stall_monitor::set_resting(false);
                zn_ui_reader::session_and_ops::flush_reader_sessions_now();
                async {}
            })
            .detach();
            if !is_automation {
                crate::stall_monitor::start(cx, explicit_quit.clone());
            }

            // No library configured (and no --demo / standalone .bib): show the first-run page
            // instead of silently opening the sample library (`zn_ui_state::backend::first_run`).
            let first_run = initial_bib_path.is_none()
                && zn_ui_state::backend::first_run::needed(
                    resolved_db_path.as_deref(),
                    launch.demo,
                );
            let needs_upgrade_window = !first_run
                && !launch.demo
                && initial_bib_path.is_none()
                && already_open.is_none()
                && resolved_db_path
                    .as_deref()
                    .is_some_and(AppState::needs_startup_upgrade);

            let startup_ctx = StartupLaunchContext {
                launch,
                is_automation,
                first_run,
                instance,
                explicit_quit,
                had_prev_crash: prev_crash.is_some(),
                started_at: app_started_at,
                source_app,
                first_picture_drawn,
                links,
                scripted,
            };
            let library = StartupLibrary {
                resolved_db_path,
                initial_bib_path,
                already_open,
            };
            zn_ui_state::first_picture::expect();
            if !needs_upgrade_window {
                open_library_and_finish(startup_ctx, library, true, cx);
                return;
            }

            let (initial_theme, font_choice, title_font) =
                load_initial_upgrade_theme(startup_ctx.launch.mode, false);
            {
                let _span = telemetry::TraceSpan::start("fonts_register", "upgrade");
                register_initial_bundled_fonts(cx, font_choice);
                let ui_sans = gpui::SharedString::from(font_choice.family());
                let title_family = title_font.font_family(&ui_sans);
                zn_ui_theme::ensure_font_family_loaded(cx, title_family.as_ref());
            }
            cx.set_global(initial_theme);
            let upgrade_ui = std::sync::Arc::new(std::sync::Mutex::new(
                crate::upgrade_window::UpgradeUiState::default(),
            ));
            let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            crate::upgrade_window::open_upgrade_window(
                upgrade_ui.clone(),
                cancelled.clone(),
                cx,
                move |opened, cx| match opened {
                    Ok(win) => {
                        let ready_ms = startup_ctx.started_at.elapsed().as_millis();
                        eprintln!("[zinc-gpui] upgrade window ready in {ready_ms}ms");
                        log::info!("[zinc-gpui] upgrade window ready in {ready_ms}ms");
                        telemetry::trace_mark("upgrade_window_ready", &format!("{ready_ms}ms"));
                        tell_first_picture(win.into(), startup_ctx.first_picture_drawn, cx);
                        let mode_override = startup_ctx.launch.mode;
                        let _ = win.update(cx, |_view, window, cx| {
                            let dark = matches!(
                                window.appearance(),
                                gpui::WindowAppearance::Dark
                                    | gpui::WindowAppearance::VibrantDark
                            );
                            if dark
                                && matches!(
                                    cx.global::<zn_ui_theme::ThemeTokens>().mode,
                                    ThemeMode::System
                                )
                            {
                                let (dark_theme, _, _) =
                                    load_initial_upgrade_theme(mode_override, true);
                                cx.set_global(dark_theme);
                                sync_native_window_theme(
                                    cx.global::<zn_ui_theme::ThemeTokens>(),
                                );
                                cx.notify();
                            }
                        });
                        upgrade_library_then_open(
                            startup_ctx,
                            library.resolved_db_path.unwrap_or_default(),
                            win,
                            upgrade_ui,
                            cancelled,
                            cx,
                        );
                    }
                    Err(err) => {
                        log::warn!(
                            "zinc-gpui: failed to open upgrade progress window ({err:#}); opening library directly"
                        );
                        open_library_and_finish(startup_ctx, library, false, cx);
                    }
                },
            )
            .detach();
        });
}

/// The library this start is about to open.
struct StartupLibrary {
    resolved_db_path: Option<String>,
    initial_bib_path: Option<PathBuf>,
    already_open: Option<StartupError>,
}

/// Back up and upgrade the library on its own thread while the progress window is open, then
/// open it.
fn upgrade_library_then_open(
    startup_ctx: StartupLaunchContext,
    shown_path: String,
    upgrade_win: gpui::WindowHandle<crate::upgrade_window::LibraryUpgradeView>,
    upgrade_ui: std::sync::Arc<std::sync::Mutex<crate::upgrade_window::UpgradeUiState>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cx: &mut App,
) {
    let (tx, rx) =
        std::sync::mpsc::channel::<Result<zn_ui_state::backend::PreparedLibrary, String>>();
    let db_path_bg = shown_path.clone();
    let ui_bg = upgrade_ui.clone();
    let tx_spawn = tx.clone();
    if let Err(err) = std::thread::Builder::new()
        .name("zn-library-upgrade".into())
        .spawn(move || {
            let res = AppState::prepare_library_with_progress(&db_path_bg, &mut |progress| {
                if let Ok(mut guard) = ui_bg.lock() {
                    guard.apply_progress(progress);
                }
            })
            .map_err(|err| format!("{err:#}"));
            let _ = tx_spawn.send(res);
        })
    {
        let _ = tx.send(Err(format!(
            "Could not start the background library update thread: {err}"
        )));
    }
    drop(tx);

    let ui_poll = upgrade_ui;
    let cancelled_poll = cancelled;
    cx.spawn(async move |cx| {
        let finished = loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(50))
                .await;

            if cancelled_poll.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }

            match rx.try_recv() {
                Ok(res) => break res,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    let still_open = cx.update(|cx| {
                        upgrade_win
                            .update(cx, |_view, _window, cx| cx.notify())
                            .is_ok()
                    });
                    if !still_open {
                        cancelled_poll.store(true, std::sync::atomic::Ordering::SeqCst);
                        return;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    break Err("Library update worker stopped unexpectedly.".to_owned());
                }
            }
        };

        let elapsed_ms = startup_ctx.started_at.elapsed().as_millis();
        eprintln!("[zinc-gpui] upgrade finished in {elapsed_ms}ms");
        log::info!("[zinc-gpui] upgrade finished in {elapsed_ms}ms");
        telemetry::trace_mark("upgrade_finished", &format!("{elapsed_ms}ms"));

        if cancelled_poll.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }

        cx.update(move |cx| {
            let open = if startup_ctx.launch.cite_picker {
                AppState::open_prepared_for_picker
            } else {
                AppState::open_prepared_fast
            };
            let (opened_state, startup_error) = match finished {
                Ok(prepared) => match open(prepared) {
                    Ok(st) => (st, None),
                    Err(err) => {
                        log::error!(
                            "zinc-gpui: could not finish opening library {shown_path}: {err:#}"
                        );
                        let fallback = AppState::open_fast(Some(":memory:".to_owned()), false)
                            .expect("failed to initialize Zinc library state");
                        let error = StartupError {
                            title: zn_i18n::MsgId::AppDesktopOpenError.english(),
                            path: shown_path.clone(),
                            reason: format!("{err:#}"),
                            offer_backup: true,
                        };
                        (fallback, Some(error))
                    }
                },
                Err(err_msg) => {
                    log::error!("zinc-gpui: library upgrade failed for {shown_path}: {err_msg}");
                    if let Ok(mut guard) = ui_poll.lock() {
                        guard.error = Some(err_msg.clone());
                    }
                    let fallback = AppState::open_fast(Some(":memory:".to_owned()), false)
                        .expect("failed to initialize Zinc library state");
                    let error = StartupError {
                        title: zn_i18n::MsgId::AppDesktopOpenError.english(),
                        path: shown_path.clone(),
                        reason: err_msg,
                        offer_backup: true,
                    };
                    (fallback, Some(error))
                }
            };

            let app_state = cx.new(|cx| {
                let mut st = opened_state;
                apply_launch_state_overrides(
                    &mut st,
                    &startup_ctx.launch,
                    startup_ctx.first_run,
                    startup_error.as_ref(),
                    None,
                    cx,
                );
                st
            });

            // The progress window closes only once another is open: a process
            // whose last window closes quits.
            finish_startup_with_state(
                startup_ctx,
                app_state,
                startup_error,
                false,
                Box::new(move |cx| {
                    crate::upgrade_window::close_upgrade_window(upgrade_win, cx);
                }),
                cx,
            );
        });
    })
    .detach();
}

/// Open the library in this task and start what the launch asked for.
fn open_library_and_finish(
    startup_ctx: StartupLaunchContext,
    library: StartupLibrary,
    warm_open: bool,
    cx: &mut App,
) {
    let StartupLibrary {
        resolved_db_path,
        initial_bib_path,
        already_open,
    } = library;
    let launch = &startup_ctx.launch;
    let first_run = startup_ctx.first_run;
    let mut startup_error = already_open;
    let app_state = cx.new(|cx| {
        let mut bib_open_error: Option<(PathBuf, String)> = None;
        let mut st = if let Some(ref bib_path) = initial_bib_path {
            match AppState::open_bib_file_sync(bib_path) {
                Ok(st) => Some(st),
                Err(err) => {
                    eprintln!(
                        "[zinc-gpui] failed to open .bib file {}: {err:#}",
                        bib_path.display()
                    );
                    bib_open_error = Some((bib_path.clone(), err.to_string()));
                    None
                }
            }
        } else {
            None
        }
        .unwrap_or_else(|| {
            let path = if first_run || initial_bib_path.is_some() || startup_error.is_some() {
                Some(":memory:".to_owned())
            } else {
                resolved_db_path.clone()
            };
            let (st, failed) = open_library_state(path, launch.demo, launch.cite_picker);
            if failed.is_some() {
                startup_error = failed;
            }
            st
        });
        apply_launch_state_overrides(
            &mut st,
            launch,
            first_run,
            startup_error.as_ref(),
            bib_open_error,
            cx,
        );
        st
    });

    finish_startup_with_state(
        startup_ctx,
        app_state,
        startup_error,
        warm_open,
        Box::new(|_| {}),
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::WindowDecorations;

    struct LibraryDirs {
        root: PathBuf,
        data: PathBuf,
        config: PathBuf,
        settings: PathBuf,
        older_config: PathBuf,
    }

    impl LibraryDirs {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("zinc-main-db-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let dirs = Self {
                data: root.join("data"),
                config: root.join("config"),
                settings: root.join("config").join("zotero-next-gpui"),
                older_config: root.join("zotero-next"),
                root,
            };
            for dir in [&dirs.data, &dirs.settings, &dirs.older_config] {
                std::fs::create_dir_all(dir).unwrap();
            }
            dirs
        }

        fn resolve(
            &self,
            explicit: Option<String>,
            demo: bool,
            env_paths: [Option<String>; 2],
        ) -> Option<String> {
            resolve_default_db_path_in(
                explicit,
                demo,
                env_paths,
                &self.data,
                &self.config,
                &self.settings,
                Some(&self.older_config),
            )
        }
    }

    impl Drop for LibraryDirs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn touch(path: &Path) -> String {
        std::fs::write(path, b"").unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn resolve_default_db_path_prefers_configured_library_over_defaults() {
        let dirs = LibraryDirs::new("precedence");
        touch(&dirs.data.join("library.sqlite"));
        touch(&dirs.config.join("library.sqlite"));
        let saved = touch(&dirs.root.join("saved.sqlite"));
        let pointer = dirs.settings.join("library.json");
        std::fs::write(&pointer, serde_json::json!({ "path": &saved }).to_string()).unwrap();
        assert_eq!(dirs.resolve(None, false, [None, None]), Some(saved));

        let alias = touch(&dirs.root.join("env-library.sqlite"));
        assert_eq!(
            dirs.resolve(None, false, [Some(" ".into()), Some(alias.clone())]),
            Some(alias.clone()),
        );
        let env_db = touch(&dirs.root.join("env-db.sqlite"));
        let env = || [Some(env_db.clone()), Some(alias.clone())];
        assert_eq!(dirs.resolve(None, false, env()), Some(env_db.clone()));

        let explicit = || Some("relative-new.sqlite".into());
        assert_eq!(dirs.resolve(explicit(), false, env()), explicit());
        assert_eq!(dirs.resolve(explicit(), true, env()), None);

        let relative = touch(&dirs.settings.join("relative.sqlite"));
        std::fs::write(&pointer, r#"{"path":"relative.sqlite"}"#).unwrap();
        assert_eq!(dirs.resolve(None, false, [None, None]), Some(relative));
    }

    #[test]
    fn resolve_default_db_path_does_not_fall_back_when_configured_path_is_missing() {
        let dirs = LibraryDirs::new("missing");
        touch(&dirs.data.join("library.sqlite"));
        let missing = dirs.root.join("missing.sqlite");
        let from_env = || Some(missing.to_string_lossy().into_owned());
        let alias = touch(&dirs.root.join("env-library.sqlite"));
        assert_eq!(dirs.resolve(None, false, [from_env(), Some(alias)]), None);
        assert_eq!(dirs.resolve(None, false, [None, from_env()]), None);

        // The saved choice names a library that is not there (yet): no library, so the
        // first-run page shows, and the next start follows it once the file exists.
        let pointer = dirs.settings.join("library.json");
        std::fs::write(&pointer, r#"{"path":"gone.sqlite"}"#).unwrap();
        assert_eq!(dirs.resolve(None, false, [None, None]), None);
        std::fs::write(&pointer, r#"{"path":"."}"#).unwrap();
        assert_eq!(dirs.resolve(None, false, [None, None]), None);
        let chosen = touch(&dirs.settings.join("gone.sqlite"));
        std::fs::write(&pointer, r#"{"path":"gone.sqlite"}"#).unwrap();
        assert_eq!(dirs.resolve(None, false, [None, None]), Some(chosen));
    }

    #[test]
    fn resolve_default_db_path_uses_existing_default_in_fallback_order() {
        let dirs = LibraryDirs::new("defaults");
        let resolve = || dirs.resolve(None, false, [None, None]);
        assert_eq!(resolve(), None);

        // The default place a new library is created in.
        std::fs::create_dir_all(dirs.data.join("zotero-next")).unwrap();
        let created = touch(&dirs.data.join("zotero-next").join("library.sqlite"));
        assert_eq!(resolve(), Some(created));
        let older = touch(&dirs.older_config.join("library.sqlite"));
        assert_eq!(resolve(), Some(older));
        let config = touch(&dirs.config.join("library.sqlite"));
        assert_eq!(resolve(), Some(config));
        let data = touch(&dirs.data.join("library.sqlite"));
        assert_eq!(resolve(), Some(data.clone()));

        // An invalid setting value is not a configured choice.
        for bad in ["not json", "{}", r#"{"path":"  "}"#, r#"{"path":42}"#] {
            std::fs::write(dirs.settings.join("library.json"), bad).unwrap();
            assert_eq!(resolve(), Some(data.clone()), "pointer {bad:?}");
        }
    }

    #[test]
    fn titlebar_options_set_cross_platform_defaults() {
        use crate::{
            build_app_owns_titlebar_drag_for, build_titlebar_options_for,
            build_window_decorations_for,
        };
        let win_custom = build_titlebar_options_for("windows", true, false);
        assert_eq!(win_custom.title.as_ref().map(|s| s.as_ref()), Some("Zinc"));
        assert!(win_custom.appears_transparent);
        assert!(win_custom.traffic_light_position.is_none());
        assert!(!build_app_owns_titlebar_drag_for("windows", true));
        assert_eq!(
            build_window_decorations_for("windows", true),
            WindowDecorations::Server
        );

        let win_native = build_titlebar_options_for("windows", false, false);
        assert_eq!(win_native.title.as_ref().map(|s| s.as_ref()), Some("Zinc"));
        assert!(!win_native.appears_transparent);
        assert!(win_native.traffic_light_position.is_none());
        assert_eq!(
            build_window_decorations_for("windows", false),
            WindowDecorations::Server
        );

        let mac_custom = build_titlebar_options_for("macos", true, false);
        assert_eq!(mac_custom.title.as_ref().map(|s| s.as_ref()), Some("Zinc"));
        assert!(mac_custom.appears_transparent);
        assert!(build_app_owns_titlebar_drag_for("macos", true));
        assert_eq!(
            mac_custom.traffic_light_position,
            Some(gpui::point(
                px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_X_PX),
                px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_Y_PX),
            ))
        );
        assert_eq!(
            mac_custom.traffic_light_position.map(|p| p.y),
            Some(px(14.0))
        );
        let mac_custom_menubar = build_titlebar_options_for("macos", true, true);
        assert_eq!(
            mac_custom_menubar.traffic_light_position,
            Some(gpui::point(
                px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_X_PX),
                px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_MENUBAR_Y_PX),
            ))
        );
        assert_eq!(
            mac_custom_menubar.traffic_light_position.map(|p| p.y),
            Some(px(8.0))
        );
        assert_eq!(
            build_window_decorations_for("macos", true),
            WindowDecorations::Server
        );

        let mac_native = build_titlebar_options_for("macos", false, false);
        assert_eq!(mac_native.title.as_ref().map(|s| s.as_ref()), Some("Zinc"));
        assert!(!mac_native.appears_transparent);
        assert!(!build_app_owns_titlebar_drag_for("macos", false));
        assert!(mac_native.traffic_light_position.is_none());
        assert_eq!(
            build_window_decorations_for("macos", false),
            WindowDecorations::Server
        );

        let linux_custom = build_titlebar_options_for("linux", true, false);
        assert_eq!(
            linux_custom.title.as_ref().map(|s| s.as_ref()),
            Some("Zinc")
        );
        assert!(!linux_custom.appears_transparent);
        assert!(!build_app_owns_titlebar_drag_for("linux", true));
        assert!(linux_custom.traffic_light_position.is_none());
        assert_eq!(
            build_window_decorations_for("linux", true),
            WindowDecorations::Client
        );

        let linux_native = build_titlebar_options_for("linux", false, false);
        assert_eq!(
            linux_native.title.as_ref().map(|s| s.as_ref()),
            Some("Zinc")
        );
        assert!(!linux_native.appears_transparent);
        assert!(linux_native.traffic_light_position.is_none());
        assert_eq!(
            build_window_decorations_for("linux", false),
            WindowDecorations::Server
        );
    }

    #[test]
    fn build_app_menus_includes_standard_macos_menus_and_actions() {
        let menus = build_app_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(
            names,
            vec!["Zinc", "File", "Edit", "View", "Tools", "Window", "Help"]
        );

        let item_names = |menu_name: &str| -> Vec<String> {
            menus
                .iter()
                .find(|m| m.name.as_ref() == menu_name)
                .unwrap()
                .items
                .iter()
                .filter_map(|it| match it {
                    MenuItem::Action { name, .. } => Some(name.to_string()),
                    _ => None,
                })
                .collect()
        };

        let app_items = item_names("Zinc");
        assert!(app_items.iter().any(|s| s.contains("Settings")));
        assert!(app_items.iter().any(|s| s.contains("Quit")));

        let file_items = item_names("File");
        assert!(file_items.iter().any(|s| s.contains("New Item")));
        assert!(file_items.iter().any(|s| s.contains("Import")));

        let edit_items = item_names("Edit");
        for expected in ["Cut", "Copy", "Paste", "Select All"] {
            assert!(
                edit_items.iter().any(|s| s == expected),
                "missing Edit menu item {expected}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn the_app_and_window_menus_have_the_keys_of_every_mac_app(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let keys = |action: &dyn gpui::Action, cx: &App| -> Vec<String> {
                cx.key_bindings()
                    .borrow()
                    .bindings_for_action(action)
                    .flat_map(|b| b.keystrokes())
                    .map(|k| k.inner().unparse(gpui::OperatingSystem::Mac))
                    .collect()
            };
            let mut shortcuts = zn_ui_state::ShortcutRegistry::new();
            crate::apply_app_shortcuts(cx, &shortcuts);
            assert_eq!(keys(&HideApp, cx), ["cmd-h"]);
            assert_eq!(keys(&HideOtherApps, cx), ["alt-cmd-h"]);
            assert_eq!(keys(&MinimizeActiveWindow, cx), ["cmd-m"]);

            // A key the person gives to one of Zinc's commands is theirs.
            let saved = [("tabs.close".to_owned(), vec!["ctrl-m".to_owned()])].into();
            shortcuts = zn_ui_state::ShortcutRegistry::from_overrides(&saved);
            assert!(shortcuts.is_customised("tabs.close"));
            crate::apply_app_shortcuts(cx, &shortcuts);
            assert_eq!(keys(&HideApp, cx), ["cmd-h"]);
            assert!(keys(&MinimizeActiveWindow, cx).is_empty());
        });
    }

    #[cfg(not(target_os = "macos"))]
    #[gpui::test]
    fn hide_and_minimize_keys_work_and_user_shortcuts_win(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let os = if cfg!(target_os = "windows") {
                gpui::OperatingSystem::Windows
            } else {
                gpui::OperatingSystem::Linux
            };
            let keys = |action: &dyn gpui::Action, cx: &App| -> Vec<String> {
                cx.key_bindings()
                    .borrow()
                    .bindings_for_action(action)
                    .flat_map(|b| b.keystrokes())
                    .map(|k| k.inner().unparse(os))
                    .collect()
            };
            let mut shortcuts = zn_ui_state::ShortcutRegistry::new();
            crate::apply_app_shortcuts(cx, &shortcuts);
            assert_eq!(keys(&HideApp, cx), ["ctrl-h"]);
            assert_eq!(keys(&MinimizeActiveWindow, cx), ["ctrl-m"]);
            assert!(keys(&HideOtherApps, cx).is_empty());

            // A key the person gives to one of Zinc's commands is theirs.
            let saved = [("tabs.close".to_owned(), vec!["ctrl-m".to_owned()])].into();
            shortcuts = zn_ui_state::ShortcutRegistry::from_overrides(&saved);
            crate::apply_app_shortcuts(cx, &shortcuts);
            assert_eq!(keys(&HideApp, cx), ["ctrl-h"]);
            assert!(keys(&MinimizeActiveWindow, cx).is_empty());

            let saved = [("tabs.close".to_owned(), vec!["ctrl-h".to_owned()])].into();
            shortcuts = zn_ui_state::ShortcutRegistry::from_overrides(&saved);
            crate::apply_app_shortcuts(cx, &shortcuts);
            assert!(keys(&HideApp, cx).is_empty());
            assert_eq!(keys(&MinimizeActiveWindow, cx), ["ctrl-m"]);
        });
    }

    #[test]
    fn parse_serve_args_handles_optional_db_flag_and_positional_path() {
        let to_vec = |slice: &[&str]| slice.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(parse_serve_args(to_vec(&[])), Ok(None));
        assert_eq!(parse_serve_args(to_vec(&["--demo"])), Ok(None));
        let serve = |db: Option<&str>, on_demand| {
            Ok(Some(ServeArgs {
                db: db.map(str::to_owned),
                on_demand,
            }))
        };
        assert_eq!(parse_serve_args(to_vec(&["--serve"])), serve(None, false));
        assert_eq!(
            parse_serve_args(to_vec(&["--serve", "--on-demand"])),
            serve(None, true)
        );
        // Exactly what the Word add-in runs.
        assert_eq!(
            parse_serve_args(to_vec(&["--serve", "--on-demand", "--db", "/tmp/lib.sqlite"])),
            serve(Some("/tmp/lib.sqlite"), true)
        );
        assert!(parse_serve_args(to_vec(&["--serve", "--on-demand", "--on-demand"])).is_err());
        assert_eq!(
            parse_serve_args(to_vec(&["--serve", "--db", "/tmp/lib.sqlite"])),
            serve(Some("/tmp/lib.sqlite"), false)
        );
        assert_eq!(
            parse_serve_args(to_vec(&["--serve", "/tmp/lib.sqlite"])),
            serve(Some("/tmp/lib.sqlite"), false)
        );
        assert!(parse_serve_args(to_vec(&["--serve", "--db"])).is_err());
        assert!(parse_serve_args(to_vec(&["--serve", "--unknown"])).is_err());
        assert!(parse_serve_args(to_vec(&["--serve", "/a.sqlite", "/b.sqlite"])).is_err());
    }

    #[test]
    fn parse_args_recognizes_tray_and_focus_dialog_flags() {
        let parsed = parse_args_from(
            [
                "--tray",
                "--focus-dialog",
                "--cite-picker",
                "--edge-sidebar",
                "--db",
                "/tmp/zinc.sqlite",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert!(parsed.tray);
        assert!(parsed.focus_dialog);
        assert!(parsed.cite_picker);
        assert!(parsed.edge_sidebar);
        assert_eq!(parsed.db_path.as_deref(), Some("/tmp/zinc.sqlite"));
    }

    #[test]
    fn parse_args_recognizes_edge_sidebar_flag_alone() {
        let parsed = parse_args_from(["--edge-sidebar"].into_iter().map(str::to_owned));
        assert!(parsed.edge_sidebar);
        assert!(!parsed.cite_picker);
        assert!(!parsed.focus_dialog);

        let default_args = parse_args_from(["--demo"].into_iter().map(str::to_owned));
        assert!(!default_args.edge_sidebar);
    }

    #[test]
    fn load_daemon_hotkey_pref_from_handles_defaults_and_saved_prefs() {
        let default_hotkey = zn_ui_state::default_universal_picker_hotkey();
        assert_eq!(
            load_daemon_hotkey_pref_from(None),
            (true, default_hotkey.clone())
        );

        let root = std::env::temp_dir().join(format!("zinc-daemon-hotkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(std::fs::create_dir_all(&root).is_ok());

        let missing = root.join("missing.json");
        assert_eq!(
            load_daemon_hotkey_pref_from(Some(&missing)),
            (true, default_hotkey.clone())
        );

        let corrupt = root.join("corrupt.json");
        assert!(std::fs::write(&corrupt, "{not valid json").is_ok());
        assert_eq!(
            load_daemon_hotkey_pref_from(Some(&corrupt)),
            (true, default_hotkey.clone())
        );

        let custom = zn_ui_state::PersistedPrefs {
            universal_picker_hotkey_enabled: false,
            universal_picker_hotkey: "Ctrl+Shift+Z".to_owned(),
            ..Default::default()
        };
        let custom_path = root.join("custom.json");
        let custom_json = serde_json::to_string(&custom);
        assert!(custom_json.is_ok());
        if let Ok(json) = custom_json {
            assert!(std::fs::write(&custom_path, json).is_ok());
        }
        assert_eq!(
            load_daemon_hotkey_pref_from(Some(&custom_path)),
            (false, "Ctrl+Shift+Z".to_owned())
        );

        let blank = zn_ui_state::PersistedPrefs {
            universal_picker_hotkey_enabled: true,
            universal_picker_hotkey: "   ".to_owned(),
            ..Default::default()
        };
        let blank_path = root.join("blank.json");
        let blank_json = serde_json::to_string(&blank);
        assert!(blank_json.is_ok());
        if let Ok(json) = blank_json {
            assert!(std::fs::write(&blank_path, json).is_ok());
        }
        assert_eq!(
            load_daemon_hotkey_pref_from(Some(&blank_path)),
            (true, default_hotkey)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_args_recognizes_bib_flag_and_positional_bib_path() {
        let link = "zinc://select/library/items/ABCD1234";
        let linked = parse_args_from([link, "x"].into_iter().map(str::to_owned));
        assert_eq!(linked.link.as_deref(), Some(link));
        assert!(linked.initial_bib_path.is_none());

        let positional = parse_args_from(["refs.bib"].into_iter().map(str::to_owned));
        assert_eq!(
            positional.initial_bib_path.as_deref(),
            Some(Path::new("refs.bib"))
        );

        let upper_positional =
            parse_args_from(["--dark", "./paper/REFS.BIB"].into_iter().map(str::to_owned));
        assert_eq!(upper_positional.mode, Some(ThemeMode::Dark));
        assert_eq!(
            upper_positional.initial_bib_path.as_deref(),
            Some(Path::new("./paper/REFS.BIB"))
        );

        let flagged = parse_args_from(["--bib", "/tmp/foo.bib"].into_iter().map(str::to_owned));
        assert_eq!(
            flagged.initial_bib_path.as_deref(),
            Some(Path::new("/tmp/foo.bib"))
        );
    }
}
