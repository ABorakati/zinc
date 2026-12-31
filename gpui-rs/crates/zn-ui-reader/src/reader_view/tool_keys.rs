//! The reader's keys for annotating (Zotero's), for the page-number box, and for moving the
//! page view. `docs/user-guide/reader.md` lists them.

use super::*;

/// How far an arrow key moves the page view.
const ARROW_STEP: f32 = 80.0;

/// Test hook: what the reader's keys changed, as a person sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderKeysProbe {
    /// The page on screen, from 0.
    pub page: usize,
    /// How far the page view (or the Reading View) is scrolled from its top left corner.
    pub scroll: (f32, f32),
    pub zoom: String,
    pub view_rotation: u16,
    /// A change to the file (rotating this page) is waiting to be confirmed.
    pub asks_to_change_file: bool,
    pub find_open: bool,
    pub find_text: String,
    pub match_index: usize,
    pub matches: usize,
    pub tool: Option<&'static str>,
    pub color: &'static str,
    pub page_box: Option<String>,
    pub selected_annotation: Option<String>,
    pub selected_text: Option<String>,
}

/// The page-number box while it is open.
pub(super) struct PageBox {
    pub(super) input: Entity<ZnTextInput>,
    _events: [Subscription; 2],
}

impl ReaderView {
    #[doc(hidden)]
    pub fn keys_probe_for_test(&self, cx: &App) -> ReaderKeysProbe {
        let offset = if self.reading_view {
            self.reading_scroll.offset()
        } else {
            self.canvas_scroll.offset()
        };
        ReaderKeysProbe {
            page: self.current_page,
            scroll: (-f32::from(offset.x), -f32::from(offset.y)),
            zoom: if self.reading_view {
                format!("font {}", self.reading_options.clamped_font_size())
            } else if self.zoom_mode == ZoomMode::Custom {
                format!("{:.3}", self.zoom)
            } else if self.zoom_mode == ZoomMode::FitWidth {
                "fit width".to_owned()
            } else {
                "fit page".to_owned()
            },
            view_rotation: self.rotation,
            asks_to_change_file: self.pending_page_op.is_some(),
            find_open: self.find_open,
            find_text: self.find_input.read(cx).text().to_owned(),
            match_index: self.active_match_idx,
            matches: self.find_matches.len(),
            tool: self.active_tool.map(AnnotationTool::as_type_str),
            color: ZOTERO_COLORS[self.tool_color_idx % ZOTERO_COLORS.len()].0,
            page_box: self
                .page_box
                .as_ref()
                .map(|p| p.input.read(cx).text().to_owned()),
            selected_annotation: self.selected_annotation_id.clone(),
            selected_text: self.selection.as_ref().map(|s| s.text.clone()),
        }
    }

    /// Handle an annotation key or the page-box key. Returns `true` when `ks` was one.
    pub(super) fn try_tool_key(
        &mut self,
        ks: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = ks.modifiers;
        let main = m.control || m.platform;
        let key = ks.key.as_str();
        let digit = key.parse::<usize>().ok().filter(|_| key.len() == 1);
        if main && m.alt && !m.shift {
            return match (key, digit) {
                ("g", _) => {
                    self.open_page_box(window, cx);
                    true
                }
                (_, Some(1)) => self.mark_selection(AnnotationTool::Highlight, cx),
                (_, Some(2)) => self.mark_selection(AnnotationTool::Underline, cx),
                _ => false,
            };
        }
        if main || m.shift {
            return false;
        }
        if m.alt {
            let page_view = !self.reading_view;
            match digit {
                Some(1) => self.toggle_tool(AnnotationTool::Highlight, cx),
                Some(2) => self.toggle_tool(AnnotationTool::Underline, cx),
                Some(3) => self.toggle_tool(AnnotationTool::Note, cx),
                Some(4) if !page_view => self.cycle_tool_color(cx),
                Some(6) if page_view => self.toggle_tool(AnnotationTool::Ink, cx),
                Some(7) if page_view => self.toggle_tool(AnnotationTool::Eraser, cx),
                Some(8) if page_view => self.cycle_tool_color(cx),
                _ => return false,
            }
            return true;
        }
        match key {
            "s" => self.active_tool = None,
            "delete" | "backspace" => {
                let Some(id) = self.selected_annotation_id.clone() else {
                    return false;
                };
                self.handle_annotation_popup_action(AnnotationPopupAction::Delete(id), cx);
            }
            _ => match digit {
                Some(n) if self.active_tool.is_some() && (1..=ZOTERO_COLORS.len()).contains(&n) => {
                    self.tool_color_idx = n - 1;
                }
                _ => return false,
            },
        }
        cx.notify();
        true
    }

    /// Highlight or underline the selected text in the current colour.
    fn mark_selection(&mut self, tool: AnnotationTool, cx: &mut Context<Self>) -> bool {
        if self
            .selection
            .as_ref()
            .is_none_or(|s| s.dragging || s.text.trim().is_empty())
        {
            return false;
        }
        let active = self.active_tool.replace(tool);
        self.commit_selection_annotation(self.tool_color_idx, cx);
        self.active_tool = active;
        true
    }

    /// Turn the page readout into a box to type a page number into.
    pub(super) fn open_page_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = (self.current_page + 1).to_string();
        let input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPageShort), cx)
                .with_value(current)
                .with_transparent_bg()
                .with_font_size(11.5)
                .with_aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPageNumberAria))
        });
        input.update(cx, |input, cx| input.select_all_text(cx));
        let handle = input.read(cx).focus_handle(cx);
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            TextInputEvent::Submit(text) => {
                if let Some(page) = text.trim().parse::<usize>().ok().filter(|&page| page > 0) {
                    this.go_to_display_page(page - 1, cx);
                }
                this.close_page_box(cx);
                window.focus(&this.focus_handle, cx);
            }
            TextInputEvent::Cancel => {
                this.close_page_box(cx);
                window.focus(&this.focus_handle, cx);
            }
            TextInputEvent::Changed(_) => {}
        });
        let blur = cx.on_blur(&handle, window, |this, _, cx| this.close_page_box(cx));
        window.focus(&handle, cx);
        self.page_box = Some(PageBox {
            input,
            _events: [events, blur],
        });
        cx.notify();
    }

    fn close_page_box(&mut self, cx: &mut Context<Self>) {
        self.page_box = None;
        cx.notify();
    }

    /// Rotate the view of the whole document (the file is not changed).
    pub(super) fn rotate_view(&mut self, degrees: i16, cx: &mut Context<Self>) {
        self.rotation = (i32::from(self.rotation) + i32::from(degrees)).rem_euclid(360) as u16;
        self.pdf_elastic.reset();
        self.demote_rendered_pages_to_stale();
        self.pending_scroll_target = Some((self.current_page, 0.0));
        self.persist_session();
        cx.notify();
    }

    /// Up, Down, Left and Right in the page view: move what is on screen. Where it cannot move
    /// that way, Left and Right turn the page.
    pub(super) fn arrow_in_page_view(
        &mut self,
        sideways: bool,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let horizontal = self.scroll_mode.is_horizontal();
        let room = self.canvas_scroll.max_offset();
        let can_move = if sideways {
            !horizontal && f32::from(room.x) > 1.0
        } else {
            !horizontal && f32::from(room.y) > 1.0
        };
        if can_move {
            self.scroll_page_view(sideways, delta as f32 * ARROW_STEP, cx);
        } else {
            self.step_page(delta, cx);
        }
    }

    /// Page Down, Page Up and Space in the page view: most of a screen.
    pub(super) fn screen_in_page_view(&mut self, delta: isize, cx: &mut Context<Self>) {
        let horizontal = self.scroll_mode.is_horizontal();
        let room = self.canvas_scroll.max_offset();
        let room = f32::from(if horizontal { room.x } else { room.y });
        if room > 1.0 {
            let view = self.canvas_scroll.bounds().size;
            let view = f32::from(if horizontal { view.width } else { view.height });
            self.scroll_page_view(horizontal, delta as f32 * view * 0.9, cx);
        } else {
            self.step_page(delta, cx);
        }
    }

    fn scroll_page_view(&mut self, sideways: bool, by: f32, cx: &mut Context<Self>) {
        self.pdf_elastic.reset();
        self.note_scroll_activity(cx);
        let offset = self.canvas_scroll.offset();
        let room = self.canvas_scroll.max_offset();
        let moved =
            |at: Pixels, room: Pixels| px((f32::from(at) - by).clamp(-f32::from(room), 0.0));
        self.canvas_scroll.set_offset(if sideways {
            point(moved(offset.x, room.x), offset.y)
        } else {
            point(offset.x, moved(offset.y, room.y))
        });
        cx.notify();
    }
}
