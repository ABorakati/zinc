//! Cross-platform embedded native webview host built on `wry 0.58`.
//!
//! Creates a native child webview attached to a GPUI `Window` via `raw_window_handle::HasWindowHandle`
//! (Windows HWND -> WebView2, macOS NSView -> WKWebView, Linux X11 -> WebKitGTK), persists cookies
//! under Zinc's application data directory, tracks logical layout bounds, and hides the child view
//! cleanly whenever a tab is inactive or a GPUI modal/menu overlay is open.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use crate::capture::{Capture, CaptureEvent, FIND_PDF_LINK, download_script, same_origin};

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
    /// A creation request has been queued or is running; do not queue another.
    creating: bool,
    pending_create: Option<CreateRequest>,
    create_hook: Option<CreateHook>,
    /// Set when a test hook stood in for the real native view and finished.
    hook_ready: bool,
    /// The address changed while the native view was being built; load the new one afterwards.
    retarget_after_create: bool,
    /// Set only for the library sign-in tab: saves the PDF the publisher offers.
    capture: Option<Arc<Capture>>,
}

/// Stand-in for the native view creation step, used only by tests. Receives the tab id and the
/// address and returns `Ok(())` when the pretend view is ready.
#[doc(hidden)]
pub type CreateHook = Rc<dyn Fn(&str, &str) -> Result<(), String>>;

/// The parent window's raw handle, kept so the view can be built later without borrowing GPUI.
struct ParentWindow(RawWindowHandle);

impl HasWindowHandle for ParentWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the handle came from the live GPUI window, which outlives the tab that asked
        // for the view; creation is queued right after the handle was read.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

/// Everything needed to build the native view without touching GPUI state.
pub struct CreateRequest {
    tab_id: String,
    url: String,
    bounds: LogicalBounds,
    parent: Option<ParentWindow>,
    meta: Arc<Mutex<WebViewMeta>>,
    hook: Option<CreateHook>,
    capture: Option<Arc<Capture>>,
}

/// Result of [`CreateRequest::run`], applied back to the host with `finish_create`.
pub struct CreateOutcome {
    bounds: LogicalBounds,
    result: Result<Option<(WebView, WebContext)>, String>,
}

impl CreateRequest {
    /// Build the native view. This can run a nested Windows message loop for a moment, so it must
    /// never be called while GPUI or the host cell is borrowed.
    pub fn run(self) -> CreateOutcome {
        let bounds = self.bounds;
        let result = if let Some(hook) = self.hook.as_ref() {
            hook(&self.tab_id, &self.url).map(|()| None)
        } else {
            match self.parent.as_ref() {
                Some(parent) => build_native_webview(
                    parent,
                    &self.tab_id,
                    &self.url,
                    bounds,
                    &self.meta,
                    self.capture.as_ref(),
                )
                .map(Some),
                None => Err(GENERIC_VIEW_ERROR.to_owned()),
            }
        };
        CreateOutcome { bounds, result }
    }
}

const GENERIC_VIEW_ERROR: &str =
    "This page couldn't be displayed inside the app. You can still view it in your browser.";

const WAYLAND_VIEW_ERROR: &str = "Inline WebKitGTK pages require XWayland (launch Zinc with GDK_BACKEND=x11 or WINIT_UNIX_BACKEND=x11). Use Open in Browser instead — it works natively on Wayland via /reader/*.";

/// Queue the native view creation on GPUI's foreground executor, outside any App borrow.
///
/// Call this after the paint pass that made the host ask for a view. Creating a WebView2 child
/// runs a nested Windows message loop; if that happened while GPUI held its App borrow, window
/// messages (hover, timers, queued tasks) would re-enter GPUI and abort the process.
/// `on_done` runs after the host has been updated so the caller can repaint.
pub fn spawn_pending_create(
    host: &Rc<RefCell<NativeWebViewHost>>,
    cx: &mut gpui::App,
    on_done: impl FnOnce(&mut gpui::AsyncApp) + 'static,
) {
    let Some(request) = host.borrow_mut().take_pending_create() else {
        return;
    };
    let weak: Weak<RefCell<NativeWebViewHost>> = Rc::downgrade(host);
    cx.spawn(async move |cx| {
        if weak.upgrade().is_none() {
            return;
        }
        // No host or GPUI borrow is held while the view is built.
        let outcome = request.run();
        match weak.upgrade() {
            Some(host) => {
                host.borrow_mut().finish_create(outcome);
                on_done(cx);
            }
            // The tab closed while the view was being built; drop it here, outside any borrow.
            None => drop(outcome),
        }
    })
    .detach();
}

fn classify_parent_handle(raw: RawWindowHandle) -> Result<ParentWindow, String> {
    match raw {
        #[cfg(target_os = "windows")]
        raw @ RawWindowHandle::Win32(_) => Ok(ParentWindow(raw)),
        #[cfg(target_os = "macos")]
        raw @ RawWindowHandle::AppKit(_) => Ok(ParentWindow(raw)),
        #[cfg(all(unix, not(target_os = "macos")))]
        raw @ RawWindowHandle::Xlib(_) => Ok(ParentWindow(raw)),
        RawWindowHandle::Wayland(_) => {
            log::info!(
                "zn-ui-webview: Wayland window handle detected; inline WebKitGTK embedding requires XWayland (GDK_BACKEND=x11 or WINIT_UNIX_BACKEND=x11); recommend Open in Browser (/reader/*)"
            );
            Err(WAYLAND_VIEW_ERROR.to_owned())
        }
        other => {
            log::warn!(
                "zn-ui-webview: embedded view not supported for window handle {:?}",
                other
            );
            Err(
                "Embedded pages aren't available in this display session yet. Use Open in Browser instead."
                    .to_owned(),
            )
        }
    }
}

fn parent_window(window: &Window) -> Result<ParentWindow, String> {
    let raw_handle = HasWindowHandle::window_handle(window).map_err(|err| {
        log::warn!("zn-ui-webview: unable to obtain parent window handle: {err}");
        GENERIC_VIEW_ERROR.to_owned()
    })?;
    classify_parent_handle(raw_handle.as_raw())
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
            creating: false,
            pending_create: None,
            create_hook: None,
            hook_ready: false,
            retarget_after_create: false,
            capture: None,
        }
    }

    /// Point the view at a new address (for example once the local server's port is known).
    /// A view that already exists navigates there; one that is still waiting or being built
    /// uses the new address when it is created.
    pub fn retarget(&mut self, url: Option<String>) {
        self.initial_url = url.clone();
        self.init_error = None;
        if let (Ok(mut meta), Some(u)) = (self.meta.lock(), url.as_ref()) {
            meta.current_url = u.clone();
        }
        if let (Some(req), Some(u)) = (self.pending_create.as_mut(), url.as_ref()) {
            req.url = u.clone();
        }
        if self.creating && self.pending_create.is_none() {
            self.retarget_after_create = true;
        }
        if let (Some(wv), Some(u)) = (self.webview.as_ref(), url.as_ref()) {
            if let Err(err) = wv.load_url(u) {
                log::debug!("zn-ui-webview: load_url failed for {}: {err}", self.tab_id);
            }
        }
    }

    /// Replace the real native view creation with `hook` (tests only).
    #[doc(hidden)]
    pub fn set_create_hook(&mut self, hook: CreateHook) {
        self.create_hook = Some(hook);
    }

    /// Whether the embedded view exists (or a test hook stood in for it).
    #[doc(hidden)]
    pub fn is_ready(&self) -> bool {
        self.webview.is_some() || self.hook_ready
    }

    /// Take the creation request queued by `sync_with_window`, if any.
    pub fn take_pending_create(&mut self) -> Option<CreateRequest> {
        self.pending_create.take()
    }

    /// Store the outcome of [`CreateRequest::run`].
    pub fn finish_create(&mut self, outcome: CreateOutcome) {
        self.creating = false;
        match outcome.result {
            Ok(built) => {
                match built {
                    Some((webview, web_context)) => {
                        if (self.zoom_factor - 1.0).abs() > f64::EPSILON {
                            let _ = webview.zoom(self.zoom_factor);
                        }
                        if self.retarget_after_create {
                            self.retarget_after_create = false;
                            if let Some(u) = self.initial_url.as_deref() {
                                let _ = webview.load_url(u);
                            }
                        }
                        self.webview = Some(webview);
                        self._web_context = Some(web_context);
                    }
                    None => self.hook_ready = true,
                }
                self.last_bounds = Some(outcome.bounds);
                self.visible = true;
            }
            Err(user_msg) => self.init_error = Some(user_msg),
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

        // Ask for the child webview the first time it is visible inside valid bounds. The view is
        // built later by `spawn_pending_create`, never here: this runs inside GPUI's paint.
        if self.webview.is_none() && !self.hook_ready {
            if !desired_visible || self.init_error.is_some() || self.creating {
                return false;
            }
            let Some(url) = self.initial_url.clone() else {
                log::warn!(
                    "zn-ui-webview: no document or web address to open for tab {}",
                    self.tab_id
                );
                self.init_error = Some(
                    "There is no document or web address to open for this item.".to_owned(),
                );
                return true;
            };
            let parent = if self.create_hook.is_some() {
                None
            } else {
                match parent_window(window) {
                    Ok(parent) => Some(parent),
                    Err(user_msg) => {
                        self.init_error = Some(user_msg);
                        return true;
                    }
                }
            };
            self.creating = true;
            self.pending_create = Some(CreateRequest {
                tab_id: self.tab_id.clone(),
                url,
                bounds: logical_bounds,
                parent,
                meta: Arc::clone(&self.meta),
                hook: self.create_hook.clone(),
                capture: self.capture.clone(),
            });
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

    /// Make this the library sign-in view: it saves the publisher's PDF through its own
    /// downloads (see `capture`). Call before the native view is built; other tabs keep the
    /// browser's default download behaviour.
    pub fn enable_institutional_capture(&mut self) {
        if self.capture.is_none() {
            let root = zn_ui_theme::platform::app_data_dir().join("webview-downloads");
            self.capture = Some(Arc::new(Capture::new(&root, &self.tab_id)));
        }
    }

    /// What the sign-in view reported since the last call.
    pub fn take_capture_events(&self) -> Vec<CaptureEvent> {
        self.capture.as_ref().map(|c| c.take()).unwrap_or_default()
    }

    /// Ask the page for its PDF link; the answer arrives as `CaptureEvent::Link`. Returns
    /// `false` when there is no native view yet.
    pub fn find_pdf_link(&self) -> bool {
        let (Some(wv), Some(capture)) = (self.webview.as_ref(), self.capture.as_ref()) else {
            return false;
        };
        let capture = Arc::clone(capture);
        // The answer names the page it came from, so a late one can be told from a current one.
        let page = self.current_url();
        wv.evaluate_script_with_callback(FIND_PDF_LINK, move |raw| {
            capture.page_checked(page.clone(), &raw)
        })
        .is_ok()
    }

    /// Fetch `url`: as a download when it is on the page's own site (the page's sign-in cookies
    /// apply), otherwise by navigating there.
    pub fn open_pdf_target(&self, url: &str) {
        let Some(wv) = self.webview.as_ref() else { return };
        let on_page_site = self.current_url().is_some_and(|page| same_origin(&page, url));
        let result = if on_page_site {
            wv.evaluate_script(&download_script(url))
        } else {
            wv.load_url(url)
        };
        if let Err(err) = result {
            log::debug!("zn-ui-webview: opening PDF failed for {}: {err}", self.tab_id);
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

}

/// Build the native child view. May run a nested message loop: call it with no GPUI or host
/// borrow held (see [`spawn_pending_create`]).
fn build_native_webview(
    parent: &ParentWindow,
    tab_id: &str,
    url: &str,
    bounds: LogicalBounds,
    meta: &Arc<Mutex<WebViewMeta>>,
    capture: Option<&Arc<Capture>>,
) -> Result<(WebView, WebContext), String> {
    {
        let profile_dir = webview_profile_dir();
        if let Err(err) = std::fs::create_dir_all(&profile_dir) {
            log::warn!(
                "zn-ui-webview: could not create profile directory {:?}: {err}",
                profile_dir
            );
        }

        let mut web_context = WebContext::new(Some(profile_dir));
        let load_meta = Arc::clone(meta);
        let title_meta = Arc::clone(meta);
        let load_capture = capture.cloned();

        let built = catch_unwind(AssertUnwindSafe(|| {
            let builder = WebViewBuilder::new_with_web_context(&mut web_context)
                .with_id(tab_id)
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
                    if matches!(event, PageLoadEvent::Finished) {
                        if let Some(capture) = &load_capture {
                            capture.push(CaptureEvent::PageLoaded);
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
                });
            // Only the sign-in view saves downloads; the others keep the browser's defaults.
            let builder = match capture {
                Some(capture) => {
                    let started = Arc::clone(capture);
                    let finished = Arc::clone(capture);
                    builder
                        .with_download_started_handler(move |url, path| {
                            started.start_download(&url, path)
                        })
                        .with_download_completed_handler(move |url, path, ok| {
                            finished.finish_download(&url, path.as_deref(), ok)
                        })
                }
                None => builder,
            };
            builder.build_as_child(parent)
        }));

        match built {
            Ok(Ok(webview)) => Ok((webview, web_context)),
            Ok(Err(err)) => {
                log::warn!(
                    "zn-ui-webview: failed to initialize embedded view for {tab_id}: {err}"
                );
                Err(GENERIC_VIEW_ERROR.to_owned())
            }
            Err(_) => {
                log::warn!(
                    "zn-ui-webview: embedded view initialization panicked for {tab_id}"
                );
                Err(GENERIC_VIEW_ERROR.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_handle_returns_clear_xwayland_and_browser_guidance() {
        let handle = RawWindowHandle::Wayland(raw_window_handle::WaylandWindowHandle::new(
            std::ptr::NonNull::<std::ffi::c_void>::dangling(),
        ));
        let err = classify_parent_handle(handle)
            .err()
            .expect("Wayland handle should return guidance error");
        assert!(err.contains("XWayland"), "missing XWayland hint: {err}");
        assert!(err.contains("GDK_BACKEND=x11"), "missing GDK_BACKEND hint: {err}");
        assert!(
            err.contains("WINIT_UNIX_BACKEND=x11"),
            "missing WINIT_UNIX_BACKEND hint: {err}"
        );
        assert!(
            err.contains("Open in Browser"),
            "missing Open in Browser recommendation: {err}"
        );
        assert!(err.contains("/reader/*"), "missing /reader/* note: {err}");
    }
}
