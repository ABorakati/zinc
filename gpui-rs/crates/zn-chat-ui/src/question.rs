//! The card of one question an assistant asked: its fields, the keys that work in it, and
//! the check of the answer against the question's limits before it is sent.

use ely_core::{
    buttons::{Button, ButtonVariant},
    forms::{CheckboxCard, Enter, Input, RadioCard, TextInput},
    primitives::{Icon, IconName},
    theme::{ActiveTheme, ControlSize, IconSize, Radius, TextSize},
};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    div, prelude::*, px,
};
use serde_json::{Map, Number, Value};

use crate::contract::{
    PendingQuestionView, QuestionFieldKindView, QuestionFieldView, QuestionReply,
    QuestionTextFormat,
};
use crate::scrollbar::{ScrollTarget, render_chat_scrollbar};
use crate::security::sanitize_display_text;

/// The fields scroll inside the card above this height, sooner in a low window.
const MAX_FIELDS_HEIGHT: f32 = 560.0;

struct Field {
    spec: QuestionFieldView,
    title: SharedString,
    input: Option<Entity<TextInput>>,
    /// Chosen options; for yes/no, 0 is yes.
    picked: Vec<usize>,
    /// One handle around each option row, to tell which one has the focus.
    rows: Vec<FocusHandle>,
    group: FocusHandle,
    error: Option<SharedString>,
}

impl Field {
    /// Title and description of each option.
    fn options(&self) -> Vec<(SharedString, Option<SharedString>)> {
        match &self.spec.kind {
            QuestionFieldKindView::Choice { options, .. }
            | QuestionFieldKindView::Choices { options, .. } => options
                .iter()
                .map(|o| {
                    (
                        o.title.clone().into(),
                        o.description.clone().map(Into::into),
                    )
                })
                .collect(),
            QuestionFieldKindView::YesNo { .. } => {
                vec![
                    (zn_ui_theme::tr(zn_i18n::MsgId::CommonYes), None),
                    (zn_ui_theme::tr(zn_i18n::MsgId::CommonNo), None),
                ]
            }
            QuestionFieldKindView::Text { .. } | QuestionFieldKindView::Number { .. } => Vec::new(),
        }
    }

    fn single_choice(&self) -> bool {
        matches!(
            self.spec.kind,
            QuestionFieldKindView::Choice { .. } | QuestionFieldKindView::YesNo { .. }
        )
    }

    fn multiple(&self) -> bool {
        matches!(self.spec.kind, QuestionFieldKindView::Choices { .. })
    }

    fn free_text(&self) -> bool {
        matches!(self.spec.kind, QuestionFieldKindView::Text { .. })
    }
}

/// One waiting question. Emits its one [`QuestionReply`].
pub(crate) struct QuestionCard {
    id: u64,
    message: SharedString,
    /// Display name of the assistant that asks.
    pub(crate) asker: SharedString,
    /// Questions waiting behind this one.
    pub(crate) waiting: usize,
    focus: FocusHandle,
    fields: Vec<Field>,
    /// "Write your own answer", offered when the form has no free text field.
    own: Option<Entity<TextInput>>,
    own_error: Option<SharedString>,
    answered: bool,
    scroll: ScrollHandle,
    /// The field last scrolled into view, so scrolling by hand is left alone.
    shown_field: Option<usize>,
}

impl EventEmitter<QuestionReply> for QuestionCard {}

fn clean(text: &str, max: usize, multi_line: bool) -> SharedString {
    sanitize_display_text(text, max, multi_line).into()
}

impl QuestionCard {
    pub(crate) fn new(
        view: PendingQuestionView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields = view
            .fields
            .into_iter()
            .map(|spec| {
                let title = clean(spec.title.as_deref().unwrap_or(&spec.key), 300, false);
                let mut picked = Vec::new();
                let mut input = None;
                let text = match &spec.kind {
                    QuestionFieldKindView::Text {
                        default, format, ..
                    } => {
                        let lines = if format.is_none() { 4 } else { 1 };
                        Some((default.clone(), lines))
                    }
                    QuestionFieldKindView::Number { default, .. } => {
                        Some((default.as_ref().map(number_text), 1))
                    }
                    QuestionFieldKindView::Choice { options, default } => {
                        picked.extend(
                            default
                                .as_ref()
                                .and_then(|d| options.iter().position(|o| o.value == *d)),
                        );
                        None
                    }
                    QuestionFieldKindView::Choices {
                        options, default, ..
                    } => {
                        picked.extend(
                            (0..options.len()).filter(|&i| default.contains(&options[i].value)),
                        );
                        None
                    }
                    QuestionFieldKindView::YesNo { default } => {
                        picked.extend(default.map(|yes| usize::from(!yes)));
                        None
                    }
                };
                if let Some((default, lines)) = text {
                    let label = title.clone();
                    let entity = cx.new(|cx| {
                        let mut state = TextInput::new(window, cx).label(label);
                        if lines > 1 {
                            state = state.multi_line(1, lines);
                        }
                        if let Some(default) = default {
                            state.set_text(default, cx);
                        }
                        state
                    });
                    input = Some(entity);
                }
                let mut field = Field {
                    spec,
                    title,
                    input,
                    picked,
                    rows: Vec::new(),
                    group: cx.focus_handle(),
                    error: None,
                };
                field.rows = (0..field.options().len())
                    .map(|_| cx.focus_handle())
                    .collect();
                field
            })
            .collect();
        Self {
            id: view.id,
            message: clean(&view.message, 4096, true),
            asker: zn_ui_theme::tr(zn_i18n::MsgId::ChatQuestionAskerDefault),
            waiting: 0,
            focus: cx.focus_handle(),
            fields,
            own: None,
            own_error: None,
            answered: false,
            scroll: ScrollHandle::new(),
            shown_field: None,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// A text field of the card has the focus, so typed keys are its text.
    pub(crate) fn text_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.fields
            .iter()
            .filter_map(|f| f.input.as_ref())
            .chain(self.own.as_ref())
            .any(|input| input.read(cx).focus().is_focused(window))
    }

    /// One question with one single choice: a click on an option answers it. A note field
    /// beside an optional choice may stay empty; beside a required one it can be what an
    /// option asks for, so that form waits for Send.
    fn quick(&self) -> bool {
        let mut choices = self.fields.iter().filter(|f| f.single_choice());
        let (Some(choice), None) = (choices.next(), choices.next()) else {
            return false;
        };
        self.fields.len() == 1
            || (!choice.spec.required
                && self.fields.iter().all(|f| {
                    f.single_choice()
                        || (!f.spec.required
                            && matches!(
                                f.spec.kind,
                                QuestionFieldKindView::Text { format: None, .. }
                            ))
                }))
    }

    fn offers_own_answer(&self) -> bool {
        !self.fields.iter().any(Field::free_text)
    }

    fn reply(&mut self, reply: QuestionReply, cx: &mut Context<Self>) {
        if !self.answered {
            self.answered = true;
            cx.emit(reply);
            cx.notify();
        }
    }

    /// Check the answer and send it, or mark what is wrong.
    fn send(&mut self, cx: &mut Context<Self>) {
        if self.answered {
            return;
        }
        if let Some(own) = &self.own {
            let text = own.read(cx).text().trim().to_owned();
            if text.is_empty() {
                self.own_error = Some(zn_ui_theme::tr(
                    zn_i18n::MsgId::ChatQuestionWriteAnswerFirst,
                ));
                cx.notify();
            } else {
                self.reply(QuestionReply::OwnAnswer { text }, cx);
            }
            return;
        }
        let mut content = Map::new();
        let mut first_error = None;
        for (ix, field) in self.fields.iter_mut().enumerate() {
            let text = field.input.as_ref().map(|i| i.read(cx).text().to_owned());
            match value_of(&field.spec, &field.picked, text.as_deref()) {
                Ok(value) => {
                    field.error = None;
                    if let Some(value) = value {
                        content.insert(field.spec.key.clone(), value);
                    }
                }
                Err(error) => {
                    field.error = Some(error.into());
                    first_error.get_or_insert(ix);
                }
            }
        }
        if let Some(ix) = first_error {
            self.scroll.scroll_to_item(ix + 1);
            cx.notify();
        } else {
            self.reply(QuestionReply::Accept { content }, cx);
        }
    }

    /// Choose, or for checkboxes toggle, option `option` of field `field`.
    fn press(&mut self, field: usize, option: usize, cx: &mut Context<Self>) {
        if self.answered {
            return;
        }
        let quick = self.quick();
        let Some(state) = self.fields.get_mut(field) else {
            return;
        };
        state.error = None;
        if state.multiple() {
            match state.picked.iter().position(|&p| p == option) {
                Some(at) => {
                    state.picked.remove(at);
                }
                None => {
                    state.picked.push(option);
                    state.picked.sort_unstable();
                }
            }
        } else {
            state.picked = vec![option];
            // A choice replaces the words of one's own.
            self.own = None;
            if quick {
                self.send(cx);
            }
        }
        cx.notify();
    }

    fn open_own_answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .multi_line(1, 4)
                .max_len(4000)
                .label(zn_ui_theme::tr(zn_i18n::MsgId::ChatYourOwnAnswer))
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatWriteOwnAnswerPh))
        });
        let focus = input.read(cx).focus().clone();
        window.focus(&focus, cx);
        self.own = Some(input);
        self.own_error = None;
        cx.notify();
    }

    fn focused_option(&self, window: &Window, cx: &gpui::App) -> Option<(usize, usize)> {
        self.fields.iter().enumerate().find_map(|(f, field)| {
            let option = field
                .rows
                .iter()
                .position(|row| row.contains_focused(window, cx))?;
            Some((f, option))
        })
    }

    /// Runs before the controls under the focus see the key.
    fn capture_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => self.reply(QuestionReply::Dismiss, cx),
            // In a text field Enter is an action, taken before; a button presses itself.
            "enter" if !mods.shift => {
                if let Some((f, o)) = self.focused_option(window, cx) {
                    if self.quick() {
                        self.press(f, o, cx);
                    } else {
                        self.send(cx);
                    }
                } else if self.focus.is_focused(window) {
                    self.send(cx);
                } else {
                    return;
                }
            }
            "space" => {
                let Some((f, o)) = self.focused_option(window, cx) else {
                    return;
                };
                self.press(f, o, cx);
            }
            // Arrows move inside a group without choosing: a choice may answer at once.
            "up" | "left" | "down" | "right" => {
                let Some((f, _)) = self.focused_option(window, cx) else {
                    return;
                };
                let back = matches!(key, "up" | "left");
                if back {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                if !self.fields[f].group.contains_focused(window, cx) {
                    if back {
                        window.focus_next(cx);
                    } else {
                        window.focus_prev(cx);
                    }
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn render_field(&self, ix: usize, card: &WeakEntity<Self>, cx: &gpui::App) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = &theme.colors;
        let field = &self.fields[ix];
        let id = self.id;
        let title = if field.spec.required {
            format!("{} *", field.title)
        } else {
            field.title.to_string()
        };
        let quick = self.quick();
        let mut block = div()
            .id(SharedString::from(format!("question-{id}-field-{ix}")))
            .track_focus(&field.group)
            .role(if field.single_choice() {
                Role::RadioGroup
            } else {
                Role::Group
            })
            .aria_label(if field.spec.required {
                SharedString::from(zn_ui_theme::tf(
                    zn_i18n::MsgId::A11yChatFieldRequired,
                    &[("title", zn_i18n::Arg::Text(&field.title))],
                ))
            } else {
                field.title.clone()
            })
            .debug_selector(move || format!("question-field-{ix}"))
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.));
        // A lone field without a title of its own is what the message asks.
        if self.fields.len() > 1 || field.spec.title.is_some() {
            block = block.child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg)
                    .child(title),
            );
        }
        let hint = [
            field
                .spec
                .description
                .as_deref()
                .map(|d| clean(d, 1024, true).to_string()),
            limits_hint(&field.spec.kind),
        ];
        for line in hint.into_iter().flatten() {
            block = block.child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child(line),
            );
        }
        for (o, (label, detail)) in field.options().into_iter().enumerate() {
            let selected = field.picked.contains(&o);
            let option_id = SharedString::from(format!("question-{id}-{ix}-{o}"));
            let weak = card.clone();
            let option = if field.multiple() {
                let mut boxed = CheckboxCard::new(option_id.clone(), selected, label).on_change(
                    move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.press(ix, o, cx));
                    },
                );
                if let Some(detail) = detail {
                    boxed = boxed.description(detail);
                }
                boxed.into_any_element()
            } else {
                let mut radio =
                    RadioCard::new(option_id.clone(), selected, label).on_select(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| this.press(ix, o, cx));
                    });
                if let Some(detail) = detail {
                    radio = radio.description(detail);
                }
                radio.into_any_element()
            };
            let weak = card.clone();
            block = block.child(
                div()
                    .id(SharedString::from(format!("{option_id}-row")))
                    .track_focus(&field.rows[o])
                    .debug_selector(move || format!("question-option-{ix}-{o}"))
                    .w_full()
                    .min_w_0()
                    .child(option)
                    // A radio that is already chosen reports no click, yet the click
                    // still answers.
                    .when(quick && selected, |row| {
                        row.on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.press(ix, o, cx));
                        })
                    }),
            );
        }
        if let Some(input) = &field.input {
            block = block.child(
                div()
                    .debug_selector(move || format!("question-input-{ix}"))
                    .child(
                        Input::new(input)
                            .size(ControlSize::Sm)
                            .invalid(field.error.is_some()),
                    ),
            );
        }
        if let Some(error) = &field.error {
            block = block.child(error_line(
                SharedString::from(format!("question-{id}-error-{ix}")),
                error.clone(),
                cx,
            ));
        }
        block.into_any_element()
    }
}

fn error_line(id: SharedString, text: SharedString, cx: &gpui::App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(text.clone())
        .debug_selector(|| "question-error".to_owned())
        .text_size(theme.text_size(TextSize::Xs))
        .text_color(theme.colors.danger)
        .child(text)
}

impl Render for QuestionCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Tab or a failed check must not leave the focused field out of sight.
        let focused = self
            .fields
            .iter()
            .position(|f| f.group.contains_focused(window, cx));
        if focused != self.shown_field {
            self.shown_field = focused;
            if let Some(ix) = focused {
                self.scroll.scroll_to_item(ix + 1);
            }
        }
        let card = cx.entity().downgrade();
        let id = self.id;
        // All of it if there is room beside the message box and some of the conversation.
        let window_height = f32::from(window.viewport_size().height);
        let max_height = (window_height - 360.)
            .max(window_height * 0.4)
            .min(MAX_FIELDS_HEIGHT);
        let scrollbar = render_chat_scrollbar(
            SharedString::from(format!("question-{id}-sb")),
            ScrollTarget::from(&self.scroll),
            window,
            cx,
        );
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let asks = if self.waiting == 0 {
            zn_i18n::tf(
                zn_i18n::MsgId::ChatQuestionAsks,
                &[("asker", zn_i18n::Arg::Text(&self.asker))],
            )
        } else {
            zn_i18n::tf(
                zn_i18n::MsgId::ChatQuestionAsksMore,
                &[
                    ("asker", zn_i18n::Arg::Text(&self.asker)),
                    ("count", zn_i18n::Arg::Int(self.waiting as i64)),
                ],
            )
        };
        let label = format!("{asks}: {}", self.message);

        let mut body = div()
            .id(SharedString::from(format!("question-{id}-body")))
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .max_h(px(max_height.max(72.)))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .pr(px(8.))
            .child(
                div()
                    .flex_none()
                    .text_size(theme.text_size(TextSize::Sm))
                    .text_color(colors.fg)
                    .child(self.message.clone()),
            );
        for ix in 0..self.fields.len() {
            body = body.child(self.render_field(ix, &card, cx));
        }

        let button = |name: &str, label: SharedString| {
            Button::new(SharedString::from(format!("question-{id}-{name}")), label)
                .size(ControlSize::Sm)
                .disabled(self.answered)
        };
        let dismiss = card.clone();
        let mut buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_end()
            .gap(px(6.))
            .child(
                div()
                    .debug_selector(|| "question-dismiss".to_owned())
                    .child(
                        button("dismiss", zn_ui_theme::tr(zn_i18n::MsgId::ListDismiss))
                            .variant(ButtonVariant::Ghost)
                            .on_click(move |_, _, cx| {
                                let _ = dismiss.update(cx, |this, cx| {
                                    this.reply(QuestionReply::Dismiss, cx);
                                });
                            }),
                    ),
            );
        if self.offers_own_answer() && self.own.is_none() {
            let own = card.clone();
            buttons = buttons.child(
                div().debug_selector(|| "question-own".to_owned()).child(
                    button("own", zn_ui_theme::tr(zn_i18n::MsgId::ChatWriteOwnAnswer))
                        .variant(ButtonVariant::Secondary)
                        .on_click(move |_, window, cx| {
                            let _ = own.update(cx, |this, cx| this.open_own_answer(window, cx));
                        }),
                ),
            );
        }
        if !self.quick() || self.fields.len() > 1 || self.own.is_some() {
            let send = card.clone();
            buttons = buttons.child(
                div().debug_selector(|| "question-send".to_owned()).child(
                    button("send", zn_ui_theme::tr(zn_i18n::MsgId::ChatSend))
                        .variant(ButtonVariant::Primary)
                        .on_click(move |_, _, cx| {
                            let _ = send.update(cx, |this, cx| this.send(cx));
                        }),
                ),
            );
        }

        let has_focus = self.focus.is_focused(window);
        div()
            .id(SharedString::from(format!("question-card-{id}")))
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(label)
            .debug_selector(|| "question-card".to_owned())
            // A field of several lines would break the line: Enter sends, as in the
            // message box, and Shift-Enter breaks the line.
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.text_focused(window, cx) {
                    cx.stop_propagation();
                    this.send(cx);
                }
            }))
            .capture_key_down(cx.listener(Self::capture_key))
            // No key pressed in the card reaches the conversation or the app. A text
            // field takes its text after this, so its keys must go on.
            .on_key_down(cx.listener(|this, _: &KeyDownEvent, window, cx| {
                if !this.text_focused(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(theme.radius(Radius::Lg))
            .border_1()
            .border_color(if has_focus {
                colors.focus
            } else {
                colors.border
            })
            .bg(colors.surface)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Icon::new(IconName::CircleHelp)
                            .size(IconSize::Sm)
                            .color(colors.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.text_size(TextSize::Xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg_muted)
                            .child(asks),
                    ),
            )
            .child(div().relative().min_h(px(0.)).child(body).child(scrollbar))
            .when_some(self.own.clone(), |el, input| {
                el.child(
                    div()
                        .debug_selector(|| "question-own-input".to_owned())
                        .child(Input::new(&input).size(ControlSize::Sm)),
                )
            })
            .when_some(self.own_error.clone(), |el, error| {
                el.child(error_line(
                    SharedString::from(format!("question-{id}-own-error")),
                    error,
                    cx,
                ))
            })
            .child(buttons)
    }
}

fn number_text(number: &Number) -> String {
    match number.as_f64() {
        Some(value) if !number.is_i64() && !number.is_u64() => value.to_string(),
        _ => number.to_string(),
    }
}

/// The limits of a field, said before the user runs into them.
fn limits_hint(kind: &QuestionFieldKindView) -> Option<String> {
    use zn_i18n::MsgId;
    use zn_ui_theme::{tr, tr_args};
    fn range_plain(min: Option<String>, max: Option<String>) -> Option<String> {
        match (min, max) {
            (Some(min), Some(max)) => Some(
                tr_args(
                    MsgId::ChatQuestionRangeTo,
                    &[("min", min.as_str()), ("max", max.as_str())],
                )
                .to_string(),
            ),
            (Some(min), None) => {
                Some(tr_args(MsgId::ChatQuestionAtLeast, &[("min", min.as_str())]).to_string())
            }
            (None, Some(max)) => {
                Some(tr_args(MsgId::ChatQuestionAtMost, &[("max", max.as_str())]).to_string())
            }
            (None, None) => None,
        }
    }
    match kind {
        QuestionFieldKindView::Text {
            min_length,
            max_length,
            format,
            ..
        } => {
            let shape = format.map(|f| {
                tr(match f {
                    QuestionTextFormat::Email => MsgId::ChatQuestionHintEmail,
                    QuestionTextFormat::Uri => MsgId::ChatQuestionHintUri,
                    QuestionTextFormat::Date => MsgId::ChatQuestionHintDate,
                    QuestionTextFormat::DateTime => MsgId::ChatQuestionHintDateTime,
                })
                .to_string()
            });
            let min = min_length.filter(|&m| m > 1).map(|m| m.to_string());
            let max = max_length.map(|m| m.to_string());
            let length = match (min, max) {
                (Some(min), Some(max)) => Some(
                    tr_args(
                        MsgId::ChatQuestionRangeChars,
                        &[("min", min.as_str()), ("max", max.as_str())],
                    )
                    .to_string(),
                ),
                (Some(min), None) => Some(
                    tr_args(MsgId::ChatQuestionAtLeastChars, &[("min", min.as_str())]).to_string(),
                ),
                (None, Some(max)) => Some(
                    tr_args(MsgId::ChatQuestionAtMostChars, &[("max", max.as_str())]).to_string(),
                ),
                (None, None) => None,
            };
            shape.or(length)
        }
        QuestionFieldKindView::Number {
            whole, min, max, ..
        } => {
            let bounds = range_plain(
                min.as_ref().map(number_text),
                max.as_ref().map(number_text),
            );
            Some(match bounds {
                Some(bounds) => {
                    let lower = bounds.to_lowercase();
                    tr_args(
                        if *whole {
                            MsgId::ChatQuestionHintWholeNumberBounds
                        } else {
                            MsgId::ChatQuestionHintNumberBounds
                        },
                        &[("bounds", lower.as_str())],
                    )
                    .to_string()
                }
                None => tr(if *whole {
                    MsgId::ChatQuestionHintWholeNumber
                } else {
                    MsgId::ChatQuestionHintNumber
                })
                .to_string(),
            })
        }
        QuestionFieldKindView::Choices { min, max, .. } => {
            let min = min.filter(|&m| m > 0).map(|m| m.to_string());
            let max = max.map(|m| m.to_string());
            match (min, max) {
                (Some(min), Some(max)) => Some(
                    tr_args(
                        MsgId::ChatQuestionRangeChoices,
                        &[("min", min.as_str()), ("max", max.as_str())],
                    )
                    .to_string(),
                ),
                (Some(min), None) => Some(
                    tr_args(MsgId::ChatQuestionAtLeastChoices, &[("min", min.as_str())])
                        .to_string(),
                ),
                (None, Some(max)) => Some(
                    tr_args(MsgId::ChatQuestionAtMostChoices, &[("max", max.as_str())]).to_string(),
                ),
                (None, None) => Some(tr(MsgId::ChatQuestionHintChooseAny).to_string()),
            }
        }
        QuestionFieldKindView::Choice { .. } | QuestionFieldKindView::YesNo { .. } => None,
    }
}

/// What a field sends, `None` to leave an optional one out, or what is wrong with it.
fn value_of(
    spec: &QuestionFieldView,
    picked: &[usize],
    text: Option<&str>,
) -> Result<Option<Value>, String> {
    use zn_i18n::MsgId;
    use zn_ui_theme::{tr, tr_args};
    let missing = |id: MsgId| {
        if spec.required {
            Err(tr(id).to_string())
        } else {
            Ok(None)
        }
    };
    match &spec.kind {
        QuestionFieldKindView::Text {
            min_length,
            max_length,
            format,
            pattern,
            ..
        } => {
            let text = text.unwrap_or_default();
            if text.trim().is_empty() {
                return missing(MsgId::ChatQuestionErrRequired);
            }
            let length = text.chars().count() as u64;
            if let Some(min) = min_length.filter(|&m| length < u64::from(m)) {
                let min_s = min.to_string();
                return Err(tr_args(MsgId::ChatQuestionErrMinChars, &[("min", min_s.as_str())]).to_string());
            }
            if let Some(max) = max_length.filter(|&m| length > u64::from(m)) {
                let max_s = max.to_string();
                return Err(tr_args(MsgId::ChatQuestionErrMaxChars, &[("max", max_s.as_str())]).to_string());
            }
            if let Some(format) = format {
                check_format(*format, text)?;
            }
            // A pattern this engine cannot read is left to the assistant's own check.
            if let Some(pattern) = pattern
                && let Ok(pattern) = regex::RegexBuilder::new(pattern)
                    .size_limit(1 << 16)
                    .build()
                && !pattern.is_match(text)
            {
                return Err(tr(MsgId::ChatQuestionErrPattern).to_string());
            }
            Ok(Some(Value::String(text.to_owned())))
        }
        QuestionFieldKindView::Number {
            whole, min, max, ..
        } => {
            let text = text.unwrap_or_default().trim();
            if text.is_empty() {
                return missing(MsgId::ChatQuestionErrRequired);
            }
            let number = if *whole {
                text.parse::<i64>()
                    .map(Number::from)
                    .map_err(|_| tr(MsgId::ChatQuestionErrWholeNumber).to_string())?
            } else {
                text.parse::<i64>()
                    .ok()
                    .map(Number::from)
                    .or_else(|| text.parse::<f64>().ok().and_then(Number::from_f64))
                    .ok_or_else(|| tr(MsgId::ChatQuestionErrNumber).to_string())?
            };
            // Whole numbers are compared as integers, which `f64` would round.
            let below = |bound: &Number| match (number.as_i64(), bound.as_i64()) {
                (Some(n), Some(b)) => n < b,
                _ => number.as_f64() < bound.as_f64(),
            };
            let above = |bound: &Number| match (number.as_i64(), bound.as_i64()) {
                (Some(n), Some(b)) => n > b,
                _ => number.as_f64() > bound.as_f64(),
            };
            if let Some(min) = min.as_ref().filter(|b| below(b)) {
                let min_s = number_text(min);
                return Err(tr_args(MsgId::ChatQuestionErrMinNum, &[("min", min_s.as_str())]).to_string());
            }
            if let Some(max) = max.as_ref().filter(|b| above(b)) {
                let max_s = number_text(max);
                return Err(tr_args(MsgId::ChatQuestionErrMaxNum, &[("max", max_s.as_str())]).to_string());
            }
            Ok(Some(Value::Number(number)))
        }
        QuestionFieldKindView::Choice { options, .. } => {
            match picked.first().and_then(|&i| options.get(i)) {
                Some(option) => Ok(Some(Value::String(option.value.clone()))),
                None => missing(MsgId::ChatQuestionErrChooseOne),
            }
        }
        QuestionFieldKindView::Choices {
            options, min, max, ..
        } => {
            if picked.is_empty() {
                return missing(MsgId::ChatQuestionErrChooseAtLeastOne);
            }
            let count = picked.len() as u64;
            if let Some(min) = min.filter(|&m| count < m) {
                let min_s = min.to_string();
                return Err(tr_args(MsgId::ChatQuestionErrChooseAtLeast, &[("min", min_s.as_str())]).to_string());
            }
            if let Some(max) = max.filter(|&m| count > m) {
                let max_s = max.to_string();
                return Err(tr_args(MsgId::ChatQuestionErrChooseAtMost, &[("max", max_s.as_str())]).to_string());
            }
            Ok(Some(Value::Array(
                picked
                    .iter()
                    .filter_map(|&i| options.get(i))
                    .map(|o| Value::String(o.value.clone()))
                    .collect(),
            )))
        }
        QuestionFieldKindView::YesNo { .. } => match picked.first() {
            Some(&i) => Ok(Some(Value::Bool(i == 0))),
            None => missing(MsgId::ChatQuestionErrChooseYesNo),
        },
    }
}

fn check_format(format: QuestionTextFormat, text: &str) -> Result<(), String> {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let date = |s: &str| {
        let mut parts = s.split('-');
        let (Some(year), Some(month), Some(day), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        if !(digits(year, 4) && digits(month, 2) && digits(day, 2)) {
            return false;
        }
        let (year, month, day) = (
            year.parse::<u32>().unwrap_or(0),
            month.parse::<u32>().unwrap_or(0),
            day.parse::<u32>().unwrap_or(0),
        );
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let last = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => 28 + u32::from(leap),
            _ => 0,
        };
        (1..=last).contains(&day)
    };
    let time = |s: &str| {
        // HH:MM:SS, an optional fraction, then Z or ±HH:MM.
        let bytes = s.as_bytes();
        let clock = |s: &str, max: [u32; 3]| {
            let parts: Vec<&str> = s.split(':').collect();
            parts.len() <= 3
                && parts
                    .iter()
                    .zip(max)
                    .all(|(p, max)| digits(p, 2) && p.parse::<u32>().is_ok_and(|v| v <= max))
        };
        let Some(zone_at) = bytes
            .iter()
            .position(|b| matches!(b, b'Z' | b'z' | b'+' | b'-'))
        else {
            return false;
        };
        let (local, zone) = s.split_at(zone_at);
        let (local, fraction) = local.split_once('.').unwrap_or((local, "0"));
        let zone_ok =
            zone.eq_ignore_ascii_case("z") || (zone.len() == 6 && clock(&zone[1..], [23, 59, 0]));
        local.len() == 8
            && clock(local, [23, 59, 60])
            && !fraction.is_empty()
            && fraction.bytes().all(|b| b.is_ascii_digit())
            && zone_ok
    };
    let ok = match format {
        QuestionTextFormat::Email => text.split_once('@').is_some_and(|(name, host)| {
            !name.is_empty()
                && !host.is_empty()
                && !host.contains('@')
                && !text.chars().any(char::is_whitespace)
        }),
        QuestionTextFormat::Uri => text.split_once(':').is_some_and(|(scheme, rest)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
                && !rest.is_empty()
                && !text.chars().any(char::is_whitespace)
        }),
        QuestionTextFormat::Date => date(text),
        QuestionTextFormat::DateTime => text
            .split_once(['T', 't'])
            .is_some_and(|(d, t)| date(d) && time(t)),
    };
    if ok {
        return Ok(());
    }
    Err(zn_ui_theme::tr(match format {
        QuestionTextFormat::Email => zn_i18n::MsgId::ChatQuestionErrEmail,
        QuestionTextFormat::Uri => zn_i18n::MsgId::ChatQuestionErrUri,
        QuestionTextFormat::Date => zn_i18n::MsgId::ChatQuestionErrDate,
        QuestionTextFormat::DateTime => zn_i18n::MsgId::ChatQuestionErrDateTime,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::QuestionOptionView;

    fn check(kind: QuestionFieldKindView, text: &str) -> Result<Option<Value>, String> {
        let spec = QuestionFieldView {
            key: "k".into(),
            title: None,
            description: None,
            required: false,
            kind,
        };
        value_of(&spec, &[0, 1], Some(text))
    }

    fn text(format: Option<QuestionTextFormat>, pattern: Option<&str>) -> QuestionFieldKindView {
        QuestionFieldKindView::Text {
            default: None,
            min_length: Some(2),
            max_length: Some(30),
            format,
            pattern: pattern.map(str::to_owned),
        }
    }

    fn number(whole: bool, min: i64, max: i64) -> QuestionFieldKindView {
        QuestionFieldKindView::Number {
            whole,
            min: Some(min.into()),
            max: Some(max.into()),
            default: None,
        }
    }

    #[test]
    fn answers_are_checked_against_the_limits() {
        use QuestionTextFormat::{Date, DateTime, Email, Uri};
        assert!(check(text(None, None), "a").is_err());
        assert!(check(text(None, None), &"a".repeat(31)).is_err());
        // Characters, not bytes.
        assert!(check(text(None, None), &"é".repeat(30)).is_ok());
        assert_eq!(check(text(None, None), "  "), Ok(None));
        assert!(check(text(None, Some("^[a-z]+$")), "ab1").is_err());
        assert!(check(text(None, Some("(?=unreadable)")), "ab1").is_ok());
        for (format, good, bad) in [
            (Email, "a@b.org", "a b@c"),
            (Uri, "https://example.org", "example.org"),
            (Date, "2028-02-29", "2026-02-29"),
            (DateTime, "2026-01-31T14:30:00.5+01:00", "2026-01-31 14:30"),
        ] {
            assert!(check(text(Some(format), None), good).is_ok(), "{good}");
            assert!(check(text(Some(format), None), bad).is_err(), "{bad}");
        }
        assert_eq!(check(number(true, 1, 9), " 3 "), Ok(Some(3.into())));
        assert!(check(number(true, 1, 9), "3.5").is_err());
        assert!(check(number(true, 1, 9), "10").is_err());
        assert!(check(number(false, 1, 9), "0.5").is_err());
        assert!(check(number(false, 1, 9), "NaN").is_err());
        // 2^53 + 1 is above 2^53, which `f64` cannot tell apart.
        assert!(check(number(true, 0, 1 << 53), "9007199254740993").is_err());
        let choices = QuestionFieldKindView::Choices {
            options: ["a", "b"]
                .map(|v| QuestionOptionView {
                    value: v.into(),
                    title: v.into(),
                    description: None,
                })
                .to_vec(),
            default: Vec::new(),
            min: None,
            max: Some(1),
        };
        assert!(check(choices, "").is_err());
    }
}
