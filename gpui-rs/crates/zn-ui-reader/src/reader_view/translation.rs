//! Expand the existing selection card. The request token is owned by that
//! particular selection, so even selecting identical text again is safe.
use super::*;

#[derive(Clone, Debug)]
pub(super) enum Panel {
    Loading(Rc<()>),
    Failed(&'static str),
    Ready { text: SharedString, copied: bool },
}

impl Panel {
    fn matches(&self, token: &Rc<()>) -> bool {
        matches!(self, Self::Loading(active) if Rc::ptr_eq(active, token))
    }
    pub(super) fn lines(&self, width: f32, scale: f32) -> f32 {
        match self {
            Self::Ready { text, .. } => {
                let per_line = ((width - 48.) / (13. * scale)).floor().max(1.);
                text.lines()
                    .map(|line| (line.chars().count() as f32 / per_line).ceil().max(1.))
                    .sum::<f32>()
                    .max(1.)
            }
            _ => 1.,
        }
    }
}

impl ReaderView {
    pub(super) fn auto_translate_finished_selection(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if Self::auto_enabled(cx)
            && self.selection.as_ref().is_some_and(|s| {
                !s.dragging
                    && !s.is_note_pin
                    && !s.is_placeholder
                    && !s.rects.is_empty()
                    && !s.text.trim().is_empty()
                    && s.translation.is_none()
            })
        {
            self.begin_selection_translation(true, cx);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn translate_selection(&mut self, cx: &mut Context<Self>) {
        self.begin_selection_translation(false, cx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn begin_selection_translation(&mut self, auto: bool, cx: &mut Context<Self>) {
        let target = self.start_selection_language(cx);
        let Some(sel) = self.selection.as_mut() else {
            return;
        };
        if sel.dragging || sel.is_note_pin || sel.is_placeholder || sel.text.trim().is_empty() {
            return;
        }
        if matches!(sel.translation, Some(Panel::Loading(_))) {
            return;
        }
        if let Some(text) = self.translations.recent_selection(&sel.text, target) {
            sel.translation = Some(Panel::Ready {
                text,
                copied: false,
            });
            cx.notify();
            return;
        }
        let token = Rc::new(());
        sel.translation = Some(Panel::Loading(token.clone()));
        let source = sel.text.clone();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if auto {
                // Avoid sending intermediate selections in a rapid series of clicks.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(170))
                    .await;
                let active = this
                    .update(cx, |view, cx| {
                        let Some(s) = view.selection.as_mut() else {
                            return false;
                        };
                        if !s.translation.as_ref().is_some_and(|p| p.matches(&token)) {
                            return false;
                        }
                        if !Self::auto_enabled(cx) {
                            s.translation = None;
                            cx.notify();
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async move { translation_controls::run_translation(&source, target) })
                .await;
            this.update(cx, |view, cx| {
                let Some(selection) = view.selection.as_mut() else {
                    return;
                };
                if !selection
                    .translation
                    .as_ref()
                    .is_some_and(|p| p.matches(&token))
                {
                    return;
                }
                selection.translation = Some(match result {
                    Ok(text) => {
                        let text = SharedString::from(text);
                        view.translations.remember_selection(
                            selection.text.clone(),
                            target,
                            text.clone(),
                        );
                        Panel::Ready {
                            text,
                            copied: false,
                        }
                    }
                    Err(reason) => Panel::Failed(reason),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn translate_selection(&mut self, _: &mut Context<Self>) {}

    pub(super) fn translation_button(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let labels = self.preferred_language(cx);
        let open = self
            .selection
            .as_ref()
            .is_some_and(|s| s.translation.is_some());
        let hover = theme.primary_soft;
        div()
            .id("reader-float-translate")
            .debug_selector(|| "reader-float-translate".into())
            .flex()
            .flex_none()
            .h(px(24.))
            .items_center()
            .gap(px(4.))
            .px(px(7.))
            .rounded(px(theme.radius_sm))
            .cursor_pointer()
            .when(open, |d| d.bg(hover))
            .hover(move |s| s.bg(hover))
            .tooltip(toolbar_tooltip(if open {
                labels.hide
            } else {
                labels.send
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                if let Some(s) = this.selection.as_mut() {
                    if s.translation.take().is_some() {
                        cx.notify();
                        return;
                    }
                }
                this.translate_selection(cx);
            }))
            .child(icon("languages", 13., theme.primary_deep))
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary_deep)
                    .whitespace_nowrap()
                    .child("Translate"),
            )
    }

    pub(super) fn translation_panel(
        &self,
        panel: &Panel,
        height: f32,
        width: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let labels = self.preferred_language(cx);
        let compact = width / theme.scale.max(1.) < 390.;
        let muted = theme.secondary_foreground;
        let hover = theme.primary_soft;
        let mut heading =
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .w_full()
                .h(px(24.))
                .flex_none()
                .text_size(px(11. * theme.scale))
                .text_color(muted)
                .child(div().flex_1().min_w_0().truncate().child(
                    if labels.code.starts_with("zh-") {
                        "Google 翻译"
                    } else {
                        "Google Translate"
                    },
                ))
                .child(self.auto_button(width / theme.scale.max(1.) < 300., theme, cx))
                .child(self.language_picker(translation_controls::Picker::Selection, theme, cx));
        let content = match panel {
            Panel::Loading(_) => div().text_color(muted).child(labels.loading),
            Panel::Failed(reason) => {
                heading = heading.child(
                    div()
                        .id("reader-translation-retry")
                        .cursor_pointer()
                        .rounded(px(theme.radius_sm))
                        .px(px(7.))
                        .py(px(2.))
                        .text_color(theme.primary_deep)
                        .hover(move |s| s.bg(hover))
                        .child(labels.retry)
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.translate_selection(cx);
                        })),
                );
                div().text_color(muted).child(*reason)
            }
            Panel::Ready { text, copied } => {
                heading = heading.child(
                    div()
                        .id("reader-translation-copy")
                        .flex_none()
                        .debug_selector(|| "reader-translation-copy".into())
                        .flex()
                        .gap(px(4.))
                        .items_center()
                        .cursor_pointer()
                        .rounded(px(theme.radius_sm))
                        .px(px(7.))
                        .py(px(2.))
                        .text_color(theme.primary_deep)
                        .hover(move |s| s.bg(hover))
                        .child(icon(
                            if *copied { "check" } else { "copy" },
                            12.,
                            theme.primary_deep,
                        ))
                        .when(compact, |d| d.tooltip(toolbar_tooltip(labels.copy)))
                        .when(!compact, |d| {
                            d.child(if *copied { labels.copied } else { labels.copy })
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(Panel::Ready { text, copied }) =
                                this.selection.as_mut().and_then(|s| s.translation.as_mut())
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                                *copied = true;
                                cx.notify();
                            }
                        })),
                );
                div()
                    .text_color(theme.popover_foreground)
                    .child(text.clone())
            }
        };
        div()
            .debug_selector(|| "reader-translation-panel".into())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap(px(4.))
            .border_t_1()
            .border_color(theme.border_soft)
            .pt(px(6.))
            .pb(px(4.))
            .px(px(3.))
            .child(heading)
            .child(
                div()
                    .id("reader-translation-scroll")
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .w_full()
                    .min_w_0()
                    .child(
                        content
                            .w_full()
                            .min_w_0()
                            .pr(px(6.))
                            .text_size(px(13. * theme.scale))
                            .line_height(px(21. * theme.scale)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replace_dismiss_or_retry_ignores_previous_response() {
        let old = Rc::new(());
        let next = Rc::new(());
        assert!(Panel::Loading(old.clone()).matches(&old));
        assert!(!Panel::Loading(next).matches(&old));
        assert!(!Panel::Failed("failed").matches(&old));
        assert!(
            !Panel::Ready {
                text: "译文".into(),
                copied: false
            }
            .matches(&old)
        );
    }
}
