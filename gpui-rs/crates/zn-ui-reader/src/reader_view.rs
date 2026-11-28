use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{
    AppContext, AsyncApp, Context, Div, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Render, RenderImage, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement, Styled, StyledImage, Subscription, WeakEntity, Window,
    div, img, point, px, rgba,
};
use zn_ui_state::AppState;
use zn_ui_theme::{
    TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, hot_call, icon, icon_button,
    parse_hex_color, v_divider, with_alpha,
};

use crate::pdf_engine::{
    NormalizedRect, PageAppearance, PdfDocumentData, ReaderAnnotation, SearchMatch, rasterize_page,
};
use crate::reading_view::render_reading_view;
use crate::sidebar::{SidebarTab, render_sidebar};

const CSS_PER_PT: f32 = 96.0 / 72.0;
const MIN_ZOOM: f32 = 0.4;
const MAX_ZOOM: f32 = 3.5;
const PAGE_GAP: f32 = 12.0;
const SPREAD_GAP: f32 = 10.0;
const CANVAS_PAD_Y: f32 = 16.0;
const CANVAS_PAD_X: f32 = 24.0;
const SIDEBAR_WIDTH: f32 = 236.0;
const MAX_CACHED_PAGES: usize = 24;

const ANNOTATION_COLORS: [&str; 5] = [
    "#ffd400", // Yellow
    "#5fb236", // Green
    "#2ea8e5", // Blue
    "#a28ae5", // Purple
    "#ff6666", // Red
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum ZoomMode {
    FitWidth,
    FitPage,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpreadMode {
    Single,
    Spread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnnotationTool {
    Highlight,
    Note,
    Underline,
}

impl AnnotationTool {
    fn as_type_str(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::Note => "note",
            Self::Underline => "underline",
        }
    }

    fn default_comment(self) -> &'static str {
        match self {
            Self::Highlight => "Highlighted passage",
            Self::Note => "Reader sticky note",
            Self::Underline => "Underlined passage",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RenderKey {
    page: usize,
    scale_x100: u32,
    rotation: u16,
    appearance: PageAppearance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ThumbKey {
    page: usize,
    rotation: u16,
    appearance: PageAppearance,
}

/// Native pure-Rust GPUI PDF Reader tab view.
pub struct ReaderView {
    pub attachment_key: String,
    pub title: String,
    pub file_path: Option<String>,
    pub state: Entity<AppState>,

    pub(crate) doc: Option<Arc<PdfDocumentData>>,
    loading: bool,
    pub(crate) annotations: Vec<ReaderAnnotation>,
    next_user_ann_id: usize,

    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_tab: SidebarTab,
    pub(crate) current_page: usize,

    zoom_mode: ZoomMode,
    zoom: f32,
    pub(crate) rotation: u16,
    pub(crate) appearance: PageAppearance,
    spread_mode: SpreadMode,
    reading_view: bool,
    pub(crate) reading_font_size: f32,

    active_tool: Option<AnnotationTool>,
    tool_color_idx: usize,

    find_open: bool,
    find_input: Entity<ZnTextInput>,
    pub(crate) find_query: String,
    pub(crate) find_matches: Vec<SearchMatch>,
    pub(crate) active_match_idx: usize,

    rendered_pages: HashMap<RenderKey, Arc<RenderImage>>,
    pending_pages: HashSet<RenderKey>,
    thumb_cache: HashMap<ThumbKey, Arc<RenderImage>>,
    pending_thumbs: HashSet<ThumbKey>,

    canvas_scroll: ScrollHandle,
    sidebar_scroll: ScrollHandle,
    reading_scroll: ScrollHandle,
    last_scroll_y: f32,
    pending_scroll_target: Option<usize>,

    _subscriptions: Vec<Subscription>,
}

impl ReaderView {
    pub fn new(
        attachment_key: String,
        title: String,
        file_path: Option<String>,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (appearance, spread_mode, zoom_mode, reading_view) = {
            let st = state.read(cx);
            let app = PageAppearance::from_pref(&st.reader_appearance);
            let spread = match st.reader_spread_mode.as_str() {
                "odd" | "even" | "spread" => SpreadMode::Spread,
                _ => SpreadMode::Single,
            };
            let zm = match st.reader_default_zoom.as_str() {
                "fit-page" => ZoomMode::FitPage,
                "100" | "100%" => ZoomMode::Custom,
                _ => ZoomMode::FitWidth,
            };
            (app, spread, zm, st.reader_open_reading_view)
        };

        let find_input = cx.new(|cx| {
            ZnTextInput::new("Find in document", cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });

        let sub_find = cx.subscribe(&find_input, |this, _, event: &TextInputEvent, cx| match event {
            TextInputEvent::Changed(q) => {
                this.run_find(q.clone(), cx);
            }
            TextInputEvent::Submit(_) => {
                this.step_find(1, cx);
            }
            TextInputEvent::Cancel => {
                this.find_open = false;
                cx.notify();
            }
        });

        let sub_state = cx.observe(&state, |_, _, cx| cx.notify());

        let path_for_load = file_path.clone();
        let title_for_load = title.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let loaded = cx
                .background_executor()
                .spawn(async move { PdfDocumentData::load(path_for_load.as_deref(), &title_for_load) })
                .await;
            let doc = Arc::new(loaded);
            let _ = this.update(cx, |view, cx| {
                view.annotations = doc.annotations.clone();
                view.doc = Some(doc);
                view.loading = false;
                view.current_page = 0;
                if !view.find_query.trim().is_empty() {
                    let q = view.find_query.clone();
                    view.run_find(q, cx);
                }
                cx.notify();
            });
        })
        .detach();

        Self {
            attachment_key,
            title,
            file_path,
            state,
            doc: None,
            loading: true,
            annotations: Vec::new(),
            next_user_ann_id: 1,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Thumbnails,
            current_page: 0,
            zoom_mode,
            zoom: 1.0,
            rotation: 0,
            appearance,
            spread_mode,
            reading_view,
            reading_font_size: 16.0,
            active_tool: None,
            tool_color_idx: 0,
            find_open: false,
            find_input,
            find_query: String::new(),
            find_matches: Vec::new(),
            active_match_idx: 0,
            rendered_pages: HashMap::new(),
            pending_pages: HashSet::new(),
            thumb_cache: HashMap::new(),
            pending_thumbs: HashSet::new(),
            canvas_scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
            reading_scroll: ScrollHandle::new(),
            last_scroll_y: 0.0,
            pending_scroll_target: None,
            _subscriptions: vec![sub_find, sub_state],
        }
    }

    pub fn attachment_key(&self) -> &str {
        &self.attachment_key
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn page_count(&self) -> usize {
        self.doc.as_ref().map_or(0, |d| d.page_count())
    }

    pub fn go_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        let target = page.min(count - 1);
        self.current_page = target;
        self.pending_scroll_target = Some(target);
        cx.notify();
    }

    fn step_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        let step = match self.spread_mode {
            SpreadMode::Spread => delta * 2,
            SpreadMode::Single => delta,
        };
        let next = (self.current_page as isize + step).clamp(0, (count - 1) as isize) as usize;
        self.go_to_page(next, cx);
    }

    fn zoom_by(&mut self, factor: f32, current_effective: f32, cx: &mut Context<Self>) {
        self.zoom_mode = ZoomMode::Custom;
        self.zoom = (current_effective * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        cx.notify();
    }

    fn toggle_fit_mode(&mut self, cx: &mut Context<Self>) {
        self.zoom_mode = match self.zoom_mode {
            ZoomMode::FitWidth => ZoomMode::FitPage,
            ZoomMode::FitPage | ZoomMode::Custom => ZoomMode::FitWidth,
        };
        cx.notify();
    }

    fn cycle_zoom_readout(&mut self, cx: &mut Context<Self>) {
        match self.zoom_mode {
            ZoomMode::FitWidth => {
                self.zoom_mode = ZoomMode::Custom;
                self.zoom = 1.0;
            }
            _ => {
                self.zoom_mode = ZoomMode::FitWidth;
            }
        }
        cx.notify();
    }

    fn rotate_cw(&mut self, cx: &mut Context<Self>) {
        self.rotation = (self.rotation + 90) % 360;
        cx.notify();
    }

    fn cycle_appearance(&mut self, cx: &mut Context<Self>) {
        self.appearance = self.appearance.cycle();
        cx.notify();
    }

    fn toggle_spread_mode(&mut self, cx: &mut Context<Self>) {
        self.spread_mode = match self.spread_mode {
            SpreadMode::Single => SpreadMode::Spread,
            SpreadMode::Spread => SpreadMode::Single,
        };
        self.pending_scroll_target = Some(self.current_page);
        cx.notify();
    }

    fn toggle_tool(&mut self, tool: AnnotationTool, cx: &mut Context<Self>) {
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
        }
        cx.notify();
    }

    fn cycle_tool_color(&mut self, cx: &mut Context<Self>) {
        self.tool_color_idx = (self.tool_color_idx + 1) % ANNOTATION_COLORS.len();
        cx.notify();
    }

    fn add_quick_annotation(&mut self, page_index: usize, cx: &mut Context<Self>) {
        let Some(tool) = self.active_tool else {
            return;
        };
        let color = ANNOTATION_COLORS[self.tool_color_idx].to_owned();
        let id = format!("USER_ANN_{}", self.next_user_ann_id);
        self.next_user_ann_id += 1;

        // Place new annotation neatly near an unused vertical band on the clicked page.
        let existing_on_page = self
            .annotations
            .iter()
            .filter(|a| a.page_index == page_index)
            .count();
        let y_base = (0.18 + (existing_on_page as f32) * 0.09).min(0.84);

        let (rect, quote) = match tool {
            AnnotationTool::Note => (
                NormalizedRect {
                    x: 0.84,
                    y: y_base,
                    w: 0.036,
                    h: 0.028,
                },
                None,
            ),
            AnnotationTool::Highlight | AnnotationTool::Underline => {
                let sample_quote = self
                    .doc
                    .as_ref()
                    .and_then(|d| d.page_words.get(page_index))
                    .and_then(|words| {
                        let line_words: Vec<&str> = words
                            .iter()
                            .filter(|w| (w.y - y_base).abs() < 0.045)
                            .take(12)
                            .map(|w| w.text.as_str())
                            .collect();
                        if line_words.is_empty() {
                            None
                        } else {
                            Some(line_words.join(" "))
                        }
                    });
                (
                    NormalizedRect {
                        x: 0.12,
                        y: y_base,
                        w: 0.66,
                        h: 0.024,
                    },
                    sample_quote,
                )
            }
        };

        self.annotations.push(ReaderAnnotation {
            id,
            annotation_type: tool.as_type_str().to_owned(),
            text: quote,
            comment: format!("{} (Page {})", tool.default_comment(), page_index + 1),
            color,
            page_index,
            rects: vec![rect],
            author_name: "You".into(),
        });
        if !self.sidebar_open {
            self.sidebar_open = true;
        }
        self.sidebar_tab = SidebarTab::Annotations;
        cx.notify();
    }

    fn run_find(&mut self, query: String, cx: &mut Context<Self>) {
        self.find_query = query.clone();
        self.active_match_idx = 0;
        if let Some(doc) = &self.doc {
            self.find_matches = doc.search_document(&query);
            if let Some(first) = self.find_matches.first() {
                let target_page = first.page;
                self.current_page = target_page;
                self.pending_scroll_target = Some(target_page);
            }
        } else {
            self.find_matches.clear();
        }
        cx.notify();
    }

    fn step_find(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.find_matches.len();
        if len == 0 {
            return;
        }
        let next = ((self.active_match_idx as isize + delta).rem_euclid(len as isize)) as usize;
        self.active_match_idx = next;
        let page = self.find_matches[next].page;
        self.go_to_page(page, cx);
    }

    fn effective_zoom(&self, viewport_w: f32, viewport_h: f32) -> f32 {
        let Some(doc) = &self.doc else {
            return self.zoom;
        };
        let (pw, ph) = doc.rotated_dims(self.current_page, self.rotation);
        let avail_w = (viewport_w
            - if self.sidebar_open { SIDEBAR_WIDTH } else { 0.0 }
            - CANVAS_PAD_X * 2.0)
            .max(240.0);
        let avail_h = (viewport_h - 110.0).max(240.0);

        match self.zoom_mode {
            ZoomMode::Custom => self.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            ZoomMode::FitWidth => {
                let target_pts = match self.spread_mode {
                    SpreadMode::Single => pw,
                    SpreadMode::Spread => pw * 2.0 + SPREAD_GAP / CSS_PER_PT,
                };
                ((avail_w / (target_pts * CSS_PER_PT)).clamp(MIN_ZOOM, MAX_ZOOM) * 100.0).round()
                    / 100.0
            }
            ZoomMode::FitPage => {
                let zw = avail_w
                    / (match self.spread_mode {
                        SpreadMode::Single => pw,
                        SpreadMode::Spread => pw * 2.0 + SPREAD_GAP / CSS_PER_PT,
                    } * CSS_PER_PT);
                let zh = avail_h / (ph * CSS_PER_PT);
                ((zw.min(zh)).clamp(MIN_ZOOM, MAX_ZOOM) * 100.0).round() / 100.0
            }
        }
    }

    fn ensure_page_rendered(&mut self, page: usize, render_scale: f32, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        let key = RenderKey {
            page,
            scale_x100: (render_scale * 100.0).round().max(10.0) as u32,
            rotation: self.rotation,
            appearance: self.appearance,
        };
        if self.rendered_pages.contains_key(&key) || self.pending_pages.contains(&key) {
            return;
        }
        self.pending_pages.insert(key);
        let bytes = Arc::clone(&doc.bytes);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rasterize_page(&bytes, key.page, render_scale, key.rotation, key.appearance)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.pending_pages.remove(&key);
                if let Some(image) = result {
                    view.rendered_pages.insert(key, image);
                    view.trim_page_cache();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn trim_page_cache(&mut self) {
        if self.rendered_pages.len() <= MAX_CACHED_PAGES {
            return;
        }
        let cur = self.current_page;
        let rot = self.rotation;
        let app = self.appearance;
        let mut keys: Vec<RenderKey> = self.rendered_pages.keys().copied().collect();
        keys.sort_by_key(|k| {
            let mismatch = usize::from(k.rotation != rot || k.appearance != app) * 10_000;
            mismatch + k.page.abs_diff(cur)
        });
        for stale in keys.into_iter().skip(MAX_CACHED_PAGES) {
            self.rendered_pages.remove(&stale);
        }
    }

    fn cached_page(&self, page: usize, render_scale: f32) -> Option<Arc<RenderImage>> {
        let exact = RenderKey {
            page,
            scale_x100: (render_scale * 100.0).round().max(10.0) as u32,
            rotation: self.rotation,
            appearance: self.appearance,
        };
        if let Some(hit) = self.rendered_pages.get(&exact) {
            return Some(Arc::clone(hit));
        }
        // While zooming, reuse any rendered bitmap for the same page/rotation/appearance as a crisp placeholder.
        self.rendered_pages
            .iter()
            .find(|(k, _)| {
                k.page == page && k.rotation == self.rotation && k.appearance == self.appearance
            })
            .map(|(_, v)| Arc::clone(v))
    }

    pub(crate) fn ensure_thumbnail_rendered(&mut self, page: usize, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        let key = ThumbKey {
            page,
            rotation: self.rotation,
            appearance: self.appearance,
        };
        if self.thumb_cache.contains_key(&key) || self.pending_thumbs.contains(&key) {
            return;
        }
        self.pending_thumbs.insert(key);
        let (pw, _) = doc.rotated_dims(page, self.rotation);
        let thumb_scale = (180.0 / pw).clamp(0.15, 0.65);
        let bytes = Arc::clone(&doc.bytes);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rasterize_page(&bytes, key.page, thumb_scale, key.rotation, key.appearance)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.pending_thumbs.remove(&key);
                if let Some(image) = result {
                    view.thumb_cache.insert(key, image);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn cached_thumbnail(&self, page: usize) -> Option<Arc<RenderImage>> {
        let key = ThumbKey {
            page,
            rotation: self.rotation,
            appearance: self.appearance,
        };
        self.thumb_cache.get(&key).cloned()
    }

    fn build_rows(&self) -> Vec<Vec<usize>> {
        let count = self.page_count();
        if count == 0 {
            return Vec::new();
        }
        match self.spread_mode {
            SpreadMode::Single => (0..count).map(|i| vec![i]).collect(),
            SpreadMode::Spread => {
                let mut rows = Vec::with_capacity(count.div_ceil(2));
                let mut i = 0;
                while i < count {
                    if i + 1 < count {
                        rows.push(vec![i, i + 1]);
                        i += 2;
                    } else {
                        rows.push(vec![i]);
                        i += 1;
                    }
                }
                rows
            }
        }
    }

    fn render_toolbar(
        &mut self,
        theme: &ThemeTokens,
        eff_zoom: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = self.page_count();
        let page_display = if count == 0 {
            "0 / 0".to_owned()
        } else {
            format!("{} / {}", self.current_page + 1, count)
        };
        let zoom_label = match self.zoom_mode {
            ZoomMode::FitWidth => "Fit width".to_owned(),
            ZoomMode::FitPage => "Fit page".to_owned(),
            ZoomMode::Custom => format!("{}%", (eff_zoom * 100.0).round() as i32),
        };
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let active_tool_color =
            parse_hex_color(ANNOTATION_COLORS[self.tool_color_idx]).unwrap_or(theme.amber);

        // Left group: sidebar toggle + page navigation
        let left_group = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                icon_button(
                    "reader-toggle-sb",
                    "panel-left",
                    32.,
                    16.,
                    self.sidebar_open,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sidebar_open = !this.sidebar_open;
                    cx.notify();
                })),
            )
            .child(v_divider(18., theme))
            .child(
                icon_button("reader-prev-page", "chevron-up", 28., 15., false, false, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.step_page(-1, cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(26.))
                    .min_w(px(58.))
                    .items_center()
                    .justify_center()
                    .px(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(page_display),
            )
            .child(
                icon_button(
                    "reader-next-page",
                    "chevron-down",
                    28.,
                    15.,
                    false,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.step_page(1, cx))),
            );

        // Center group: zoom + rotate + appearance + spread + annotation tools
        let center_group = div()
            .flex()
            .flex_1()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .child(
                icon_button("reader-zoom-out", "zoom-out", 30., 15., false, false, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.zoom_by(1.0 / 1.15, eff_zoom, cx);
                    })),
            )
            .child(
                div()
                    .id("reader-zoom-readout")
                    .flex()
                    .flex_none()
                    .h(px(26.))
                    .min_w(px(62.))
                    .items_center()
                    .justify_center()
                    .px(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_zoom_readout(cx)))
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.secondary_foreground)
                    .whitespace_nowrap()
                    .child(zoom_label),
            )
            .child(
                icon_button("reader-zoom-in", "zoom-in", 30., 15., false, false, theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.zoom_by(1.15, eff_zoom, cx);
                    }),
                ),
            )
            .child(
                icon_button(
                    "reader-fit-toggle",
                    "maximize-2",
                    30.,
                    15.,
                    self.zoom_mode != ZoomMode::Custom,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_fit_mode(cx))),
            )
            .child(v_divider(18., theme))
            .child(
                icon_button(
                    "reader-rotate-cw",
                    "rotate-cw",
                    30.,
                    15.,
                    self.rotation != 0,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.rotate_cw(cx))),
            )
            .child(
                icon_button(
                    "reader-appearance",
                    self.appearance.icon_name(),
                    30.,
                    15.,
                    self.appearance != PageAppearance::Normal,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.cycle_appearance(cx))),
            )
            .child(
                icon_button(
                    "reader-spread",
                    "columns-2",
                    30.,
                    15.,
                    self.spread_mode == SpreadMode::Spread,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_spread_mode(cx))),
            )
            .child(v_divider(18., theme))
            .child(
                icon_button(
                    "reader-tool-hl",
                    "highlighter",
                    30.,
                    15.,
                    self.active_tool == Some(AnnotationTool::Highlight),
                    self.active_tool == Some(AnnotationTool::Highlight),
                    theme,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Highlight, cx)),
                ),
            )
            .child(
                icon_button(
                    "reader-tool-note",
                    "sticky-note",
                    30.,
                    15.,
                    self.active_tool == Some(AnnotationTool::Note),
                    self.active_tool == Some(AnnotationTool::Note),
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Note, cx))),
            )
            .child(
                icon_button(
                    "reader-tool-ul",
                    "underline",
                    30.,
                    15.,
                    self.active_tool == Some(AnnotationTool::Underline),
                    self.active_tool == Some(AnnotationTool::Underline),
                    theme,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Underline, cx)),
                ),
            )
            .child(
                div()
                    .id("reader-tool-color")
                    .flex()
                    .flex_none()
                    .size(px(26.))
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_tool_color(cx)))
                    .child(
                        div()
                            .size(px(12.))
                            .rounded_full()
                            .bg(active_tool_color)
                            .border_1()
                            .border_color(with_alpha(theme.foreground, 0.25)),
                    ),
            );

        // Right group: find toggle + inline find bar + Reading view button
        let mut right_group = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(6.));

        if self.find_open {
            let match_counter = if self.find_matches.is_empty() {
                if self.find_query.trim().is_empty() {
                    String::new()
                } else {
                    "0 / 0".to_owned()
                }
            } else {
                format!("{} / {}", self.active_match_idx + 1, self.find_matches.len())
            };

            right_group = right_group.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .h(px(30.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.input)
                    .bg(theme.background)
                    .pl(px(8.))
                    .pr(px(3.))
                    .gap(px(4.))
                    .child(icon("search", 14., theme.muted_foreground))
                    .child(div().w(px(132.)).min_w_0().child(self.find_input.clone()))
                    .when(!match_counter.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px(px(4.))
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(match_counter),
                        )
                    })
                    .child(
                        icon_button("reader-find-prev", "chevron-up", 22., 13., false, false, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.step_find(-1, cx))),
                    )
                    .child(
                        icon_button(
                            "reader-find-next",
                            "chevron-down",
                            22.,
                            13.,
                            false,
                            false,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.step_find(1, cx))),
                    )
                    .child(
                        icon_button("reader-find-close", "x", 22., 13., false, false, theme)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.find_open = false;
                                cx.notify();
                            })),
                    ),
            );
        } else {
            right_group = right_group.child(
                icon_button("reader-find-open", "search", 30., 15., false, false, theme).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.find_open = true;
                        let fh = this.find_input.read(cx).focus_handle(cx);
                        window.focus(&fh);
                        cx.notify();
                    }),
                ),
            );
        }

        // Reading view LabelButton matching `Reader.tsx`
        let reading_on = self.reading_view;
        let reading_btn = div()
            .id("reader-reading-view")
            .flex()
            .flex_none()
            .h(px(32.))
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(if reading_on {
                theme.foreground
            } else {
                theme.input
            })
            .px(px(10.))
            .cursor_pointer()
            .when(reading_on, |d| d.bg(theme.accent))
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _, _, cx| {
                this.reading_view = !this.reading_view;
                cx.notify();
            }))
            .child(icon(
                "book-open-text",
                15.,
                if reading_on {
                    theme.foreground
                } else {
                    theme.muted_foreground
                },
            ))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child("Reading view"),
            );

        right_group = right_group.child(reading_btn);

        div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(42.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .px(px(12.))
            .gap(px(6.))
            .child(left_group)
            .child(center_group)
            .child(right_group)
    }

    fn render_pdf_canvas(
        &mut self,
        theme: &ThemeTokens,
        eff_zoom: f32,
        dpr: f32,
        viewport_h: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = self.build_rows();
        let paper_bg = self.appearance.paper_color();
        let render_scale = (eff_zoom * CSS_PER_PT * dpr).clamp(0.4, 4.0);
        let rot = self.rotation;

        // Compute Y offset & height of each row for scroll tracking & jump-to-page.
        let mut row_tops: Vec<f32> = Vec::with_capacity(rows.len());
        let mut row_heights: Vec<f32> = Vec::with_capacity(rows.len());
        let mut y_acc = CANVAS_PAD_Y;
        for row in &rows {
            row_tops.push(y_acc);
            let max_h = row
                .iter()
                .map(|&p| {
                    let (_, ph) = self
                        .doc
                        .as_ref()
                        .map(|d| d.rotated_dims(p, rot))
                        .unwrap_or((612.0, 792.0));
                    (ph * CSS_PER_PT * eff_zoom).round()
                })
                .fold(0.0f32, f32::max);
            row_heights.push(max_h);
            y_acc += max_h + PAGE_GAP;
        }

        // Apply pending programmatic jump-to-page scroll.
        if let Some(target_page) = self.pending_scroll_target.take() {
            if let Some(row_idx) = rows.iter().position(|r| r.contains(&target_page)) {
                let target_y = (row_tops[row_idx] - CANVAS_PAD_Y).max(0.0);
                self.canvas_scroll.set_offset(point(px(0.), px(-target_y)));
                self.last_scroll_y = target_y;
            }
        } else {
            // Track user scroll to update `current_page` naturally.
            let scroll_y = (-f32::from(self.canvas_scroll.offset().y)).max(0.0);
            if (scroll_y - self.last_scroll_y).abs() > 4.0 {
                self.last_scroll_y = scroll_y;
                let probe_y = scroll_y + 80.0;
                for (row_idx, (&top, &h)) in row_tops.iter().zip(row_heights.iter()).enumerate() {
                    if probe_y <= top + h + PAGE_GAP * 0.5 || row_idx + 1 == rows.len() {
                        if let Some(&first_page) = rows[row_idx].first() {
                            self.current_page = first_page;
                        }
                        break;
                    }
                }
            }
        }

        // Request background rasterization for visible + adjacent pages.
        let scroll_y = (-f32::from(self.canvas_scroll.offset().y)).max(0.0);
        let vis_lo = (scroll_y - 500.0).max(0.0);
        let vis_hi = scroll_y + viewport_h + 700.0;
        let mut to_render = Vec::new();
        for (row_idx, row) in rows.iter().enumerate() {
            let top = row_tops[row_idx];
            let bot = top + row_heights[row_idx];
            if bot >= vis_lo && top <= vis_hi {
                to_render.extend_from_slice(row);
            }
        }
        if to_render.is_empty() && self.page_count() > 0 {
            to_render.push(self.current_page);
        }
        for page_idx in to_render {
            self.ensure_page_rendered(page_idx, render_scale, cx);
        }

        let mut canvas = div()
            .id("reader-pdf-canvas")
            .flex()
            .flex_1()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .bg(theme.muted)
            .overflow_y_scroll()
            .track_scroll(&self.canvas_scroll)
            .items_center()
            .py(px(CANVAS_PAD_Y))
            .px(px(CANVAS_PAD_X))
            .gap(px(PAGE_GAP));

        let active_tool = self.active_tool;
        for (row_idx, row) in rows.iter().enumerate() {
            let mut row_div = div()
                .id(SharedString::from(format!("reader-row-{row_idx}")))
                .flex()
                .flex_none()
                .flex_row()
                .items_start()
                .justify_center()
                .gap(px(SPREAD_GAP));

            for &page_idx in row {
                let (pw, ph) = self
                    .doc
                    .as_ref()
                    .map(|d| d.rotated_dims(page_idx, rot))
                    .unwrap_or((612.0, 792.0));
                let disp_w = (pw * CSS_PER_PT * eff_zoom).round().max(120.0);
                let disp_h = (ph * CSS_PER_PT * eff_zoom).round().max(160.0);
                let bitmap = self.cached_page(page_idx, render_scale);

                let mut sheet = div()
                    .id(SharedString::from(format!("reader-page-{page_idx}")))
                    .relative()
                    .flex_none()
                    .w(px(disp_w))
                    .h(px(disp_h))
                    .rounded(px(2.))
                    .overflow_hidden()
                    .bg(paper_bg)
                    .shadow(theme.raised_shadow())
                    .when(active_tool.is_some(), |d| {
                        d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            this.add_quick_annotation(page_idx, cx);
                        }))
                    });

                if let Some(render_img) = bitmap {
                    sheet = sheet.child(
                        img(render_img)
                            .w(px(disp_w))
                            .h(px(disp_h))
                            .object_fit(ObjectFit::Fill),
                    );
                } else {
                    sheet = sheet.child(
                        div()
                            .flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(if self.appearance.is_dark() {
                                        with_alpha(theme.foreground, 0.5)
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(format!("Rendering page {}…", page_idx + 1)),
                            ),
                    );
                }

                // Annotation overlays on this page
                for ann in self
                    .annotations
                    .iter()
                    .filter(|a| a.page_index == page_idx)
                {
                    let base_col = parse_hex_color(&ann.color).unwrap_or(theme.amber);
                    for raw_rect in &ann.rects {
                        let r = raw_rect.rotate(rot);
                        let lx = r.x * disp_w;
                        let ty = r.y * disp_h;
                        let rw = (r.w * disp_w).max(6.0);
                        let rh = (r.h * disp_h).max(6.0);

                        match ann.annotation_type.as_str() {
                            "underline" => {
                                sheet = sheet.child(
                                    div()
                                        .absolute()
                                        .left(px(lx))
                                        .top(px(ty + rh - 2.0))
                                        .w(px(rw))
                                        .h(px(2.5))
                                        .rounded(px(1.))
                                        .bg(with_alpha(base_col, 0.90)),
                                );
                            }
                            "note" => {
                                sheet = sheet.child(
                                    div()
                                        .absolute()
                                        .left(px(lx))
                                        .top(px(ty))
                                        .flex()
                                        .size(px(20.))
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(4.))
                                        .bg(base_col)
                                        .shadow(theme.sm_shadow())
                                        .child(icon("sticky-note", 12., gpui::rgb(0xFFFFFF).into())),
                                );
                            }
                            _ => {
                                sheet = sheet.child(
                                    div()
                                        .absolute()
                                        .left(px(lx))
                                        .top(px(ty))
                                        .w(px(rw))
                                        .h(px(rh))
                                        .rounded(px(2.))
                                        .bg(with_alpha(base_col, 0.32)),
                                );
                            }
                        }
                    }
                }

                // Search match highlight overlays on this page
                for (match_idx, m) in self.find_matches.iter().enumerate() {
                    if m.page != page_idx {
                        continue;
                    }
                    let is_active = match_idx == self.active_match_idx;
                    for raw_rect in &m.rects {
                        let r = raw_rect.rotate(rot);
                        let lx = (r.x * disp_w - 1.5).max(0.0);
                        let ty = (r.y * disp_h - 1.0).max(0.0);
                        let rw = (r.w * disp_w + 3.0).max(6.0);
                        let rh = (r.h * disp_h + 2.0).max(8.0);
                        sheet = sheet.child(
                            div()
                                .absolute()
                                .left(px(lx))
                                .top(px(ty))
                                .w(px(rw))
                                .h(px(rh))
                                .rounded(px(2.))
                                .bg(if is_active {
                                    rgba(0xEA580C7A)
                                } else {
                                    rgba(0xF59E0B55)
                                })
                                .when(is_active, |d| {
                                    d.border_1().border_color(gpui::rgb(0xEA580C))
                                }),
                        );
                    }
                }

                row_div = row_div.child(sheet);
            }

            canvas = canvas.child(row_div);
        }

        // Subtle demo status footer when showing the built-in synthetic PDF
        if self.doc.as_ref().is_some_and(|d| d.is_demo) {
            canvas = canvas.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.border_soft)
                    .child(icon("info", 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Demo document — attach a local PDF file to view it natively"),
                    ),
            );
        }

        canvas
    }

    fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme = cx.global::<ThemeTokens>().clone();
        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width).max(640.0);
        let vp_h = f32::from(vp.height).max(480.0);
        let dpr = window.scale_factor().clamp(1.0, 2.5);
        let eff_zoom = self.effective_zoom(vp_w, vp_h);

        let toolbar = self.render_toolbar(&theme, eff_zoom, cx);

        let body = if self.loading {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .bg(theme.muted)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("file-text", 18., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("Opening PDF…"),
                        ),
                )
        } else {
            let mut row = div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex_row();

            if self.sidebar_open {
                let sb_scroll = self.sidebar_scroll.clone();
                row = row.child(render_sidebar(self, &theme, &sb_scroll, cx));
            }

            if self.reading_view {
                let rd_scroll = self.reading_scroll.clone();
                row = row.child(render_reading_view(self, &theme, &rd_scroll, cx));
            } else {
                row = row.child(self.render_pdf_canvas(&theme, eff_zoom, dpr, vp_h, cx));
            }
            row
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme.muted)
            .font_family(theme.font_sans.clone())
            .child(toolbar)
            .child(body)
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}
