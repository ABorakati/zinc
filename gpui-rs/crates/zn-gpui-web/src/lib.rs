//! Pure-Rust Zinc GPUI browser/WebAssembly host (`zn-gpui-web`).
//!
//! Thin WASM platform host that mounts the exact desktop [`zn_gpui_app::ZincApp`] onto Zed's
//! `gpui_web` + `gpui_wgpu` backend, backed by `@sqlite.org/sqlite-wasm` via [`js_sql::JsSqlBackend`],
//! auto-embedded Lucide SVG icons, and an embedded demo PDF registered in `zn-ui-reader`.

pub mod js_sql;

use std::collections::HashMap;

use gpui::{
    App, AppContext as _, Bounds, Focusable, KeyBinding, WindowBounds, WindowOptions, px, size,
};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_gpui_app::{
    DismissOverlay, OpenSettings, OpenShortcutHelp, OpenSyncStatus, Quit, SyncNow, ToggleItemPane,
    ToggleLayoutEdit, ToggleMenubar, ToggleSidebar, ZincApp,
};
use zn_ui_state::AppState;
use zn_ui_theme::{ThemeMode, ZincAssets, bind_text_input_keys, register_bundled_fonts};

/// Startup options parsed from the browser URL query string (`?theme=dark|light`, `?open=demo`, `?view=reading`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LaunchQuery {
    pub theme_mode: Option<ThemeMode>,
    pub open_demo: bool,
    pub reading_view: bool,
}

/// Parse URL query parameters for launching the WebAssembly demo.
pub fn parse_launch_query(search: &str) -> LaunchQuery {
    let mut out = LaunchQuery::default();
    let trimmed = search.trim().trim_start_matches('?');
    if trimmed.is_empty() {
        return out;
    }
    for pair in trimmed.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim().to_ascii_lowercase();
        match key.as_str() {
            "theme" => match val.as_str() {
                "dark" => out.theme_mode = Some(ThemeMode::Dark),
                "light" => out.theme_mode = Some(ThemeMode::Light),
                _ => {}
            },
            "open" => {
                if val == "demo" {
                    out.open_demo = true;
                }
            }
            "view" => {
                if val == "reading" {
                    out.reading_view = true;
                }
            }
            _ => {}
        }
    }
    out
}

fn read_launch_query() -> LaunchQuery {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(search) = win.location().search() {
                return parse_launch_query(&search);
            }
        }
    }
    LaunchQuery::default()
}

mod embedded_icons {
    include!(concat!(env!("OUT_DIR"), "/embedded_icons.rs"));
}

/// URI under which the bundled demo PDF is registered in `zn-ui-reader`.
pub const DEMO_PDF_URI: &str = "mem://demo-article.pdf";

static DEMO_PDF_BYTES: &[u8] = include_bytes!("../../../assets/demo-article.pdf");

/// Build the embedded Lucide SVG icon map generated at build time from `lucide-static`.
pub fn embedded_svg_icons() -> HashMap<String, Vec<u8>> {
    embedded_icons::EMBEDDED_SVG_ICONS
        .iter()
        .map(|(name, svg)| ((*name).to_owned(), svg.as_bytes().to_vec()))
        .collect()
}

/// Construct the platform-appropriate GPUI `Application`.
///
/// On `wasm32`, uses single-threaded `gpui_web::WebPlatform::new(false)` directly (no `wasm_thread`
/// / `SharedArrayBuffer` / COOP+COEP headers required, compiles on stable Rust).
/// On desktop targets, uses `gpui_platform::application()`.
fn create_application() -> gpui::Application {
    #[cfg(target_arch = "wasm32")]
    {
        let platform = std::rc::Rc::new(gpui_web::WebPlatform::new(false));
        gpui::Application::with_platform(platform)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        gpui_platform::application()
    }
}

fn bind_desktop_keys(cx: &mut App) {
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
        cx.quit();
    });
}

fn open_web_backend() -> Box<dyn SqlBackend> {
    #[cfg(target_arch = "wasm32")]
    {
        let db = js_sql::JsSqlBackend::new(1);
        zn_db::migrations::migrate(&db, ":memory:", zn_db::migrations::MigrateOptions::default())
            .expect("failed to initialize Zinc SQLite schema in sqlite-wasm");
        let _ = db.execute_batch("PRAGMA foreign_keys = ON;");
        Box::new(db)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:")
            .expect("failed to initialize in-memory Zinc SQLite database");
        Box::new(db)
    }
}

/// Launch the desktop [`zn_gpui_app::ZincApp`] inside the GPUI WebAssembly host.
pub fn run_zinc_web() {
    zn_ui_reader::register_memory_pdf(DEMO_PDF_URI, DEMO_PDF_BYTES.to_vec());
    let launch = read_launch_query();

    create_application()
        .with_assets(ZincAssets::from_embedded(embedded_svg_icons()))
        .run(move |cx: &mut App| {
            register_bundled_fonts(cx);
            bind_desktop_keys(cx);

            let app_state = cx.new(|_cx| {
                let db = open_web_backend();
                let mut st = AppState::open_with_backend(
                    db,
                    "web://library.sqlite".to_owned(),
                    true,
                    true,
                )
                .expect("failed to initialize Zinc library state");
                let _ = st.db().execute(
                    "UPDATE attachments SET path = ? WHERE path IS NULL AND content_type = 'application/pdf'",
                    &[SqlValue::Text(DEMO_PDF_URI.to_owned())],
                );
                if let Some(mode) = launch.theme_mode {
                    st.theme_mode = mode;
                }
                if launch.reading_view {
                    st.reader_open_reading_view = true;
                }
                st
            });

            let initial_theme = app_state.read(cx).build_theme_tokens();
            cx.set_global(initial_theme);

            if launch.open_demo {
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

            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            let window = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_window, cx| cx.new(|cx| ZincApp::new(app_state.clone(), cx)),
            );
            if let Ok(win) = window {
                let _ = win.update(cx, |view, window, cx| {
                    let fh = view.focus_handle(cx);
                    window.focus(&fh, cx);
                });
            }
            cx.activate(true);
        });
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    gpui_web::init_logging();
    if let Some(win) = web_sys::window() {
        if let Some(doc) = win.document() {
            if let Some(el) = doc.get_element_by_id("loading") {
                let _ = el.set_attribute("class", "hidden");
            }
        }
    }
    run_zinc_web();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js_sql::{decode_rows_json, encode_params_json, parse_exec_batch_result};

    #[test]
    fn js_sql_params_and_rows_roundtrip() {
        let params = vec![
            SqlValue::Null,
            SqlValue::Integer(-42),
            SqlValue::Real(3.5),
            SqlValue::Text("café".to_owned()),
            SqlValue::Blob(vec![0, 127, 255]),
        ];
        let encoded = encode_params_json(&params).expect("encode params");
        assert_eq!(encoded, r#"[null,-42,3.5,"café",[0,127,255]]"#);

        let wrapped = r#"[{"cols":[["id",7],["title","Zinc"],["score",2.5],["empty",null],["blob",{"__blob__":[9,8,7]}]]}]"#;
        let rows = decode_rows_json(wrapped).expect("decode wrapped row");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_i64("id"), Some(7));
        assert_eq!(rows[0].get_str("title"), Some("Zinc"));
        assert_eq!(rows[0].get_f64("score"), Some(2.5));
        assert_eq!(rows[0].get("empty"), Some(&SqlValue::Null));
        assert_eq!(rows[0].get_blob("blob"), Some(&[9u8, 8, 7][..]));
        assert_eq!(rows[0].at(0), Some(&SqlValue::Integer(7)));

        let plain = r#"[{"id":1,"flag":true,"raw":[1,2,3]}]"#;
        let plain_rows = decode_rows_json(plain).expect("decode plain row");
        assert_eq!(plain_rows[0].get_i64("id"), Some(1));
        assert_eq!(plain_rows[0].get_i64("flag"), Some(1));
        assert_eq!(plain_rows[0].get_blob("raw"), Some(&[1u8, 2, 3][..]));

        assert!(decode_rows_json(r#"{"error":"syntax error"}"#).is_err());
        assert!(parse_exec_batch_result(r#"{"ok":true}"#).is_ok());
        assert!(parse_exec_batch_result(r#"{"error":"constraint failed"}"#).is_err());
    }

    #[test]
    fn embedded_icons_include_core_desktop_set() {
        let icons = embedded_svg_icons();
        assert!(
            icons.len() >= 40,
            "expected desktop icons to be auto-embedded, found {}",
            icons.len()
        );
        for required in [
            "library",
            "folder",
            "star",
            "settings",
            "file-text",
            "search",
            "panel-left",
            "panel-right",
            "circle-help",
        ] {
            let bytes = icons
                .get(required)
                .unwrap_or_else(|| panic!("missing required embedded icon: {required}"));
            let svg = std::str::from_utf8(bytes).expect("icon SVG must be valid UTF-8");
            assert!(svg.contains("<svg"), "icon {required} should contain <svg");
            assert!(
                !svg.contains("currentColor"),
                "icon {required} should have currentColor normalized to #000"
            );
        }
    }

    #[test]
    fn parse_launch_query_handles_demo_params() {
        assert_eq!(
            parse_launch_query("?theme=dark&open=demo&view=reading"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::Dark),
                open_demo: true,
                reading_view: true,
            }
        );
        assert_eq!(
            parse_launch_query("?theme=light&open=demo"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::Light),
                open_demo: true,
                reading_view: false,
            }
        );
        assert_eq!(
            parse_launch_query("theme=DARK&reset=1&view=reading"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::Dark),
                open_demo: false,
                reading_view: true,
            }
        );
        assert_eq!(parse_launch_query(""), LaunchQuery::default());
        assert_eq!(parse_launch_query("?theme=sepia&open=other&view=grid"), LaunchQuery::default());
    }
}
