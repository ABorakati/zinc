//! One language choice shared by the inline translation and bilingual reading.
use super::*;
use gpui::{Anchor, anchored, deferred};

#[cfg(not(target_arch = "wasm32"))]
mod disk;
#[cfg(not(target_arch = "wasm32"))]
mod google;
mod labels;
use labels::{LANGUAGES, Language};

#[cfg(test)]
thread_local! {
    pub(super) static FIXTURE_REQUESTS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_translation(source: &str, target: &str) -> Result<String, &'static str> {
    #[cfg(test)]
    FIXTURE_REQUESTS.set(FIXTURE_REQUESTS.get() + 1);
    google::translate(source, target)
}

#[derive(Clone, Copy, Default)]
struct AutoSelection(bool);
impl gpui::Global for AutoSelection {}

pub(super) fn restore_language(cx: &mut Context<ReaderView>) {
    #[cfg(not(target_arch = "wasm32"))]
    if cx.try_global::<Language>().is_none() {
        let target = disk::preferred()
            .and_then(|code| LANGUAGES.iter().find(|l| l.code == code).copied())
            .unwrap_or_default();
        cx.set_global(target);
        cx.set_global(AutoSelection(disk::auto_enabled()));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Picker {
    Selection,
    Reading,
}

// Budgets cover UTF-8 payloads per reader. Entry limits also bound map overhead.
const SELECTION_BYTES: usize = 512 * 1024;
const PARAGRAPH_BYTES: usize = 4 * 1024 * 1024;
const PARAGRAPH_LIMIT: usize = 512;
const TOO_LARGE: &str = "This section is too long. Select a shorter passage to translate.";

#[derive(Default)]
pub(super) struct Translations {
    language: Language,
    menu: Option<Picker>,
    pub(super) bilingual: bool,
    cache: HashMap<SharedString, SharedString>,
    cache_bytes: usize,
    // Recent selections are scoped to this reader and are never stored on disk.
    recent: std::collections::VecDeque<(String, &'static str, SharedString)>,
    #[cfg(not(target_arch = "wasm32"))]
    disk: disk::Store,
    checked: std::collections::HashSet<SharedString>,
    busy: Option<Rc<()>>,
    error: Option<&'static str>,
}
impl Translations {
    pub(super) fn recent_selection(&self, source: &str, target: &str) -> Option<SharedString> {
        if self.bilingual && target == self.language.code {
            if let Some(hit) = self.cache.get(source) {
                return Some(hit.clone());
            }
        }
        self.recent
            .iter()
            .find(|(s, l, _)| *l == target && s == source)
            .map(|(_, _, value)| value.clone())
    }
    pub(super) fn remember_selection(
        &mut self,
        source: String,
        target: &'static str,
        value: SharedString,
    ) {
        let mut bytes = source.len() + value.len();
        if bytes > SELECTION_BYTES {
            return;
        }
        self.recent.push_front((source, target, value));
        let keep = self
            .recent
            .iter()
            .skip(1)
            .take(63)
            .take_while(|(src, _, dst)| {
                bytes += src.len() + dst.len();
                bytes <= SELECTION_BYTES
            })
            .count();
        self.recent.truncate(1 + keep);
    }

    fn cache_paragraph(&mut self, source: SharedString, text: SharedString) {
        if self.cache.contains_key(&source) {
            return;
        }
        let bytes = source.len() + text.len();
        if self.cache.len() >= PARAGRAPH_LIMIT || bytes > PARAGRAPH_BYTES - self.cache_bytes {
            self.error = Some(TOO_LARGE);
            return;
        }
        self.cache_bytes += bytes;
        self.cache.insert(source, text);
    }
    fn reset(&mut self) {
        self.cache.clear();
        self.cache_bytes = 0;
        self.checked.clear();
        self.error = None;
        self.busy = None;
        self.menu = None;
    }
    pub(super) fn stop(&mut self) {
        self.bilingual = false;
        self.reset();
    }
}

impl ReaderView {
    pub(super) fn auto_enabled(cx: &App) -> bool {
        cx.try_global::<AutoSelection>().is_some_and(|s| s.0)
    }
    pub(super) fn auto_button(
        &self,
        compact: bool,
        t: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let enabled = Self::auto_enabled(cx);
        let labels = self.preferred_language(cx);
        let hint = if enabled {
            labels.auto_off
        } else {
            labels.auto_on
        };
        let hover = t.primary_soft;
        div()
            .id("selection-auto")
            .debug_selector(|| "selection-auto".into())
            .tab_index(0)
            .role(gpui::Role::Switch)
            .aria_label(hint)
            .aria_toggled(if enabled {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .h(px(22.))
            .px(px(4.))
            .rounded(px(t.radius_sm))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tooltip(toolbar_tooltip(hint))
            .when(!compact, |d| {
                d.child(
                    div()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(11.5 * t.scale))
                        .text_color(if enabled {
                            t.primary_deep
                        } else {
                            t.foreground
                        })
                        .child("Auto"),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded_full()
                    .w(px(26.))
                    .h(px(15.))
                    .p(px(2.))
                    .bg(if enabled { t.primary } else { t.switch_off })
                    .when(enabled, |d| d.justify_end())
                    .child(
                        div()
                            .size(px(11.))
                            .rounded_full()
                            .bg(t.background)
                            .shadow(t.sm_shadow()),
                    ),
            )
            .on_click(cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
                let new_value = !Self::auto_enabled(cx);
                #[cfg(not(target_arch = "wasm32"))]
                disk::remember_auto(new_value);
                cx.set_global(AutoSelection(new_value));
                cx.notify();
            }))
    }

    pub(super) fn preferred_language(&self, cx: &Context<Self>) -> Language {
        if self.translations.bilingual
            || self
                .selection
                .as_ref()
                .is_some_and(|s| s.translation.is_some())
        {
            self.translations.language
        } else {
            cx.try_global::<Language>().copied().unwrap_or_default()
        }
    }
    pub(super) fn start_selection_language(&mut self, cx: &Context<Self>) -> &'static str {
        self.translations.language = self.preferred_language(cx);
        self.translations.menu = None;
        self.translations.language.code
    }
    fn choose_language(&mut self, lang: Language, cx: &mut Context<Self>) {
        self.translations.menu = None;
        if lang != self.preferred_language(cx) {
            cx.set_global(lang);
            #[cfg(not(target_arch = "wasm32"))]
            disk::remember(lang.code);
            self.translations.language = lang;
            self.translations.reset();
            if self.translations.bilingual {
                self.reading_cache.borrow_mut().reset_translation_layout();
            }
            if self
                .selection
                .as_mut()
                .is_some_and(|s| s.translation.take().is_some())
            {
                self.translate_selection(cx);
            }
        }
        cx.notify();
    }
    pub(super) fn language_picker(
        &self,
        at: Picker,
        t: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = self.preferred_language(cx);
        let open = self.translations.menu == Some(at);
        let is_bar = at == Picker::Reading;
        let key = if is_bar {
            "reading-target"
        } else {
            "selection-target"
        };
        let hover = t.primary_soft;
        let button = div()
            .id(key)
            .debug_selector(move || key.into())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .h(px(22.))
            .px(px(7.))
            .rounded(px(t.radius_sm))
            .border_1()
            .border_color(if open { t.primary } else { t.border })
            .text_color(t.primary_deep)
            .text_size(px(11.5 * t.scale))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.translations.menu = (!open).then_some(at);
                    cx.notify();
                }),
            )
            .child(current.name)
            .child(icon("chevron-down", 12., t.primary_deep));
        let mut anchor = div().relative().flex_none().child(button);
        if open {
            let mut list = div()
                .id("translate-languages")
                .debug_selector(|| "translate-languages".into())
                .occlude()
                .w(px(190. * t.scale.max(1.)))
                .max_h(px(248.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .p(px(4.))
                .gap(px(1.))
                .rounded(px(t.radius_md))
                .border_1()
                .border_color(t.border)
                .bg(t.popover)
                .shadow(t.raised_shadow())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    if this.translations.menu == Some(at) {
                        this.translations.menu = None;
                        cx.notify();
                    }
                }));
            for &lang in LANGUAGES {
                let chosen = current == lang;
                list = list.child(
                    div()
                        .id(SharedString::from(format!(
                            "translation-language-{}",
                            lang.code
                        )))
                        .debug_selector(move || format!("language-{}", lang.code))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .px(px(9.))
                        .h(px(28. * t.scale.max(1.)))
                        .rounded(px(t.radius_sm))
                        .cursor_pointer()
                        .text_size(px(12. * t.scale))
                        .text_color(if chosen {
                            t.primary_deep
                        } else {
                            t.popover_foreground
                        })
                        .when(chosen, |d| d.bg(hover))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.choose_language(lang, cx);
                        }))
                        .child(lang.name)
                        .when(chosen, |d| d.child(icon("check", 13., t.primary_deep))),
                );
            }
            anchor =
                anchor.child(div().absolute().top(px(25.)).right_0().child(
                    deferred(anchored().anchor(Anchor::TopRight).child(list)).with_priority(3),
                ));
        }
        anchor
    }

    pub(super) fn reading_translation_controls(
        &self,
        t: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let labels = self.preferred_language(cx);
        let on = self.translations.bilingual;
        let hover = t.primary_soft;
        let fg = if on { t.primary_deep } else { t.foreground };
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .flex_none()
            .child(
                div()
                    .id("reading-bilingual")
                    .debug_selector(|| "reading-bilingual".into())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(t.radius_sm))
                    .border_1()
                    .border_color(if on { t.primary } else { t.border })
                    .cursor_pointer()
                    .when(on, |d| d.bg(hover))
                    .hover(move |s| s.bg(hover))
                    .tooltip(toolbar_tooltip(if on {
                        labels.disable
                    } else {
                        labels.enable
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        let next = !this.translations.bilingual;
                        this.translations.language = this.preferred_language(cx);
                        this.translations.reset();
                        this.translations.bilingual = next;
                        this.reading_cache.borrow_mut().reset_translation_layout();
                        cx.notify();
                    }))
                    .child(icon("languages", 13., fg))
                    .child(
                        div()
                            .text_size(px(11.5 * t.scale))
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child("Bilingual"),
                    )
                    .when(on, |d| d.child(icon("check", 12., fg))),
            )
            .child(self.language_picker(Picker::Reading, t, cx))
    }

    pub(super) fn paragraph_translation(
        &self,
        source: &SharedString,
        row: usize,
        t: &ThemeTokens,
        ink: gpui::Hsla,
        accent: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> Div {
        let size = self.reading_options.clamped_font_size();
        let line = div()
            .w_full()
            .flex_none()
            .mt(px(6.))
            .pl(px(12.))
            .border_l_2()
            .border_color(with_alpha(accent, 0.4))
            .text_size(px(size * 0.95))
            .line_height(px((size * 1.65).round()))
            .text_color(with_alpha(ink, 0.88));
        if let Some(text) = self.translations.cache.get(source) {
            line.debug_selector(|| "reading-translation-ready".into())
                .child(text.clone())
        } else if let Some(reason) = self.translations.error {
            line.child(
                div()
                    .id(("translation-retry", row))
                    .cursor_pointer()
                    .text_size(px(12. * t.scale))
                    .text_color(accent)
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.translations.error = None;
                        cx.notify();
                    }))
                    .child(format!("{reason}  {}", self.translations.language.retry)),
            )
        } else {
            line.debug_selector(|| "reading-translation-loading".into())
                .text_size(px(12. * t.scale))
                .text_color(with_alpha(ink, 0.6))
                .child(self.translations.language.loading)
        }
    }

    // Resolve the entire mounted slice before starting a network request.
    // A miss or network failure must not block later cached paragraphs.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn load_paragraphs(
        &mut self,
        mut mounted: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if !self.reading_view
            || !self.translations.bilingual
            || self.translations.busy.is_some()
            || mounted.is_empty()
        {
            return;
        }
        let state = &mut self.translations;
        // Keep nearby results until the cache approaches its budget. Off-screen
        // rows can always be reloaded from disk when the reader scrolls back.
        if state.cache_bytes >= PARAGRAPH_BYTES / 2 || state.cache.len() >= PARAGRAPH_LIMIT / 2 {
            state.cache.retain(|key, _| mounted.contains(key));
            state.cache_bytes = state.cache.iter().map(|(k, v)| k.len() + v.len()).sum();
        }
        mounted.retain(|s| !state.cache.contains_key(s));
        if mounted.len() > PARAGRAPH_LIMIT
            || mounted.iter().map(|s| s.len()).sum::<usize>() > PARAGRAPH_BYTES / 2
        {
            if state.error != Some(TOO_LARGE) {
                state.error = Some(TOO_LARGE);
                cx.notify();
            }
            return;
        }
        let missing = mounted;
        state.checked.retain(|s| missing.contains(s));
        if missing.is_empty() {
            return;
        }
        let unchecked: Vec<_> = missing
            .iter()
            .filter(|s| !self.translations.checked.contains(*s))
            .map(ToString::to_string)
            .collect();
        if unchecked.is_empty() {
            if self.translations.error.is_none() {
                self.request_paragraph(missing[0].clone(), cx);
            }
            return;
        }
        let token = Rc::new(());
        self.translations.busy = Some(token.clone());
        let paper = self.attachment_key.clone();
        let lang = self.translations.language.code;
        let disk = self.translations.disk.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let hits = cx
                .background_executor()
                .spawn(async move { disk.lookup(&paper, lang, &unchecked) })
                .await;
            this.update(cx, |view, cx| {
                let tr = &mut view.translations;
                if !tr.busy.as_ref().is_some_and(|t| Rc::ptr_eq(t, &token)) {
                    return;
                }
                tr.busy = None;
                tr.checked.extend(missing);
                for (src, dst) in hits {
                    tr.cache_paragraph(src.into(), dst.into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn request_paragraph(&mut self, source: SharedString, cx: &mut Context<Self>) {
        if !self.reading_view
            || !self.translations.bilingual
            || self.translations.busy.is_some()
            || self.translations.error.is_some()
        {
            return;
        }
        let token = Rc::new(());
        self.translations.busy = Some(token.clone());
        #[cfg(test)]
        assert!(
            std::env::var_os("ZN_TRANSLATION_CACHE_ONLY_TEST").is_none(),
            "reopening a cached article must not request a translation"
        );
        let language = self.translations.language.code;
        let disk = self.translations.disk.clone();
        let paper = self.attachment_key.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut out = String::new();
            let mut error = None;
            for part in split_paragraph(&source) {
                if !this
                    .update(cx, |v, _| {
                        v.reading_view
                            && v.translations
                                .busy
                                .as_ref()
                                .is_some_and(|t| Rc::ptr_eq(t, &token))
                    })
                    .unwrap_or(false)
                {
                    return;
                }
                let chunk = part.to_owned();
                match cx
                    .background_executor()
                    .spawn(async move { run_translation(&chunk, language) })
                    .await
                {
                    Ok(value) => {
                        if out.len() + value.len() + 1 > PARAGRAPH_BYTES / 2 {
                            error = Some(TOO_LARGE);
                            break;
                        }
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(value.trim());
                    }
                    Err(reason) => {
                        error = Some(reason);
                        break;
                    }
                }
            }
            if error.is_none() && !out.trim().is_empty() {
                let text = source.to_string();
                out = cx
                    .background_executor()
                    .spawn(async move {
                        disk.save(&paper, language, &text, &out);
                        out
                    })
                    .await;
            }
            this.update(cx, |view, cx| {
                if !view
                    .translations
                    .busy
                    .as_ref()
                    .is_some_and(|t| Rc::ptr_eq(t, &token))
                {
                    return;
                }
                view.translations.busy = None;
                if let Some(reason) = error {
                    view.translations.error = Some(reason);
                } else {
                    view.translations.cache_paragraph(source, out.into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn collect_mounted_paragraph(&self) -> bool {
        self.translations.bilingual && self.translations.busy.is_none()
    }
}

fn split_paragraph(mut text: &str) -> Vec<&str> {
    let mut chunks = Vec::new();
    while let Some((limit, _)) = text.char_indices().nth(4400) {
        let cut = text[..limit]
            .rmatch_indices([' ', '.', '。', '!', '?', '！', '？', '\n'])
            .find(|(i, _)| *i > limit / 2)
            .map_or(limit, |(i, c)| i + c.len());
        let (part, rest) = text.split_at(cut);
        chunks.push(part);
        text = rest;
    }
    if !text.trim().is_empty() {
        chunks.push(text);
    }
    chunks
}

#[cfg(test)]
impl ReaderView {
    pub(super) fn assert_bilingual_result(&self, chinese: bool) {
        let tr = &self.translations;
        eprintln!(
            "{} paragraphs, {} error={:?}",
            tr.cache.len(),
            tr.language.code,
            tr.error
        );
        assert!(tr.bilingual && tr.error.is_none() && tr.cache.len() == 2);
        assert!(
            tr.cache
                .values()
                .all(|s| s.chars().any(|ch| ('一'..='鿿').contains(&ch)) == chinese)
        );
    }
}

#[test]
fn split_translation_paragraph_without_losing_text() {
    let text = "分段测试。Some example words. ".repeat(1000);
    let parts = split_paragraph(&text);
    assert!(parts.iter().all(|p| p.chars().count() <= 4400));
    assert_eq!(parts.concat(), text);
}

#[test]
fn localized_translation_labels() {
    let mut codes = std::collections::HashSet::new();
    for lang in LANGUAGES {
        assert!(codes.insert(lang.code));
        assert!(lang.enable.contains("Google") && lang.send.contains("Google"));
        for s in [
            lang.auto_on,
            lang.auto_off,
            lang.enable,
            lang.disable,
            lang.name,
            lang.send,
            lang.hide,
            lang.loading,
            lang.retry,
            lang.copy,
            lang.copied,
        ] {
            assert!(!s.is_empty());
        }
    }
    assert_eq!(codes.len(), 20);
}

#[test]
fn translation_cache_budgets() {
    let mut state = Translations::default();
    let large = "x".repeat(SELECTION_BYTES / 2);
    for i in 0..3 {
        state.remember_selection(i.to_string(), "fr", large.clone().into());
    }
    assert_eq!(state.recent.len(), 1);
    assert!(state.recent_selection("2", "en").is_none());
    assert!(state.recent_selection("2", "fr").is_some());
    for i in 0..100 {
        state.cache_paragraph(i.to_string().into(), large.clone().into());
    }
    assert!(state.cache_bytes <= PARAGRAPH_BYTES);
    assert_eq!(state.error, Some(TOO_LARGE));
    state.reset();
    assert_eq!(state.cache_bytes, 0);
    assert!(state.cache.is_empty());
}
