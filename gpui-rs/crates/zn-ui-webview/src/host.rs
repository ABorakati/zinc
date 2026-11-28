//! Cross-platform embedded native webview host built on `wry 0.53`.
//!
//! Creates a native child webview attached to a GPUI `Window` via `raw_window_handle::HasWindowHandle`
//! (Windows HWND -> WebView2, macOS NSView -> WKWebView, Linux X11 -> WebKitGTK), persists cookies
//! under Zinc's application data directory, tracks logical layout bounds, and hides the child view
//! cleanly whenever a tab is inactive or a GPUI modal/menu overlay is open.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

const MIN_ZOOM: f64 = 0.5;
const MAX_ZOOM: f64 = 2.5;
const ZOOM_STEP: f64 = 0.1;

/// Shared metadata updated from `wry` callbacks (navigation, load state, document title).
#[derive(Debug, Default)]
pub struct WebViewMeta {
    pub current_url: String,
    pub document_title: Option<String>,
    pub is_loading: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogicalBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl LogicalBounds {
    fn from_gpui(bounds: Bounds<Pixels>) -> Option<Self> {
        let x: f32 = bounds.origin.x.into();
        let y: f32 = bounds.origin.y.into();
        let w: f32 = bounds.size.width.into();
        let h: f32 = bounds.size.height.into();
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return None;
        }
        if w < 4.0 || h < 4.0 {
            return None;
        }
        Some(Self {
            x: x.round() as i32,
            y: y.round() as i32,
            width: w.round().max(1.0) as u32,
            height: h.round().max(1.0) as u32,
        })
    }

    fn to_wry_rect(self) -> Rect {
        Rect {
            position: LogicalPosition::new(self.x as f64, self.y as f64).into(),
            size: LogicalSize::new(self.width as f64, self.height as f64).into(),
        }
    }
}

/// Persistent browser profile directory for institutional sign-in cookies and storage.
pub fn webview_profile_dir() -> PathBuf {
    zn_ui_theme::platform::app_data_dir().join("webview-profile")
}

/// Owns a single child `wry::WebView` and its `WebContext`.
///
/// Field drop order matters: `webview` is declared BEFORE `_web_context` so the child view is
/// always destroyed before its backing `WebContext` is dropped.
pub struct NativeWebViewHost {
    tab_id: String,
    initial_url: Option<String>,
    webview: Option<WebView>,
    _web_context: Option<WebContext>,
    init_error: Option<String>,
    last_bounds: Option<LogicalBounds>,
    visible: bool,
    zoom_factor: f64,
    meta: Arc<Mutex<WebViewMeta>>,
}

impl NativeWebViewHost {
    pub fn new(tab_id: String, initial_url: Option<String>) -> Self {
        let meta = Arc::new(Mutex::new(WebViewMeta {
            current_url: initial_url.clone().unwrap_or_default(),
            document_title: None,
            is_loading: false,
        }));
        Self {
            tab_id,
            initial_url,
            webview: None,
            _web_context: None,
            init_error: None,
            last_bounds: None,
            visible: false,
            zoom_factor: 1.0,
            meta,
        }
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    pub fn clear_error_for_retry(&mut self) {
        self.init_error = None;
    }

    pub fn zoom_factor(&self) -> f64 {
        self.zoom_factor
    }

    pub fn current_url(&self) -> Option<String> {
        self.meta
            .lock()
            .ok()
            .map(|m| m.current_url.clone())
            .filter(|s| !s.is_empty())
    }

    pub fn document_title(&self) -> Option<String> {
        self.meta
            .lock()
            .ok()
            .and_then(|m| m.document_title.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn is_loading(&self) -> bool {
        self.meta.lock().map(|m| m.is_loading).unwrap_or(false)
    }

    /// Synchronize native child bounds and visibility with the GPUI layout box.
    ///
    /// Returns `true` if the host transitioned into an error state so the caller can trigger a
    /// GPUI repaint for the fallback UI.
    pub fn sync_with_window(
        &mut self,
        gpui_bounds: Bounds<Pixels>,
        window: &Window,
        desired_visible: bool,
    ) -> bool {
        let Some(logical_bounds) = LogicalBounds::from_gpui(gpui_bounds) else {
            self.set_visible(false);
            return false;
        };

        // Lazily create the child webview the first time it is visible inside valid bounds.
        if self.webview.is_none() {
            if !desired_visible || self.init_error.is_some() {
                return false;
            }
            let Some(url) = self.initial_url.clone() else {
                self.init_error = Some(
                    "There is no document or web address to open for this item.".to_owned(),
                );
                return true;
            };
            if let Err(user_msg) = self.create_child_webview(window, &url, logical_bounds) {
                self.init_error = Some(user_msg);
                return true;
            }
            self.last_bounds = Some(logical_bounds);
            self.visible = true;
            return false;
        }

        // Update bounds only when the content area actually moved or resized.
        if self.last_bounds != Some(logical_bounds) {
            if let Some(wv) = self.webview.as_ref() {
                if let Err(err) = wv.set_bounds(logical_bounds.to_wry_rect()) {
                    log::debug!("zn-ui-webview: set_bounds failed for {}: {err}", self.tab_id);
                } else {
                    self.last_bounds = Some(logical_bounds);
                }
            }
        }

        self.set_visible(desired_visible);
        false
    }

    /// Immediately show or hide the native child webview.
    pub fn set_visible(&mut self, visible: bool) {
        if let Some(wv) = self.webview.as_ref() {
            if self.visible != visible {
                if let Err(err) = wv.set_visible(visible) {
                    log::debug!(
                        "zn-ui-webview: set_visible({visible}) failed for {}: {err}",
                        self.tab_id
                    );
                } else {
                    self.visible = visible;
                }
            }
        } else {
            self.visible = false;
        }
    }

    pub fn go_back(&self) {
        if let Some(wv) = self.webview.as_ref() {
            let _ = wv.evaluate_script("window.history.back();");
        }
    }

    pub fn go_forward(&self) {
        if let Some(wv) = self.webview.as_ref() {
            let _ = wv.evaluate_script("window.history.forward();");
        }
    }

    pub fn reload(&self) {
        if let Some(wv) = self.webview.as_ref() {
            let _ = wv.reload();
        }
    }

    pub fn zoom_in(&mut self) -> f64 {
        self.set_zoom((self.zoom_factor + ZOOM_STEP).min(MAX_ZOOM))
    }

    pub fn zoom_out(&mut self) -> f64 {
        self.set_zoom((self.zoom_factor - ZOOM_STEP).max(MIN_ZOOM))
    }

    pub fn reset_zoom(&mut self) -> f64 {
        self.set_zoom(1.0)
    }

    pub fn set_zoom(&mut self, factor: f64) -> f64 {
        let clamped = (factor.clamp(MIN_ZOOM, MAX_ZOOM) * 100.0).round() / 100.0;
        self.zoom_factor = clamped;
        if let Some(wv) = self.webview.as_ref() {
            if let Err(err) = wv.zoom(clamped) {
                log::debug!("zn-ui-webview: zoom({clamped}) failed for {}: {err}", self.tab_id);
            }
        }
        clamped
    }

    fn create_child_webview(
        &mut self,
        window: &Window,
        url: &str,
        bounds: LogicalBounds,
    ) -> Result<(), String> {
        let raw_handle = HasWindowHandle::window_handle(window).map_err(|err| {
            log::warn!("zn-ui-webview: unable to obtain parent window handle: {err}");
            "This page couldn't be displayed inside the app. You can still view it in your browser."
                .to_owned()
        })?;

        match raw_handle.as_raw() {
            #[cfg(target_os = "windows")]
            RawWindowHandle::Win32(_) => {}
            #[cfg(target_os = "macos")]
            RawWindowHandle::AppKit(_) => {}
            #[cfg(all(unix, not(target_os = "macos")))]
            RawWindowHandle::Xlib(_) => {}
            other => {
                log::warn!(
                    "zn-ui-webview: embedded view not supported for window handle {:?}",
                    other
                );
                return Err(
                    "Embedded pages aren't available in this display session yet. Use Open in Browser instead."
                        .to_owned(),
                );
            }
        }

        let profile_dir = webview_profile_dir();
        if let Err(err) = std::fs::create_dir_all(&profile_dir) {
            log::warn!(
                "zn-ui-webview: could not create profile directory {:?}: {err}",
                profile_dir
            );
        }

        let mut web_context = WebContext::new(Some(profile_dir));
        let load_meta = Arc::clone(&self.meta);
        let title_meta = Arc::clone(&self.meta);
        let tab_id = self.tab_id.clone();

        let built = catch_unwind(AssertUnwindSafe(|| {
            WebViewBuilder::new_with_web_context(&mut web_context)
                .with_id(&tab_id)
                .with_url(url)
                .with_bounds(bounds.to_wry_rect())
                .with_visible(true)
                .with_focused(false)
                .with_clipboard(true)
                .with_back_forward_navigation_gestures(true)
                .with_on_page_load_handler(move |event, loaded_url| {
                    if let Ok(mut meta) = load_meta.lock() {
                        match event {
                            PageLoadEvent::Started => {
                                meta.is_loading = true;
                                if !loaded_url.is_empty() {
                                    meta.current_url = loaded_url;
                                }
                            }
                            PageLoadEvent::Finished => {
                                meta.is_loading = false;
                                if !loaded_url.is_empty() {
                                    meta.current_url = loaded_url;
                                }
                            }
                        }
                    }
                })
                .with_document_title_changed_handler(move |doc_title| {
                    if let Ok(mut meta) = title_meta.lock() {
                        let trimmed = doc_title.trim();
                        if !trimmed.is_empty() {
                            meta.document_title = Some(trimmed.to_owned());
                        }
                    }
                })
                .with_new_window_req_handler(|target_url, _features| {
                    let lower = target_url.trim().to_ascii_lowercase();
                    if lower.starts_with("https://") || lower.starts_with("http://") {
                        NewWindowResponse::Allow
                    } else {
                        NewWindowResponse::Deny
                    }
                })
                .build_as_child(window)
        }));

        match built {
            Ok(Ok(webview)) => {
                if (self.zoom_factor - 1.0).abs() > f64::EPSILON {
                    let _ = webview.zoom(self.zoom_factor);
                }
                self.webview = Some(webview);
                self._web_context = Some(web_context);
                Ok(())
            }
            Ok(Err(err)) => {
                log::warn!(
                    "zn-ui-webview: failed to initialize embedded view for {}: {err}",
                    self.tab_id
                );
                Err(
                    "This page couldn't be displayed inside the app. You can still view it in your browser."
                        .to_owned(),
                )
            }
            Err(_) => {
                log::warn!(
                    "zn-ui-webview: embedded view initialization panicked for {}",
                    self.tab_id
                );
                Err(
                    "This page couldn't be displayed inside the app. You can still view it in your browser."
                        .to_owned(),
                )
            }
        }
    }
}

impl Drop for NativeWebViewHost {
    fn drop(&mut self) {
        if let Some(wv) = self.webview.take() {
            let _ = wv.set_visible(false);
            drop(wv);
        }
        self._web_context.take();
    }
}
