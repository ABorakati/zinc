#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
use gpui::{
    App, Focusable, KeyBinding, TitlebarOptions, WindowDecorations, WindowOptions, prelude::*,
    px, size,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_gpui_app::{
    DismissOverlay, OpenSettings, OpenShortcutHelp, OpenSyncStatus, Quit, SyncNow, ToggleItemPane,
    ToggleLayoutEdit, ToggleMenubar, ToggleSidebar, ZincApp, sync_native_window_theme, win_native,
    window_frame,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::{
    AppState, ToastKind, ViewMode,
    window_frame::{LaunchRequest, window_frame_disabled},
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_theme::{
    ThemeMode, ZincAssets, bind_text_input_keys, platform, register_bundled_fonts,
    register_hot_reload_handler, telemetry,
};

/// Smallest size the main window can be resized to.
#[cfg(not(target_arch = "wasm32"))]
const WINDOW_MIN_SIZE: (f32, f32) = (800.0, 540.0);

#[cfg(not(target_arch = "wasm32"))]
struct LaunchArgs {
    db_path: Option<String>,
    demo: bool,
    open_reader: bool,
    reading_view: bool,
    demo_styled: bool,
    mode: Option<ThemeMode>,
    initial_tab: String,
    initial_view: Option<ViewMode>,
    width: Option<f32>,
    height: Option<f32>,
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_args() -> LaunchArgs {
    let mut args = std::env::args().skip(1);
    let mut out = LaunchArgs {
        db_path: None,
        demo: false,
        open_reader: false,
        reading_view: false,
        demo_styled: false,
        mode: None,
        initial_tab: "library".into(),
        initial_view: None,
        width: None,
        height: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => out.db_path = args.next(),
            "--demo" => out.demo = true,
            "--open-reader" => out.open_reader = true,
            "--reading-view" => out.reading_view = true,
            "--demo-styled" => out.demo_styled = true,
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
            _ => {}
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_default_db_path_in(
    explicit: Option<String>,
    demo: bool,
    env_db: Option<String>,
    data_dir: &std::path::Path,
    config_dir: &std::path::Path,
) -> Option<String> {
    if demo {
        return None;
    }
    if let Some(path) = explicit.filter(|p| !p.trim().is_empty()) {
        return Some(path);
    }
    if let Some(path) = env_db.filter(|p| !p.trim().is_empty()) {
        return Some(path);
    }
    for dir in [data_dir, config_dir] {
        let candidate = dir.join("library.sqlite");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_default_db_path(explicit: Option<String>, demo: bool) -> Option<String> {
    let env_db = std::env::var("ZN_DB").ok();
    let data_dir = platform::app_data_dir();
    let config_dir = platform::app_config_dir();
    resolve_default_db_path_in(explicit, demo, env_db, &data_dir, &config_dir)
}

#[cfg(not(target_arch = "wasm32"))]
fn build_titlebar_options() -> TitlebarOptions {
    TitlebarOptions {
        title: Some("Zinc".into()),
        appears_transparent: false,
        traffic_light_position: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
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
    // window, so it works while Zinc is closed, and exits when the AI app closes the pipe.
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some("--mcp-stdio") {
            let path = match (args.next(), args.next()) {
                (Some(p), None) => std::path::PathBuf::from(p),
                (None, None) => match zn_ui_state::default_user_db_path() {
                    Some(p) => p,
                    None => {
                        eprintln!("zinc-gpui --mcp-stdio: no library found; pass its path");
                        std::process::exit(2);
                    }
                },
                _ => {
                    eprintln!("usage: zinc-gpui --mcp-stdio [library.sqlite]");
                    std::process::exit(2);
                }
            };
            // stdout carries the protocol, so nothing else may print there.
            match zn_mcp::mcp::stdio::run_stdio_db(&path.to_string_lossy()) {
                Ok(()) => std::process::exit(0),
                Err(err) => {
                    eprintln!("zinc-gpui --mcp-stdio: {err}");
                    std::process::exit(1);
                }
            }
        }
    }
    let prev_crash = telemetry::init_logging();
    let _exit_guard = telemetry::CleanExitGuard;
    telemetry::trace_mark("app_start", "");
    let launch = parse_args();

    gpui_platform::application()
        .with_assets(ZincAssets::discover())
        .run(move |cx: &mut App| {
            telemetry::trace_mark("gpui_ready", "");
            {
                let _span = telemetry::TraceSpan::start("fonts_register", "");
                register_bundled_fonts(cx);
            }
            telemetry::trace_mark("fonts_ready", "");
            bind_text_input_keys(cx);

            cx.bind_keys([
                KeyBinding::new("ctrl-q", Quit, None),
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("ctrl-,", OpenSettings, None),
                KeyBinding::new("cmd-,", OpenSettings, None),
                KeyBinding::new("ctrl-shift-l", ToggleLayoutEdit, None),
                KeyBinding::new("cmd-shift-l", ToggleLayoutEdit, None),
                KeyBinding::new("f1", OpenShortcutHelp, None),
                KeyBinding::new("ctrl-/", OpenShortcutHelp, None),
                KeyBinding::new("cmd-/", OpenShortcutHelp, None),
                KeyBinding::new("ctrl-shift-s", SyncNow, None),
                KeyBinding::new("cmd-shift-s", SyncNow, None),
                KeyBinding::new("ctrl-shift-r", OpenSyncStatus, None),
                KeyBinding::new("cmd-shift-r", OpenSyncStatus, None),
                KeyBinding::new("ctrl-b", ToggleSidebar, None),
                KeyBinding::new("cmd-b", ToggleSidebar, None),
                KeyBinding::new("ctrl-alt-r", ToggleItemPane, None),
                KeyBinding::new("cmd-alt-r", ToggleItemPane, None),
                KeyBinding::new("alt-m", ToggleMenubar, None),
                KeyBinding::new("cmd-alt-m", ToggleMenubar, None),
                KeyBinding::new("escape", DismissOverlay, None),
            ]);
            cx.on_action(|_: &Quit, cx| {
                telemetry::mark_clean_exit();
                cx.quit();
            });

            let resolved_db_path = resolve_default_db_path(launch.db_path.clone(), launch.demo);
            let app_state = cx.new(|_cx| {
                let mut st = AppState::open_fast(resolved_db_path.clone(), launch.demo)
                    .expect("failed to initialize Zinc library state");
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
                st
            });

            // Initialize global Quiet Paper theme tokens
            let initial_theme = app_state.read(cx).build_theme_tokens();
            cx.set_global(initial_theme);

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
                        let first_att = s
                            .items
                            .iter()
                            .find_map(|it| {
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

            // Reopen where the window was last time, unless this is the demo library or an
            // automated run (`ZN_AUTOMATION`). Explicit `--width` / `--height` win over the
            // saved size, and such a one-off size is not remembered.
            let remember_frame = !window_frame_disabled(
                launch.demo,
                std::env::var("ZN_AUTOMATION").ok().as_deref(),
            );
            let size_overridden = launch.width.is_some() || launch.height.is_some();
            let saved_frame = if remember_frame {
                app_state.read(cx).window_frame.clone()
            } else {
                None
            };
            let (window_bounds, display_id, plan) = window_frame::initial_window_bounds(
                saved_frame.as_ref(),
                LaunchRequest {
                    width: launch.width,
                    height: launch.height,
                    min_size: WINDOW_MIN_SIZE,
                    can_position: window_frame::can_position_windows(cx),
                },
                cx,
            );
            let (win_w, win_h) = {
                let b = window_bounds.get_bounds();
                (f32::from(b.size.width), f32::from(b.size.height))
            };
            if plan.restored {
                telemetry::trace_mark("window_frame_restored", &format!("{:?}", plan.state));
            }

            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(window_bounds),
                        display_id,
                        titlebar: Some(build_titlebar_options()),
                        app_id: Some("org.zinc.app".to_owned()),
                        window_min_size: Some(size(
                            px(WINDOW_MIN_SIZE.0),
                            px(WINDOW_MIN_SIZE.1),
                        )),
                        window_decorations: Some(WindowDecorations::Server),
                        tabbing_identifier: Some("org.zinc.app.main".to_owned()),
                        focus: true,
                        show: true,
                        ..Default::default()
                    },
                    |_window, cx| cx.new(|cx| ZincApp::new(app_state.clone(), cx)),
                )
                .expect("failed to open Zinc GPUI window");
            if remember_frame && !size_overridden {
                window_frame::track_window_frame(&window, app_state.clone(), cx);
            }

            // Wire live `subsecond` hot-reload handler via an atomic generation counter
            // polled lightly on GPUI's foreground executor so patches trigger immediate repaints.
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

            // On Windows, `cx.activate(true)` is a no-op; explicitly activate + lift the HWND,
            // apply native DWM titlebar/border colors and `.ico` app icon.
            let _ = window.update(cx, |view, window, cx| {
                let fh = view.focus_handle(cx);
                window.focus(&fh, cx);
                window.activate_window();
                cx.activate(true);
            });
            win_native::force_show_and_lift(false);
            win_native::apply_window_icon();
            sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());

            let win_handle = window;
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(180))
                    .await;
                let _ = cx.update(|cx| {
                    let _ = win_handle.update(cx, |_view, window, _cx| {
                        window.activate_window();
                    });
                    win_native::force_show_and_lift(true);
                    win_native::apply_window_icon();
                    sync_native_window_theme(cx.global::<zn_ui_theme::ThemeTokens>());
                });
            })
            .detach();

            // Poll background startup hydration (fast 50ms cadence until complete) and
            // steady-state Connector / MCP / Word reveal events (400ms).
            let state_poll = app_state.clone();
            cx.spawn(async move |cx| {
                loop {
                    let fast = cx.update(|cx| state_poll.read(cx).has_pending_startup_work());
                    let delay = if fast {
                        std::time::Duration::from_millis(50)
                    } else {
                        std::time::Duration::from_millis(400)
                    };
                    cx.background_executor().timer(delay).await;
                    let _ = cx.update(|cx| {
                        state_poll.update(cx, |st, cx| st.poll_service_events(cx));
                    });
                }
            })
            .detach();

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

            if !launch.demo && prev_crash.is_some() {
                app_state.update(cx, |st, cx| {
                    st.toast(
                        "Zinc closed unexpectedly last time",
                        Some("Open Help → Diagnostic Report to view the saved log.".into()),
                        ToastKind::Info,
                        cx,
                    );
                });
            }

            telemetry::trace_mark(
                "window_ready",
                &format!(
                    "{}x{} {}",
                    win_w as i32,
                    win_h as i32,
                    if launch.demo { "demo" } else { "local" }
                ),
            );
            eprintln!(
                "[zinc-gpui] Window ready ({}x{}, {})",
                win_w as i32,
                win_h as i32,
                if launch.demo { "demo library" } else { "local library" }
            );
        });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn resolve_default_db_path_prefers_explicit_then_env_then_data_dir() {
        let tmp = std::env::temp_dir().join(format!(
            "zinc-main-db-test-{}",
            std::process::id()
        ));
        let data_dir = tmp.join("data");
        let config_dir = tmp.join("config");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();

        // Demo mode always bypasses DB discovery
        assert_eq!(
            resolve_default_db_path_in(
                Some("explicit.sqlite".into()),
                true,
                Some("env.sqlite".into()),
                &data_dir,
                &config_dir,
            ),
            None
        );

        // Explicit --db wins over env & dirs
        assert_eq!(
            resolve_default_db_path_in(
                Some("explicit.sqlite".into()),
                false,
                Some("env.sqlite".into()),
                &data_dir,
                &config_dir,
            ),
            Some("explicit.sqlite".into())
        );

        // ZN_DB env var wins when explicit is absent
        assert_eq!(
            resolve_default_db_path_in(
                None,
                false,
                Some("env.sqlite".into()),
                &data_dir,
                &config_dir,
            ),
            Some("env.sqlite".into())
        );

        // Absent DB files return None (safe fallback)
        assert_eq!(
            resolve_default_db_path_in(None, false, None, &data_dir, &config_dir),
            None
        );

        // Config dir DB discovered if data dir DB does not exist
        let config_db = config_dir.join("library.sqlite");
        std::fs::write(&config_db, b"").unwrap();
        assert_eq!(
            resolve_default_db_path_in(None, false, None, &data_dir, &config_dir),
            Some(config_db.to_string_lossy().into_owned())
        );

        // Data dir DB takes priority over config dir DB
        let data_db = data_dir.join("library.sqlite");
        std::fs::write(&data_db, b"").unwrap();
        assert_eq!(
            resolve_default_db_path_in(None, false, None, &data_dir, &config_dir),
            Some(data_db.to_string_lossy().into_owned())
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn titlebar_options_set_cross_platform_defaults() {
        let tb = build_titlebar_options();
        assert_eq!(tb.title.as_ref().map(|s| s.as_ref()), Some("Zinc"));
        assert!(!tb.appears_transparent);
        assert!(tb.traffic_light_position.is_none());
    }
}
