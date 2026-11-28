mod app;

use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, prelude::*,
    px, size,
};
use zn_ui_state::{AppState, ViewMode};
use zn_ui_theme::{
    ThemeMode, ZincAssets, bind_text_input_keys, register_bundled_fonts,
    register_hot_reload_handler,
};

use crate::app::{
    DismissOverlay, OpenSettings, Quit, ToggleItemPane, ToggleMenubar, ToggleSidebar, ZincApp,
};

struct LaunchArgs {
    db_path: Option<String>,
    demo: bool,
    mode: Option<ThemeMode>,
    initial_tab: String,
    initial_view: Option<ViewMode>,
    width: f32,
    height: f32,
}

fn parse_args() -> LaunchArgs {
    let mut args = std::env::args().skip(1);
    let mut out = LaunchArgs {
        db_path: None,
        demo: false,
        mode: None,
        initial_tab: "library".into(),
        initial_view: None,
        width: 1440.0,
        height: 900.0,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => out.db_path = args.next(),
            "--demo" => out.demo = true,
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
                    out.width = w;
                }
            }
            "--height" => {
                if let Some(h) = args.next().and_then(|s| s.parse().ok()) {
                    out.height = h;
                }
            }
            _ => {}
        }
    }
    out
}

fn main() {
    let launch = parse_args();

    Application::new()
        .with_assets(ZincAssets::discover())
        .run(move |cx: &mut App| {
            register_bundled_fonts(cx);
            bind_text_input_keys(cx);

            cx.bind_keys([
                KeyBinding::new("ctrl-q", Quit, None),
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("ctrl-,", OpenSettings, None),
                KeyBinding::new("cmd-,", OpenSettings, None),
                KeyBinding::new("ctrl-shift-l", ToggleSidebar, None),
                KeyBinding::new("ctrl-shift-r", ToggleItemPane, None),
                KeyBinding::new("alt-m", ToggleMenubar, None),
                KeyBinding::new("escape", DismissOverlay, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());

            let app_state = cx.new(|_cx| {
                let mut st = AppState::open(launch.db_path.clone(), launch.demo)
                    .expect("failed to initialize Zinc library state");
                if let Some(m) = launch.mode {
                    st.theme_mode = m;
                }
                if let Some(v) = launch.initial_view {
                    st.view_mode = v;
                }
                st
            });

            // Initialize global Quiet Paper theme tokens
            let initial_theme = app_state.read(cx).build_theme_tokens();
            cx.set_global(initial_theme);

            // Apply initial tab selection if requested via CLI
            match launch.initial_tab.as_str() {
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

            let bounds = Bounds::centered(None, size(px(launch.width), px(launch.height)), cx);
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        titlebar: Some(TitlebarOptions {
                            title: Some("Zinc".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    |_window, cx| cx.new(|cx| ZincApp::new(app_state.clone(), cx)),
                )
                .expect("failed to open Zinc GPUI window");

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
                    gpui::Timer::after(std::time::Duration::from_millis(80)).await;
                    let cur = patch_gen.load(std::sync::atomic::Ordering::SeqCst);
                    if cur != seen {
                        seen = cur;
                        let _ = cx.update(|cx| cx.refresh_windows());
                    }
                }
            })
            .detach();

            let _ = window.update(cx, |_view, _window, cx| {
                cx.activate(true);
            });
        });
}
