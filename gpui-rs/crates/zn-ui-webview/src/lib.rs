//! Cross-platform embedded native webview tab for HTML snapshots, EPUBs, and institutional
//! library sign-in.

#[cfg(not(target_arch = "wasm32"))]
mod capture;
#[cfg(not(target_arch = "wasm32"))]
pub mod host;
mod image_viewer;

pub use image_viewer::{ImageViewerView, clamp_image_zoom, fit_scale};
pub use zn_ui_state::{AttachmentKind, classify_attachment};

/// Returns `true` if an attachment opens in the in-app image viewer (PNG, JPEG, GIF, TIFF,
/// WebP, BMP, SVG), judged by content type first, then file extension.
pub fn is_image_tab_content_type(content_type: &str, file_path: Option<&str>) -> bool {
    zn_ui_state::image_mime_for(content_type, file_path).is_some()
}

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{InteractiveElement, canvas};
use gpui::{
    Context, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use zn_ui_state::AppState;
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::ToastKind;
use zn_ui_theme::bidi::{auto_bidi, safe_truncate_chars};
use zn_ui_theme::platform::open_external_url;
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_theme::{icon_button, v_divider, with_alpha};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, card_surface, icon};

#[cfg(not(target_arch = "wasm32"))]
use crate::capture::{CaptureEvent, CaptureJob, Flow, MAX_PDF_BYTES, read_pdf};
#[cfg(not(target_arch = "wasm32"))]
use crate::host::NativeWebViewHost;
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};

/// How often the sign-in tab collects what its native view reported.
#[cfg(not(target_arch = "wasm32"))]
const CAPTURE_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Returns `true` if an attachment should open in an embedded web tab (HTML snapshot or EPUB)
/// rather than the native PDF reader.
pub fn is_web_tab_content_type(content_type: &str, file_path: Option<&str>) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if matches!(
        mime.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "application/epub+zip"
            | "application/epub"
            | "multipart/related"
            | "message/rfc822"
            | "application/x-mimearchive"
    ) {
        return true;
    }

    if let Some(path) = file_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(ext) = Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
        {
            if matches!(
                ext.as_str(),
                "html" | "htm" | "xhtml" | "xht" | "mhtml" | "mht" | "epub"
            ) {
                return true;
            }
        }
    }

    false
}

/// Content variant hosted inside a [`WebTabView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebTabKind {
    Snapshot {
        title: String,
        file_path: Option<String>,
        url: Option<String>,
    },
    Epub {
        title: String,
        file_path: String,
    },
    InstitutionalSignIn {
        title: String,
        url: String,
        capture_pdf: bool,
    },
}

/// Percent-encode a query parameter value according to RFC 3986 unreserved characters.
///
/// Also encodes `+` as `%2B` so `application/x-www-form-urlencoded` decoders preserve literal `+`
/// characters in filesystem paths.
pub fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for &b in raw.as_bytes() {
        let unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Compute the initial URL loaded by the embedded webview for a [`WebTabKind`].
///
/// `connector_port` is the port the local server actually bound; `0` means it is not up yet,
/// and tabs that need the server get no address until it is (never a guessed default port).
pub fn build_web_tab_url(kind: &WebTabKind, connector_port: u16) -> Option<String> {
    match kind {
        WebTabKind::Snapshot { file_path, url, .. } => {
            if let Some(path) = file_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if connector_port == 0 {
                    return None;
                }
                Some(format!(
                    "http://127.0.0.1:{connector_port}/reader/snapshot?path={}",
                    percent_encode_query_value(path)
                ))
            } else {
                url.as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            }
        }
        WebTabKind::Epub { file_path, .. } => {
            let trimmed = file_path.trim();
            if trimmed.is_empty() || connector_port == 0 {
                None
            } else {
                Some(format!(
                    "http://127.0.0.1:{connector_port}/reader/epub?path={}",
                    percent_encode_query_value(trimmed)
                ))
            }
        }
        WebTabKind::InstitutionalSignIn { url, .. } => {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
    }
}

/// Whether the tab is served by the local server (saved file or e-book) and so needs its port.
pub fn web_tab_needs_local_server(kind: &WebTabKind) -> bool {
    match kind {
        WebTabKind::Snapshot { file_path, .. } => file_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty()),
        WebTabKind::Epub { file_path, .. } => !file_path.trim().is_empty(),
        WebTabKind::InstitutionalSignIn { .. } => false,
    }
}

fn external_browser_url(
    kind: &WebTabKind,
    current_url: Option<&str>,
    target_url: Option<&str>,
) -> Option<String> {
    match kind {
        WebTabKind::Snapshot { url, .. } => url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(str::to_owned)
            .or_else(|| target_url.map(str::to_owned)),
        WebTabKind::Epub { .. } => target_url.map(str::to_owned),
        WebTabKind::InstitutionalSignIn { url, .. } => current_url
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(str::to_owned)
            .or_else(|| Some(url.trim().to_owned()).filter(|s| !s.is_empty())),
    }
}

fn extract_display_host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let host_port = rest.split('/').next()?;
    let host = host_port.split(':').next()?.trim();
    if host.is_empty() || host == "127.0.0.1" || host == "localhost" {
        return None;
    }
    Some(host.to_owned())
}

/// Embedded native web tab view for HTML snapshots, EPUB books, and institutional sign-in.
pub struct WebTabView {
    tab_id: String,
    kind: WebTabKind,
    target_url: Option<String>,
    /// Port of the local server this tab's address was built from (`0` = not known yet).
    connector_port: u16,
    /// The tab needs the local server, which has not bound a port yet: show "loading".
    awaiting_port: bool,
    state: Entity<AppState>,
    #[cfg(not(target_arch = "wasm32"))]
    host: Rc<RefCell<NativeWebViewHost>>,
    /// Progress of saving the publisher's PDF (library sign-in tabs only).
    #[cfg(not(target_arch = "wasm32"))]
    capture_flow: Flow,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    active: bool,
    overlay_open: bool,
    _state_subscription: Subscription,
}

impl WebTabView {
    pub fn new(
        tab_id: String,
        kind: WebTabKind,
        connector_port: u16,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let target_url = build_web_tab_url(&kind, connector_port);
        let awaiting_port = web_tab_needs_local_server(&kind) && connector_port == 0;
        let overlay_open = {
            let st = state.read(cx);
            st.open_dialog.is_some() || st.open_menu.is_some()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let host = Rc::new(RefCell::new(NativeWebViewHost::new(
            tab_id.clone(),
            target_url.clone(),
        )));
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(
            kind,
            WebTabKind::InstitutionalSignIn {
                capture_pdf: true,
                ..
            }
        ) {
            host.borrow_mut().enable_institutional_capture();
            Self::spawn_capture_poll(state.clone(), tab_id.clone(), cx);
        }

        let state_subscription = cx.observe(&state, |this, state_entity, cx| zn_ui_theme::hot_call(|| {
            let st = state_entity.read(cx);
            let now_overlay = st.open_dialog.is_some() || st.open_menu.is_some();
            let bound_port = st.service_status.connector_port;
            // The local server may finish starting (or move to another port) after this tab
            // opened: rebuild the address from the port it actually uses.
            if this.set_connector_port(bound_port) {
                cx.notify();
            }
            if this.overlay_open != now_overlay {
                this.overlay_open = now_overlay;
                this.apply_visibility();
                cx.notify();
            }
        }));

        Self {
            tab_id,
            kind,
            target_url,
            connector_port,
            awaiting_port,
            state,
            #[cfg(not(target_arch = "wasm32"))]
            host,
            #[cfg(not(target_arch = "wasm32"))]
            capture_flow: Flow::default(),
            active: true,
            overlay_open,
            _state_subscription: state_subscription,
        }
    }

    /// Use the port the local server is bound to. Rebuilds the tab's address and, for a tab that
    /// is already showing a page, reloads it from the new address. `0` (not bound yet) is ignored.
    /// Returns `true` when the address changed.
    pub fn set_connector_port(&mut self, port: u16) -> bool {
        if port == 0 || port == self.connector_port || !web_tab_needs_local_server(&self.kind) {
            return false;
        }
        self.connector_port = port;
        self.awaiting_port = false;
        self.target_url = build_web_tab_url(&self.kind, port);
        #[cfg(not(target_arch = "wasm32"))]
        self.host.borrow_mut().retarget(self.target_url.clone());
        true
    }

    /// The address this tab loads, or `None` while the local server is not up yet.
    pub fn target_url(&self) -> Option<&str> {
        self.target_url.as_deref()
    }

    /// Replace the native view creation step with `hook` (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn set_native_create_hook_for_test(&self, hook: crate::host::CreateHook) {
        self.host.borrow_mut().set_create_hook(hook);
    }

    /// Whether the embedded view has been created (or a test hook stood in for it).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn native_view_ready_for_test(&self) -> bool {
        self.host.borrow().is_ready()
    }

    /// Show or hide the native child webview when switching tabs (or opening modal overlays).
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        self.apply_visibility();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn desired_visible(&self) -> bool {
        self.active && !self.overlay_open
    }

    fn apply_visibility(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let visible = self.desired_visible();
            self.host.borrow_mut().set_visible(visible);
        }
    }

    /// Collect what the sign-in tab's native view reported (callbacks cannot touch GPUI), fetch
    /// the page's PDF when it offers one, and return the work to run outside this update.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_capture(&mut self, cx: &mut Context<Self>) -> Vec<CaptureJob> {
        let mut jobs = Vec::new();
        let events = self.host.borrow().take_capture_events();
        for event in events {
            match event {
                CaptureEvent::PageLoaded => {
                    let page = self.host.borrow().current_url();
                    self.capture_flow.page_loaded(page.as_deref());
                    self.host.borrow().find_pdf_link();
                }
                CaptureEvent::Link { page, link } => {
                    // The tab moved on while the page was being asked: that answer is stale.
                    if page != self.host.borrow().current_url() {
                        continue;
                    }
                    let page = page.unwrap_or_default();
                    let manual = std::mem::take(&mut self.capture_flow.manual);
                    // The app checks the link and rewrites it for the library proxy.
                    let target = link.and_then(|l| self.state.read(cx).institutional_pdf_url(&l));
                    match target {
                        Some(target) => {
                            if self.capture_flow.should_request(&target, &page) {
                                self.host.borrow().open_pdf_target(&target);
                            }
                        }
                        None if manual => jobs.push(CaptureJob::Toast(
                            "This page has no PDF link. Open the article, then try again.",
                            ToastKind::Info,
                        )),
                        None => {}
                    }
                }
                CaptureEvent::Downloaded { url, path } => {
                    if self.capture_flow.saving {
                        let _ = std::fs::remove_file(&path);
                    } else {
                        self.capture_flow.saving = true;
                        jobs.push(CaptureJob::Save { url, path });
                    }
                }
                CaptureEvent::DownloadFailed => jobs.push(CaptureJob::Toast(
                    "The download didn't finish. Try again.",
                    ToastKind::Error,
                )),
            }
        }
        jobs
    }

    /// Run the page's PDF check again (the toolbar's Try again button).
    #[cfg(not(target_arch = "wasm32"))]
    fn retry_capture(&mut self, cx: &mut Context<Self>) {
        self.capture_flow.retry();
        if !self.host.borrow().find_pdf_link() {
            self.state.update(cx, |st, cx| {
                st.toast("Wait for the page to open, then try again.", None, ToastKind::Info, cx)
            });
        }
    }

    /// Poll the sign-in tab's native view for a finished download or a PDF link, until the tab closes.
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_capture_poll(state: Entity<AppState>, tab_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(CAPTURE_POLL).await;
                let Ok(jobs) = this.update(cx, |view, cx| zn_ui_theme::hot_call(|| view.poll_capture(cx))) else {
                    return;
                };
                for job in jobs {
                    match job {
                        CaptureJob::Toast(title, kind) => {
                            let _ = state.update(cx, |st, cx| st.toast(title, None, kind, cx));
                        }
                        CaptureJob::Save { url, path } => {
                            let read = cx
                                .background_executor()
                                .spawn(async move { read_pdf(&path, MAX_PDF_BYTES) })
                                .await;
                            // The app picks the item from the open tab and ignores the address;
                            // it still gets one without a query that could hold a signed token.
                            let url = url.split(['?', '#']).next().unwrap_or_default();
                            let _ = state.update(cx, |st, cx| match &read {
                                Ok(bytes) => st.finish_institutional_pdf(&tab_id, url, bytes, cx),
                                Err(message) => st.toast(*message, None, ToastKind::Error, cx),
                            });
                            if this.update(cx, |view, _| view.capture_flow.saving = false).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        })
        .detach();
    }

    fn title_and_subtitle(&self) -> (String, String, &'static str) {
        #[cfg(not(target_arch = "wasm32"))]
        let (live_title, live_url) = {
            let host_ref = self.host.borrow();
            (host_ref.document_title(), host_ref.current_url())
        };
        #[cfg(target_arch = "wasm32")]
        let (live_title, live_url): (Option<String>, Option<String>) = (None, None);

        match &self.kind {
            WebTabKind::Snapshot { title, url, .. } => {
                let heading = if !title.trim().is_empty() {
                    title.trim().to_owned()
                } else if let Some(t) = live_title {
                    t
                } else {
                    "Saved Page".to_owned()
                };
                let subtitle = url
                    .as_deref()
                    .and_then(extract_display_host)
                    .unwrap_or_else(|| "Saved snapshot".to_owned());
                (heading, subtitle, "globe")
            }
            WebTabKind::Epub { title, .. } => {
                let heading = if !title.trim().is_empty() {
                    title.trim().to_owned()
                } else if let Some(t) = live_title {
                    t
                } else {
                    "Book".to_owned()
                };
                (heading, "Book reader".to_owned(), "book-open")
            }
            WebTabKind::InstitutionalSignIn { title, url, .. } => {
                let heading = live_title
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| {
                        let t = title.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_owned())
                        }
                    })
                    .unwrap_or_else(|| "Library Sign-In".to_owned());
                let subtitle = live_url
                    .as_deref()
                    .and_then(extract_display_host)
                    .or_else(|| extract_display_host(url))
                    .unwrap_or_else(|| "Institutional access".to_owned());
                (heading, subtitle, "shield")
            }
        }
    }

    fn open_in_browser(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let current = self.host.borrow().current_url();
        #[cfg(target_arch = "wasm32")]
        let current: Option<String> = None;

        if let Some(url) =
            external_browser_url(&self.kind, current.as_deref(), self.target_url.as_deref())
        {
            if let Err(err) = open_external_url(&url) {
                log::warn!("zn-ui-webview: failed to open external browser: {err}");
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Render for WebTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx
            .try_global::<ThemeTokens>()
            .cloned()
            .unwrap_or_default();

        let overlay_open = {
            let st = self.state.read(cx);
            st.open_dialog.is_some() || st.open_menu.is_some()
        };
        if self.overlay_open != overlay_open {
            self.overlay_open = overlay_open;
            self.apply_visibility();
        }

        let (title, subtitle, kind_icon) = self.title_and_subtitle();
        let (zoom_pct, init_error, is_loading) = {
            let h = self.host.borrow();
            (
                (h.zoom_factor() * 100.0).round() as i32,
                h.init_error().map(str::to_owned),
                h.is_loading(),
            )
        };

        let tab_id = self.tab_id.clone();
        let display_title = auto_bidi(&safe_truncate_chars(&title, 72));
        let display_subtitle = safe_truncate_chars(&subtitle, 42);
        let is_capture_sign_in = matches!(
            self.kind,
            WebTabKind::InstitutionalSignIn {
                capture_pdf: true,
                ..
            }
        );
        let is_standalone_sign_in = matches!(
            self.kind,
            WebTabKind::InstitutionalSignIn {
                capture_pdf: false,
                ..
            }
        );
        let has_browser_url = external_browser_url(
            &self.kind,
            self.host.borrow().current_url().as_deref(),
            self.target_url.as_deref(),
        )
        .is_some();

        let toolbar = div()
            .flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        icon_button(
                            SharedString::from(format!("web-back-{tab_id}")),
                            "arrow-left",
                            26.,
                            14.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, _| {
                            this.host.borrow().go_back();
                        })),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("web-fwd-{tab_id}")),
                            "arrow-right",
                            26.,
                            14.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, _| {
                            this.host.borrow().go_forward();
                        })),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("web-reload-{tab_id}")),
                            "rotate-cw",
                            26.,
                            14.,
                            is_loading,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.host.borrow().reload();
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .px(px(8.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .max_w(px(560.))
                            .h(px(26.))
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(theme.radius_md))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(10.))
                            .child(icon(kind_icon, 13., theme.muted_foreground))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(display_title),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(format!("· {display_subtitle}")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        icon_button(
                            SharedString::from(format!("web-zoom-out-{tab_id}")),
                            "minus",
                            26.,
                            13.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.host.borrow_mut().zoom_out();
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("web-zoom-reset-{tab_id}")))
                            .flex()
                            .flex_none()
                            .h(px(26.))
                            .min_w(px(44.))
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_md))
                            .px(px(6.))
                            .cursor_pointer()
                            .hover({
                                let hover_bg = with_alpha(theme.foreground, 0.05);
                                move |s| s.bg(hover_bg)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.host.borrow_mut().reset_zoom();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.secondary_foreground)
                                    .whitespace_nowrap()
                                    .child(format!("{zoom_pct}%")),
                            ),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("web-zoom-in-{tab_id}")),
                            "plus",
                            26.,
                            13.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.host.borrow_mut().zoom_in();
                            cx.notify();
                        })),
                    )
                    .child(v_divider(16., &theme))
                    .children(is_capture_sign_in.then(|| {
                        button(
                            SharedString::from(format!("web-find-pdf-{tab_id}")),
                            "Try again",
                            Some("download"),
                            ButtonVariant::Outline,
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.retry_capture(cx);
                        }))
                    }))
                    .child(
                        button(
                            SharedString::from(format!("web-open-browser-{tab_id}")),
                            "Open in Browser",
                            Some("external-link"),
                            ButtonVariant::Outline,
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, _| {
                            this.open_in_browser();
                        })),
                    ),
            );

        let content_area = if let Some(err_message) = init_error {
            div()
                .flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.canvas)
                .p(px(24.))
                .child(
                    card_surface(&theme)
                        .flex()
                        .flex_col()
                        .max_w(px(440.))
                        .items_center()
                        .gap(px(12.))
                        .p(px(24.))
                        .border_1()
                        .border_color(theme.border_soft)
                        .child(icon("alert-circle", 28., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(15. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Unable to display this page here"),
                        )
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(err_message),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .pt(px(4.))
                                .children(has_browser_url.then(|| {
                                    button(
                                        SharedString::from(format!("web-fallback-open-{tab_id}")),
                                        "Open in Browser",
                                        Some("external-link"),
                                        ButtonVariant::Primary,
                                        32.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.open_in_browser();
                                    }))
                                }))
                                .child(
                                    button(
                                        SharedString::from(format!("web-fallback-retry-{tab_id}")),
                                        "Try Again",
                                        Some("rotate-cw"),
                                        ButtonVariant::Outline,
                                        32.,
                                        &theme,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.host.borrow_mut().clear_error_for_retry();
                                        cx.notify();
                                    })),
                                ),
                        ),
                )
        } else if self.awaiting_port {
            // The local server that serves saved pages and books is still starting; the page
            // opens by itself as soon as it is ready.
            div()
                .flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.canvas)
                .text_size(px(13. * theme.scale))
                .text_color(theme.muted_foreground)
                .child("Loading…")
        } else {
            let host_rc = Rc::clone(&self.host);
            let desired_visible = self.desired_visible();
            let weak_self = cx.entity().downgrade();

            div()
                .relative()
                .flex_1()
                .size_full()
                .bg(theme.canvas)
                .child(
                    canvas(
                        move |_bounds, _window, _cx| {},
                        move |bounds, _, window, cx| {
                            let transitioned_to_err = host_rc.borrow_mut().sync_with_window(
                                bounds,
                                window,
                                desired_visible,
                            );
                            if transitioned_to_err {
                                let weak = weak_self.clone();
                                window.defer(cx, move |_window, cx| {
                                    let _ = weak.update(cx, |_, cx| cx.notify());
                                });
                            }
                            // Building the native view runs a nested Windows message loop, so it
                            // is queued on the foreground executor and runs outside this paint.
                            let weak = weak_self.clone();
                            crate::host::spawn_pending_create(&host_rc, cx, move |cx| {
                                // The tab may have closed meanwhile; nothing to repaint then.
                                let _ = weak.update(cx, |_, cx| cx.notify());
                            });
                        },
                    )
                    .size_full(),
                )
        };

        let sign_in_banner = is_standalone_sign_in.then(|| {
            let close_id = tab_id.clone();
            div()
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(14.))
                .py(px(8.))
                .bg(theme.primary_tint)
                .border_b_1()
                .border_color(theme.primary_line)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("shield", 14., theme.primary))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(
                                    "Sign in with your library account to save your session for Find Full Text, then close this tab when finished.",
                                ),
                        ),
                )
                .child(
                    button(
                        SharedString::from(format!("web-sign-in-done-{tab_id}")),
                        "Done",
                        Some("check"),
                        ButtonVariant::Primary,
                        26.,
                        &theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.close_reader_tab(&close_id, cx);
                        });
                    })),
                )
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .child(toolbar)
            .children(sign_in_banner)
            .child(content_area)
    }
}

#[cfg(target_arch = "wasm32")]
impl Render for WebTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx
            .try_global::<ThemeTokens>()
            .cloned()
            .unwrap_or_default();

        let overlay_open = {
            let st = self.state.read(cx);
            st.open_dialog.is_some() || st.open_menu.is_some()
        };
        if self.overlay_open != overlay_open {
            self.overlay_open = overlay_open;
            self.apply_visibility();
        }

        let (title, subtitle, kind_icon) = self.title_and_subtitle();
        let tab_id = self.tab_id.clone();
        let display_title = auto_bidi(&safe_truncate_chars(&title, 72));
        let display_subtitle = safe_truncate_chars(&subtitle, 42);
        let browser_url = external_browser_url(&self.kind, None, self.target_url.as_deref());
        let display_url = browser_url
            .as_deref()
            .map(|u| safe_truncate_chars(u, 96));

        let toolbar = div()
            .flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .max_w(px(560.))
                            .h(px(26.))
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(theme.radius_md))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(10.))
                            .child(icon(kind_icon, 13., theme.muted_foreground))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(display_title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(format!("· {display_subtitle}")),
                            ),
                    ),
            )
            .children(browser_url.as_ref().map(|_| {
                button(
                    SharedString::from(format!("web-open-browser-{tab_id}")),
                    "Open in Browser",
                    Some("external-link"),
                    ButtonVariant::Outline,
                    26.,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, _| {
                    this.open_in_browser();
                }))
            }));

        let content_area = div()
            .flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .bg(theme.canvas)
            .p(px(24.))
            .child(
                card_surface(&theme)
                    .flex()
                    .flex_col()
                    .max_w(px(460.))
                    .items_center()
                    .gap(px(12.))
                    .p(px(24.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .child(icon(kind_icon, 28., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(15. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(display_title),
                    )
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                "Embedded web views are available in the Zinc desktop app. You can open this page directly in a browser tab instead.",
                            ),
                    )
                    .children(display_url.map(|u| {
                        div()
                            .w_full()
                            .rounded(px(theme.radius_md))
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(10.))
                            .py(px(6.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(u)
                    }))
                    .children(browser_url.as_ref().map(|_| {
                        div().pt(px(4.)).child(
                            button(
                                SharedString::from(format!("web-fallback-open-{tab_id}")),
                                "Open in Browser",
                                Some("external-link"),
                                ButtonVariant::Primary,
                                32.,
                                &theme,
                            )
                            .on_click(cx.listener(|this, _, _, _| {
                                this.open_in_browser();
                            })),
                        )
                    })),
            );

        let is_standalone_sign_in = matches!(
            self.kind,
            WebTabKind::InstitutionalSignIn {
                capture_pdf: false,
                ..
            }
        );
        let sign_in_banner = is_standalone_sign_in.then(|| {
            let close_id = tab_id.clone();
            div()
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(14.))
                .py(px(8.))
                .bg(theme.primary_tint)
                .border_b_1()
                .border_color(theme.primary_line)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("shield", 14., theme.primary))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(
                                    "Sign in with your library account to save your session for Find Full Text, then close this tab when finished.",
                                ),
                        ),
                )
                .child(
                    button(
                        SharedString::from(format!("web-sign-in-done-{tab_id}")),
                        "Done",
                        Some("check"),
                        ButtonVariant::Primary,
                        26.,
                        &theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.close_reader_tab(&close_id, cx);
                        });
                    })),
                )
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .child(toolbar)
            .children(sign_in_banner)
            .child(content_area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_web_tab_content_types_and_extensions() {
        // HTML snapshots
        assert!(is_web_tab_content_type("text/html", None));
        assert!(is_web_tab_content_type("text/html; charset=utf-8", None));
        assert!(is_web_tab_content_type("application/xhtml+xml", None));
        assert!(is_web_tab_content_type("", Some("/library/storage/ABCD/page.html")));
        assert!(is_web_tab_content_type("", Some("C:\\Users\\demo\\snapshot.HTM")));
        assert!(is_web_tab_content_type(
            "application/octet-stream",
            Some("/tmp/article.mhtml")
        ));

        // EPUB books
        assert!(is_web_tab_content_type("application/epub+zip", None));
        assert!(is_web_tab_content_type("application/epub+zip", Some("book.epub")));
        assert!(is_web_tab_content_type("", Some("D:\\Books\\monograph.EPUB")));

        // Non-web attachments (PDFs, notes, plain text, images)
        assert!(!is_web_tab_content_type("application/pdf", Some("paper.pdf")));
        assert!(!is_web_tab_content_type("application/pdf", None));
        assert!(!is_web_tab_content_type("", Some("paper.pdf")));
        assert!(!is_web_tab_content_type("text/plain", Some("note.txt")));
        assert!(!is_web_tab_content_type("text/markdown", Some("notes.md")));
        assert!(!is_web_tab_content_type("image/png", Some("figure.png")));
        assert!(!is_web_tab_content_type("", None));
    }

    #[test]
    fn builds_percent_encoded_urls_for_all_web_tab_kinds() {
        let snapshot_local = WebTabKind::Snapshot {
            title: "Paper Snapshot".to_owned(),
            file_path: Some(r"C:\Users\Ada Lovelace\Docs\a+b & c\index.html".to_owned()),
            url: Some("https://example.org/paper".to_owned()),
        };
        assert_eq!(
            build_web_tab_url(&snapshot_local, 23119).as_deref(),
            Some(
                "http://127.0.0.1:23119/reader/snapshot?path=C%3A%5CUsers%5CAda%20Lovelace%5CDocs%5Ca%2Bb%20%26%20c%5Cindex.html"
            )
        );

        let snapshot_remote = WebTabKind::Snapshot {
            title: "Remote Snapshot".to_owned(),
            file_path: None,
            url: Some("https://journal.example.org/article/42".to_owned()),
        };
        assert_eq!(
            build_web_tab_url(&snapshot_remote, 23119).as_deref(),
            Some("https://journal.example.org/article/42")
        );

        let epub = WebTabKind::Epub {
            title: "Collected Essays".to_owned(),
            file_path: "/home/ada/Books/Volume 1 (2025).epub".to_owned(),
        };
        assert_eq!(
            build_web_tab_url(&epub, 24500).as_deref(),
            Some(
                "http://127.0.0.1:24500/reader/epub?path=%2Fhome%2Fada%2FBooks%2FVolume%201%20%282025%29.epub"
            )
        );

        let sso = WebTabKind::InstitutionalSignIn {
            title: "University Library".to_owned(),
            url: "https://idp.university.edu/sso?target=https%3A%2F%2Fdoi.org%2F10.1000%2Fxyz"
                .to_owned(),
            capture_pdf: true,
        };
        assert_eq!(
            build_web_tab_url(&sso, 23119).as_deref(),
            Some("https://idp.university.edu/sso?target=https%3A%2F%2Fdoi.org%2F10.1000%2Fxyz")
        );
    }
}
