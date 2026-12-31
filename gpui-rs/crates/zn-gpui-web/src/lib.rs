//! Pure-Rust Zinc GPUI browser/WebAssembly host (`zn-gpui-web`).
//!
//! Thin WASM platform host that mounts the exact desktop [`zn_gpui_app::ZincApp`] onto Zed's
//! `gpui_web` + `gpui_wgpu` backend, backed by `@sqlite.org/sqlite-wasm` via [`js_sql::JsSqlBackend`],
//! auto-embedded Lucide SVG icons, and an embedded demo PDF registered in `zn-ui-reader`.

pub mod js_sql;

use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, AppContext as _, Bounds, Focusable, WindowBounds, WindowOptions, px, size};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_gpui_app::{
    Quit, ZincApp,
    window_open::{self, Attempt},
};
use zn_ui_state::AppState;
use zn_ui_theme::{ThemeMode, ZincAssets, bind_text_input_keys, register_bundled_fonts};

/// Startup options parsed from the browser URL query string (`?theme=dark|light`, `?open=demo`,
/// `?view=reading`, `?item=<key>`, `?attachment=<key>`) or its fragment (`#item=<key>&attachment=<key>`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LaunchQuery {
    pub theme_mode: Option<ThemeMode>,
    pub open_demo: bool,
    pub reading_view: bool,
    /// Item to reveal and select at startup, in its original case (`ABCD2345`).
    pub item_key: Option<String>,
    /// Optional attachment key to open in the Reader at startup (`EFGH6789`).
    pub attachment_key: Option<String>,
}

/// Decode `%XX` escapes; any other byte is kept as it is.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An item key from a URL parameter: trimmed, percent-decoded, ASCII letters and digits only.
/// The case is kept, because item keys are upper case (`ABCD2345`).
fn parse_item_key(raw: &str) -> Option<String> {
    let decoded = percent_decode(raw.trim());
    let key = decoded.trim();
    (!key.is_empty() && key.len() <= 64 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| key.to_owned())
}

/// Parse URL query parameters (`?a=1&b=2`) or a URL fragment (`#a=1&b=2`) for launching the
/// WebAssembly app.
pub fn parse_launch_query(search: &str) -> LaunchQuery {
    let mut out = LaunchQuery::default();
    let trimmed = search.trim().trim_start_matches(['?', '#']);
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
        if key == "item" {
            out.item_key = parse_item_key(raw_val);
            continue;
        }
        if key == "attachment" || key == "openattachment" {
            out.attachment_key = parse_item_key(raw_val);
            continue;
        }
        let val = raw_val.trim().to_ascii_lowercase();
        match key.as_str() {
            "theme" => match val.as_str() {
                "dark" => out.theme_mode = Some(ThemeMode::Dark),
                "light" => out.theme_mode = Some(ThemeMode::Light),
                "system" => out.theme_mode = Some(ThemeMode::System),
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

#[cfg(target_arch = "wasm32")]
static DB_RELOAD_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Bumped by [`zinc_reveal_item`]; the app's 250 ms poll reveals [`REVEAL_ITEM_REQUEST`] when it moves.
#[cfg(target_arch = "wasm32")]
static REVEAL_ITEM_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "wasm32")]
static REVEAL_ITEM_REQUEST: std::sync::Mutex<Option<(String, Option<String>)>> =
    std::sync::Mutex::new(None);

/// Pending toast notifications pushed from `bootstrap.js` (e.g. after async metadata retrieval).
#[cfg(target_arch = "wasm32")]
static TOAST_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "wasm32")]
static PENDING_TOASTS: std::sync::Mutex<Vec<(String, Option<String>, String)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_name = js_retrieve_metadata_for_pdfs)]
    fn js_retrieve_metadata_for_pdfs(keys_json: &str) -> Result<bool, wasm_bindgen::JsValue>;

    #[wasm_bindgen(catch, js_name = js_retrieve_metadata_from_child_pdf)]
    fn js_retrieve_metadata_from_child_pdf(
        parent_key: &str,
        attachment_key: &str,
    ) -> Result<bool, wasm_bindgen::JsValue>;

    #[wasm_bindgen(catch, js_name = js_add_by_identifier)]
    fn js_add_by_identifier(
        identifier: &str,
        collection_key: Option<&str>,
    ) -> Result<bool, wasm_bindgen::JsValue>;

    #[wasm_bindgen(catch, js_name = js_library_owned_elsewhere)]
    fn js_library_owned_elsewhere() -> Result<bool, wasm_bindgen::JsValue>;
}

#[cfg(target_arch = "wasm32")]
fn web_retrieve_metadata_dispatch(keys: &[String]) -> bool {
    let Ok(json) = serde_json::to_string(keys) else {
        return false;
    };
    js_retrieve_metadata_for_pdfs(&json).unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
fn web_retrieve_metadata_from_child_dispatch(parent_key: &str, attachment_key: &str) -> bool {
    js_retrieve_metadata_from_child_pdf(parent_key, attachment_key).unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
fn web_add_by_identifier_dispatch(identifier: &str, collection_key: Option<&str>) -> bool {
    js_add_by_identifier(identifier, collection_key).unwrap_or(false)
}

/// Returns true when the page protocol indicates a browser extension origin
/// (`chrome-extension:`, `moz-extension:`, `safari-web-extension:`).
pub fn is_extension_protocol(protocol: &str) -> bool {
    matches!(
        protocol.trim().to_ascii_lowercase().as_str(),
        "chrome-extension:" | "moz-extension:" | "safari-web-extension:"
    )
}

fn is_extension_context() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(protocol) = win.location().protocol() {
                return is_extension_protocol(&protocol);
            }
        }
    }
    false
}

/// Shown in the extension's library tab, which works on a copy of the library.
const EXTENSION_READ_ONLY_REASON: &str = "This library tab is read-only because changes made here \
     cannot be saved. Make changes in the Zinc app. Saving pages with the Zinc button still works.";

/// Shown in a second web app tab: only the first one may write the library stored in the browser.
const SECOND_TAB_READ_ONLY_REASON: &str = "Zinc is open in another tab, so this tab is read-only. \
     To make changes here, close the other tab and reload this page.";

/// Why this page must not accept edits: nothing would save them.
fn read_only_reason(is_extension: bool, owned_by_another_tab: bool) -> Option<&'static str> {
    if is_extension {
        Some(EXTENSION_READ_ONLY_REASON)
    } else if owned_by_another_tab {
        Some(SECOND_TAB_READ_ONLY_REASON)
    } else {
        None
    }
}

fn apply_host_write_policy(state: &mut AppState, reason: Option<&str>) {
    if let Some(reason) = reason {
        state.library_read_only = true;
        state.library_read_only_reason = Some(reason.to_owned());
    }
}

/// True when `bootstrap.js` found that another tab holds the stored library.
fn library_owned_by_another_tab() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        js_library_owned_elsewhere().unwrap_or(false)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

/// Signal the running GPUI app to reload items, collections, and tags from SQLite
/// after `bootstrap.js` swaps in a fresher database snapshot from the extension bridge.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn zinc_notify_db_changed() {
    DB_RELOAD_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Register raw PDF bytes fetched from the extension bridge / Desktop HTTP under `path` so
/// `zn-ui-reader` opens the real PDF in browser memory instead of falling back to the demo PDF.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn zinc_register_memory_pdf(path: String, bytes: &[u8]) {
    let trimmed = path.trim();
    if trimmed.is_empty() || bytes.is_empty() {
        return;
    }
    zn_ui_reader::register_memory_pdf(trimmed.to_owned(), bytes.to_vec());
}

/// Display a native Zinc toast from `bootstrap.js` (e.g. when async metadata retrieval finishes).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn zinc_notify_toast(title: String, detail: Option<String>, kind: String) {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return;
    }
    PENDING_TOASTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((trimmed.to_owned(), detail, kind));
    TOAST_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Reveal and select the item `key` in the library list, optionally opening `attachment_key`
/// in the Reader (called by `bootstrap.js`, e.g. for "Open in Web" from the browser extension).
/// A key the library has not loaded yet is kept and revealed after the next database reload.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn zinc_reveal_item(key: String, attachment_key: Option<String>) {
    let Some(key) = parse_item_key(&key) else {
        return;
    };
    let att = attachment_key.as_deref().and_then(parse_item_key);
    *REVEAL_ITEM_REQUEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((key, att));
    REVEAL_ITEM_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Reveal `key` now (optionally opening `attachment_key`), or keep it until the real library is
/// loaded (`bootstrap.js` swaps in the Desktop / OPFS database, then calls `zinc_notify_db_changed`).
fn reveal_or_queue(
    s: &mut AppState,
    key: String,
    attachment_key: Option<String>,
    cx: &mut gpui::Context<AppState>,
) {
    if !s.reveal_item_when_loaded(&key, attachment_key.clone(), cx) {
        s.queue_reveal_when_loaded(key, attachment_key);
    }
}

fn read_launch_query() -> LaunchQuery {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let location = win.location();
            let mut out = location
                .search()
                .map(|search| parse_launch_query(&search))
                .unwrap_or_default();
            if (out.item_key.is_none() || out.attachment_key.is_none())
                && let Ok(hash) = location.hash()
            {
                let from_hash = parse_launch_query(&hash);
                if out.item_key.is_none() {
                    out.item_key = from_hash.item_key;
                }
                if out.attachment_key.is_none() {
                    out.attachment_key = from_hash.attachment_key;
                }
            }
            return out;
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
        let platform = std::rc::Rc::new(gpui_web::WebPlatform::new_with_backend_and_font_fallback(
            false,
            gpui_web::WebBackendPreference::Auto,
            gpui_web::CanvasFontFallback::EmojiAndCjk,
        ));
        gpui::Application::with_platform(platform)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        gpui_platform::application()
    }
}

fn bind_desktop_keys(cx: &mut App) {
    // The app's own shortcuts (and the person's changes to them) are bound by `ZincApp::new`.
    bind_text_input_keys(cx);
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
    let is_extension = is_extension_context();
    if !is_extension {
        zn_ui_reader::register_memory_pdf(DEMO_PDF_URI, DEMO_PDF_BYTES.to_vec());
    }
    #[cfg(target_arch = "wasm32")]
    if is_extension {
        zn_ui_state::register_web_retrieve_metadata_hook(web_retrieve_metadata_dispatch);
        zn_ui_state::register_web_retrieve_metadata_from_child_hook(
            web_retrieve_metadata_from_child_dispatch,
        );
        zn_ui_state::register_web_add_by_identifier_hook(web_add_by_identifier_dispatch);
    }
    let launch = read_launch_query();
    let read_only = read_only_reason(is_extension, library_owned_by_another_tab());

    create_application()
        .with_assets(ZincAssets::from_embedded(embedded_svg_icons()))
        .run(move |cx: &mut App| {
            register_bundled_fonts(cx);
            bind_desktop_keys(cx);
            cx.set_reduce_motion(zn_ui_theme::platform::system_reduces_motion());

            let app_state = cx.new(|_cx| {
                let db = open_web_backend();
                // Standalone web demo seeds 6 sample items when empty; browser extension pages
                // load the user's real Desktop or Browser OPFS library and must never invent demo papers.
                let is_demo = !is_extension;
                let mut st = AppState::open_with_backend(
                    db,
                    "web://library.sqlite".to_owned(),
                    is_demo,
                    is_demo,
                )
                .expect("failed to initialize Zinc library state");
                if is_demo {
                    let _ = st.db().execute(
                        "UPDATE attachments SET path = ? WHERE path IS NULL AND content_type = 'application/pdf'",
                        &[SqlValue::Text(DEMO_PDF_URI.to_owned())],
                    );
                }
                if let Some(mode) = launch.theme_mode {
                    st.theme_mode = mode;
                }
                if launch.reading_view {
                    st.reader_open_reading_view = true;
                }
                apply_host_write_policy(&mut st, read_only);
                st
            });

            #[cfg(target_arch = "wasm32")]
            {
                let state_poll = app_state.clone();
                let mut seen_db_gen = DB_RELOAD_GENERATION.load(Ordering::SeqCst);
                // Starts at zero so a `zinc_reveal_item` call made before this poll runs counts.
                let mut seen_reveal_gen = 0;
                let mut seen_toast_gen = 0;
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                        let db_gen = DB_RELOAD_GENERATION.load(Ordering::SeqCst);
                        if is_extension && db_gen != seen_db_gen {
                            seen_db_gen = db_gen;
                            let _ = state_poll.update(cx, |s, cx| {
                                s.reload_all_sync();
                                // A deep link or `zinc_reveal_item` waiting for this library.
                                s.replay_pending_reveal(cx);
                                cx.notify();
                            });
                        }
                        let reveal_gen = REVEAL_ITEM_GENERATION.load(Ordering::SeqCst);
                        if reveal_gen != seen_reveal_gen {
                            seen_reveal_gen = reveal_gen;
                            let req = REVEAL_ITEM_REQUEST
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .take();
                            if let Some((key, att)) = req {
                                let _ = state_poll.update(cx, |s, cx| {
                                    reveal_or_queue(s, key, att, cx)
                                });
                            }
                        }
                        let toast_gen = TOAST_GENERATION.load(Ordering::SeqCst);
                        if toast_gen != seen_toast_gen {
                            seen_toast_gen = toast_gen;
                            let toasts = {
                                let mut guard = PENDING_TOASTS
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                std::mem::take(&mut *guard)
                            };
                            if !toasts.is_empty() {
                                let _ = state_poll.update(cx, |s, cx| {
                                    for (title, detail, kind) in toasts {
                                        let toast_kind = match kind.as_str() {
                                            "success" => zn_ui_state::types::ToastKind::Success,
                                            "error" => zn_ui_state::types::ToastKind::Error,
                                            _ => zn_ui_state::types::ToastKind::Info,
                                        };
                                        s.toast(title, detail, toast_kind, cx);
                                    }
                                });
                            }
                        }
                    }
                })
                .detach();
            }

            if let Some(key) = launch.item_key.clone() {
                // In extension mode, `bootstrap.js` preloads the attachment's real PDF bytes
                // right after `init()` and then calls `zinc_reveal_item(key, attachmentKey)`;
                // reveal & select the item immediately on frame 1 so the list highlights it.
                let open_att_now = if is_extension {
                    None
                } else {
                    launch.attachment_key.clone()
                };
                app_state.update(cx, |s, cx| reveal_or_queue(s, key, open_att_now, cx));
            }

            app_state.update(cx, |s, cx| s.init_ui_locale_from_os(cx));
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
            let state_view = app_state.clone();
            let attempt = Attempt::new(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |_window, cx| cx.new(|cx| ZincApp::new(state_view, cx)),
            );
            window_open::open_window(vec![attempt], cx, move |window, cx| {
                if let Ok(win) = window {
                    // Keep `ThemeMode::System` in sync with the browser's `prefers-color-scheme`,
                    // both at startup and whenever the user switches OS/browser appearance live.
                    let state = app_state;
                    let _ = win.update(cx, |view, window, cx| {
                        let appearance = window.appearance();
                        state.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                        let state_obs = state.clone();
                        window
                            .observe_window_appearance(move |window, cx| {
                                let appearance = window.appearance();
                                state_obs
                                    .update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                            })
                            .detach();

                        let fh = view.focus_handle(cx);
                        window.focus(&fh, cx);
                    });
                }
                cx.activate(true);
            })
            .detach();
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

        let columnar = r#"{"cols":["id","title","blob","empty"],"rows":[[1,"a",{"__blob__":[1,2]},null],[2,"b",{"__blob__":[]},null]]}"#;
        let col_rows = decode_rows_json(columnar).expect("decode columnar rows");
        assert_eq!(col_rows.len(), 2);
        assert_eq!(col_rows[1].get_i64("id"), Some(2));
        assert_eq!(col_rows[0].get_str("title"), Some("a"));
        assert_eq!(col_rows[0].get_blob("blob"), Some(&[1u8, 2][..]));
        assert_eq!(col_rows[1].get("empty"), Some(&SqlValue::Null));
        assert_eq!(
            decode_rows_json(r#"{"cols":["id"],"rows":[]}"#).expect("empty columnar"),
            Vec::new()
        );
        assert!(decode_rows_json(r#"{"cols":["a","b"],"rows":[[1]]}"#).is_err());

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
                item_key: None,
                attachment_key: None,
            }
        );
        assert_eq!(
            parse_launch_query("?theme=light&open=demo"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::Light),
                open_demo: true,
                reading_view: false,
                item_key: None,
                attachment_key: None,
            }
        );
        assert_eq!(
            parse_launch_query("theme=DARK&reset=1&view=reading"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::Dark),
                open_demo: false,
                reading_view: true,
                item_key: None,
                attachment_key: None,
            }
        );
        assert_eq!(
            parse_launch_query("?theme=system"),
            LaunchQuery {
                theme_mode: Some(ThemeMode::System),
                open_demo: false,
                reading_view: false,
                item_key: None,
                attachment_key: None,
            }
        );
        assert_eq!(parse_launch_query(""), LaunchQuery::default());
        assert_eq!(parse_launch_query("?theme=sepia&open=other&view=grid"), LaunchQuery::default());
    }

    #[test]
    fn parse_launch_query_reads_item_and_attachment_keys_in_their_case() {
        let item = |q: &str| parse_launch_query(q).item_key;
        assert_eq!(item("?item=ABCD1234").as_deref(), Some("ABCD1234"));
        assert_eq!(
            item("?mode=browser&item=XY123456").as_deref(),
            Some("XY123456")
        );
        assert_eq!(item("#item=PQ789012").as_deref(), Some("PQ789012"));
        assert_eq!(item("#foo=1&item=PQ789012").as_deref(), Some("PQ789012"));
        assert_eq!(item("?ITEM=%20AB12CD34%20").as_deref(), Some("AB12CD34"));
        assert_eq!(item("?item="), None);
        assert_eq!(item("?item=%20"), None);
        assert_eq!(item("?item=../etc"), None);
        assert_eq!(item("?theme=dark"), None);

        let parsed = parse_launch_query("?mode=browser&item=ITEM0001&attachment=ATT0009");
        assert_eq!(parsed.item_key.as_deref(), Some("ITEM0001"));
        assert_eq!(parsed.attachment_key.as_deref(), Some("ATT0009"));

        let from_hash = parse_launch_query("#item=ITEM0002&openAttachment=ATT0010");
        assert_eq!(from_hash.item_key.as_deref(), Some("ITEM0002"));
        assert_eq!(from_hash.attachment_key.as_deref(), Some("ATT0010"));
    }

    #[test]
    fn pages_that_cannot_save_open_read_only_and_the_first_web_tab_stays_writable() {
        for (is_extension, owned_elsewhere, read_only) in [
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            let mut state = AppState::open_with_backend(
                open_web_backend(),
                ":memory:".to_owned(),
                true,
                false,
            )
            .expect("in-memory library state");
            apply_host_write_policy(&mut state, read_only_reason(is_extension, owned_elsewhere));
            assert_eq!(state.is_active_library_readonly(), read_only);
            assert_eq!(state.library_read_only_reason.is_some(), read_only);
        }
    }

    #[test]
    fn extension_protocol_detection_matches_browser_extensions_only() {
        assert!(is_extension_protocol("chrome-extension:"));
        assert!(is_extension_protocol("moz-extension:"));
        assert!(is_extension_protocol("safari-web-extension:"));
        assert!(is_extension_protocol("CHROME-EXTENSION:"));
        assert!(!is_extension_protocol("https:"));
        assert!(!is_extension_protocol("http:"));
        assert!(!is_extension_protocol("file:"));
    }
}
