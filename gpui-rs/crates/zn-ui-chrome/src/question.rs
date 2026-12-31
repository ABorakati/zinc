//! A question that only the person may answer: may a program use or change the library, may a file
//! that can run code be opened. The app shows it as a dialog, the engine without a window in a
//! small window of its own (`zn-gpui-app/src/prompt_window.rs`).
//!
//! It can appear while the person is typing or clicking elsewhere. So nothing says yes by default,
//! and the buttons that say yes wait first (see [`Arming`]).

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Keystroke, MouseButton, Render, Role, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use zn_engine_ctl::{PendingPrompt, PromptAnswer};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::AppState;
use zn_ui_theme::rtl::LogicalStyled as _;
use zn_ui_theme::{Arming, ButtonVariant, ThemeTokens, button, icon, tr};

use crate::OverlayHostView;

type OnAnswer = Box<dyn FnOnce(PromptAnswer, &mut App)>;

struct Wording {
    title: SharedString,
    body: String,
    list: Vec<String>,
    notes: Vec<SharedString>,
    refuse: SharedString,
    approve: SharedString,
    approve_style: ButtonVariant,
    /// The button for a yes that lasts.
    always: Option<SharedString>,
}

/// Who asks, as far as it says so itself. Program names and extension origins are untrusted data:
/// never translated, and isolated via `Arg::Text` / `Arg::Ltr` so they cannot reorder RTL sentences.
fn claimant(name: &str, origin: Option<&str>) -> String {
    let name = name.trim();
    let origin = origin.map(str::trim).filter(|origin| !origin.is_empty());
    match (name.is_empty(), origin) {
        (true, None) => zn_i18n::t(MsgId::QuestionClaimantUnnamed).to_string(),
        (false, None) => zn_i18n::tf(MsgId::QuestionClaimantNamed, &[("name", Arg::Text(name))]),
        (true, Some(origin)) => zn_i18n::tf(
            MsgId::QuestionClaimantUnnamedExt,
            &[("origin", Arg::Ltr(origin))],
        ),
        (false, Some(origin)) => zn_i18n::tf(
            MsgId::QuestionClaimantNamedExt,
            &[("name", Arg::Text(name)), ("origin", Arg::Ltr(origin))],
        ),
    }
}

fn wording(prompt: &PendingPrompt) -> Wording {
    let base = Wording {
        title: tr(MsgId::AppPromptAllowAccess),
        body: String::new(),
        list: Vec::new(),
        notes: Vec::new(),
        refuse: tr(MsgId::ChatDontAllow),
        approve: tr(MsgId::AppPromptApproveAccess),
        approve_style: ButtonVariant::Danger,
        always: None,
    };
    match prompt {
        PendingPrompt::ClientPairing(pairing) => {
            let who = claimant(&pairing.client_name, pairing.origin.as_deref());
            Wording {
                body: zn_i18n::tf(MsgId::AppPromptPairingBody, &[("who", Arg::Text(&who))]),
                ..base
            }
        }
        PendingPrompt::ProgramOpen(open) => {
            let title = match open.title.trim() {
                "" => open.attachment_key.as_str(),
                title => title,
            };
            Wording {
                title: tr(MsgId::AppPromptOpenProgram),
                body: zn_i18n::tf(
                    MsgId::AppPromptOpenProgramBody,
                    &[("title", Arg::Text(title)), ("path", Arg::Ltr(&open.path))],
                ),
                refuse: tr(MsgId::AppPromptRefuseOpen),
                approve: tr(MsgId::AppPromptApproveOpen),
                ..base
            }
        }
        PendingPrompt::AssistantCommand(command) => Wording {
            title: tr(MsgId::QuestionAssistantCmdTitle),
            body: zn_i18n::tf(
                MsgId::QuestionAssistantCmdBody,
                &[("title", Arg::Text(&command.title))],
            ),
            list: command
                .details
                .iter()
                .map(|(label, value)| format!("{label}: {value}"))
                .collect(),
            notes: vec![tr(MsgId::QuestionAskAgainNote)],
            approve: tr(MsgId::QuestionBtnAllow),
            approve_style: ButtonVariant::Primary,
            ..base
        },
        PendingPrompt::LibraryChange(change) => {
            let who = claimant(&change.program, change.origin.as_deref());
            let (body, list) = match change.changes.as_slice() {
                [] => (
                    zn_i18n::tf(MsgId::QuestionLibChangeBodyGeneric, &[("who", Arg::Text(&who))]),
                    Vec::new(),
                ),
                [only] => (
                    zn_i18n::tf(
                        MsgId::QuestionLibChangeBodyOne,
                        &[("who", Arg::Text(&who)), ("change", Arg::Text(only))],
                    ),
                    Vec::new(),
                ),
                several => (
                    zn_i18n::tf(MsgId::QuestionLibChangeBodyMany, &[("who", Arg::Text(&who))]),
                    several.to_vec(),
                ),
            };
            Wording {
                title: tr(MsgId::QuestionLibChangeTitle),
                body,
                list,
                notes: if change.asks_for_key() {
                    vec![
                        tr(MsgId::QuestionCannotCheckNameNote),
                        tr(MsgId::QuestionAllowOneChangeNote),
                        tr(MsgId::QuestionAlwaysAllowNote),
                    ]
                } else {
                    vec![
                        tr(MsgId::QuestionCannotCheckNameNote),
                        tr(MsgId::QuestionAskAgainNote),
                    ]
                },
                refuse: tr(MsgId::QuestionBtnDeny),
                approve: tr(MsgId::QuestionBtnAllow),
                approve_style: ButtonVariant::Primary,
                always: change
                    .asks_for_key()
                    .then(|| tr(MsgId::QuestionBtnAlwaysAllow)),
            }
        }
    }
}

/// The question in a few words, for the title of its window and for screen readers.
pub fn title(prompt: &PendingPrompt) -> SharedString {
    wording(prompt).title
}

pub struct QuestionView {
    wording: Wording,
    /// The text scrolls in the space there is, instead of the question growing with it.
    fills_window: bool,
    arming: Arming,
    on_answer: Option<OnAnswer>,
}

impl QuestionView {
    /// `on_answer` runs once, with a yes only for a press of a button that says so.
    pub fn new(
        prompt: &PendingPrompt,
        fills_window: bool,
        on_answer: impl FnOnce(PromptAnswer, &mut App) + 'static,
    ) -> Self {
        Self {
            wording: wording(prompt),
            fills_window,
            arming: Arming::default(),
            on_answer: Some(Box::new(on_answer)),
        }
    }

    pub fn answer(&mut self, answer: PromptAnswer, cx: &mut App) {
        if answer != PromptAnswer::Refuse && !self.arming.armed() {
            return;
        }
        if let Some(on_answer) = self.on_answer.take() {
            on_answer(answer, cx);
        }
    }

    /// Tells the question about a key. `true` if the person is typing, which was meant for
    /// something else: the caller then takes the focus from the buttons.
    pub fn typed(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let typing = Arming::is_text(key);
        if typing {
            self.arming.restart(|view| &mut view.arming, cx);
        }
        typing
    }
}

impl Render for QuestionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.arming.follow(|view| &mut view.arming, window, cx);

        let theme = cx.global::<ThemeTokens>().clone();
        let armed = self.arming.armed();
        let yes = |id: &'static str, label: SharedString, style, answer, cx: &mut Context<Self>| {
            answer_button(id, label, style, answer, &theme, cx).when(!armed, |b| {
                // A click that comes too early must not leave the focus here either: the next
                // Enter, meant for something else, would say yes.
                b.opacity(0.5).on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                })
            })
        };
        let buttons = div()
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .justify_end()
            .gap(px(8.))
            .child(answer_button(
                "question-refuse",
                self.wording.refuse.clone(),
                ButtonVariant::Outline,
                PromptAnswer::Refuse,
                &theme,
                cx,
            ))
            .children(self.wording.always.clone().map(|label| {
                yes("question-always", label, ButtonVariant::Outline, PromptAnswer::AlwaysAllow, cx)
            }))
            .child(yes(
                "question-approve",
                self.wording.approve.clone(),
                self.wording.approve_style,
                PromptAnswer::Allow,
                cx,
            ));

        let text = div()
            .id("question-text")
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(13. * theme.scale))
            .child(SharedString::from(self.wording.body.clone()))
            .children(self.wording.list.iter().map(|line| {
                div()
                    .flex()
                    .flex_row_dir(theme.dir)
                    .gap(px(8.))
                    .child("\u{2022}")
                    .child(div().flex_1().min_w_0().child(SharedString::from(line.clone())))
            }))
            .children(self.wording.notes.iter().map(|note| {
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(note.clone())
            }))
            .when(self.fills_window, |text| text.flex_1().min_h_0().overflow_y_scroll());

        div()
            .w_full()
            .when(self.fills_window, |view| view.h_full())
            .flex()
            .flex_col()
            .gap(px(14.))
            .text_color(theme.foreground)
            .child(
                div()
                    .flex()
                    .flex_row_dir(theme.dir)
                    .items_center()
                    .gap(px(10.))
                    .child(icon("shield-check", 20., theme.primary))
                    .child(
                        div()
                            .id("dialog-heading")
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(self.wording.title.clone())
                            .font_family(theme.font_title.clone())
                            .text_size(px(16. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.wording.title.clone()),
                    ),
            )
            .child(text)
            .child(buttons)
    }
}

fn answer_button(
    id: &'static str,
    label: SharedString,
    style: ButtonVariant,
    answer: PromptAnswer,
    theme: &ThemeTokens,
    cx: &mut Context<QuestionView>,
) -> Stateful<gpui::Div> {
    button(id, label, None, style, 30., theme)
        .debug_selector(move || id.to_owned())
        .on_click(cx.listener(move |this, _, _, cx| this.answer(answer, cx)))
}

/// The app's dialog for `prompt`; `slot` keeps it while it is open.
pub(crate) fn show(
    slot: &mut Option<(String, Entity<QuestionView>)>,
    state: &Entity<AppState>,
    prompt: &PendingPrompt,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let open = slot.take().filter(|(id, _)| id == prompt.id());
    let (id, view) = open.unwrap_or_else(|| {
        let id = prompt.id().to_owned();
        let state = state.clone();
        let answer_id = id.clone();
        let view = cx.new(|_| {
            QuestionView::new(prompt, false, move |answer, cx| {
                state.update(cx, |st, cx| st.answer_question(&answer_id, answer, cx));
            })
        });
        (id, view)
    });
    slot.insert((id, view)).1.clone().into_any_element()
}

#[cfg(test)]
mod tests {
    use zn_engine_ctl::{PendingClientPairing, PendingLibraryChange};

    use super::*;

    fn change(program: &str, origin: Option<&str>, changes: &[&str]) -> Wording {
        wording(&PendingPrompt::LibraryChange(PendingLibraryChange {
            id: "prompt-1".to_owned(),
            program: program.to_owned(),
            origin: origin.map(str::to_owned),
            changes: changes.iter().map(|change| (*change).to_owned()).collect(),
        }))
    }

    #[test]
    fn a_name_is_shown_as_what_the_program_says_and_not_as_who_it_is() {
        let key = change("Notes Tool", None, &[]);
        assert_eq!(
            key.body,
            "A program that calls itself \u{201c}Notes Tool\u{201d} wants to change your Zinc library."
        );
        assert_eq!(key.always.as_deref(), Some("Always Allow"));
        assert!(change("", None, &[]).body.starts_with("A program on this computer wants"));
        let extension = change("Saver", Some("chrome-extension://abc"), &[]).body;
        assert!(extension.contains("says that it is the browser extension chrome-extension://abc"));

        let pairing = wording(&PendingPrompt::ClientPairing(PendingClientPairing {
            id: "prompt-1".to_owned(),
            client_name: "Notes Tool".to_owned(),
            origin: None,
        }));
        assert!(pairing.body.starts_with("A program that calls itself"));
        assert_eq!(pairing.always, None);
    }

    #[test]
    fn a_question_about_named_changes_lists_them_and_offers_no_lasting_yes() {
        let one = change("curl/8", None, &["make new citation keys for 3 papers"]);
        assert!(one.body.ends_with("wants to make new citation keys for 3 papers."));
        assert!(one.list.is_empty() && one.always.is_none());
        let two = change("curl/8", None, &["do this", "do that"]);
        assert!(two.body.ends_with("wants to:"));
        assert_eq!(two.list, ["do this", "do that"]);
    }

    #[test]
    fn rtl_isolates_untrusted_program_names_and_origins_without_translating_them() {
        let prev = zn_i18n::active_locale();
        zn_i18n::set_locale_preference(Some("ar"));
        let res = change("Notes Tool", Some("chrome-extension://abc"), &[]);
        zn_i18n::set_locale_preference(Some(prev.as_ref()));

        // Untrusted program name and extension origin stay verbatim and are bidi-isolated.
        assert!(
            res.body.contains("\u{2068}Notes Tool\u{2069}"),
            "program name must be FSI/PDI isolated in Arabic: {:?}",
            res.body
        );
        assert!(
            res.body.contains("\u{2066}chrome-extension://abc\u{2069}"),
            "extension origin must be LRI/PDI isolated in Arabic: {:?}",
            res.body
        );
    }
}
