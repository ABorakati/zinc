//! A question that only the person may answer: may a program use or change the library, may a file
//! that can run code be opened. The app shows it as a dialog, the engine without a window in a
//! small window of its own (`zn-gpui-app/src/prompt_window.rs`).
//!
//! It can appear while the person is typing or clicking elsewhere. So nothing says yes by default,
//! and the buttons that say yes do nothing until the window has been in front for a moment in which
//! nobody typed.

use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Keystroke, MouseButton, Render, Role, SharedString, Stateful,
    Task, Window, div, prelude::*, px,
};
use zn_engine_ctl::{PendingPrompt, PromptAnswer};
use zn_ui_state::AppState;
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, icon};

use crate::OverlayHostView;

/// How long the window is in front, without typing, before a button says yes.
pub const ARM_AFTER: Duration = Duration::from_millis(800);

type OnAnswer = Box<dyn FnOnce(PromptAnswer, &mut App)>;

struct Wording {
    title: &'static str,
    body: String,
    list: Vec<String>,
    notes: &'static [&'static str],
    refuse: &'static str,
    approve: &'static str,
    approve_style: ButtonVariant,
    /// The button for a yes that lasts.
    always: Option<&'static str>,
}

/// Who asks, as far as it says so itself.
fn claimant(name: &str, origin: Option<&str>) -> String {
    let name = name.trim();
    let mut who = if name.is_empty() {
        "A program on this computer".to_owned()
    } else {
        format!("A program that calls itself \u{201c}{name}\u{201d}")
    };
    if let Some(origin) = origin.map(str::trim).filter(|origin| !origin.is_empty()) {
        who.push_str(" and says that it is the browser extension ");
        who.push_str(origin);
    }
    who
}

fn wording(prompt: &PendingPrompt) -> Wording {
    let base = Wording {
        title: "Allow access to Zinc?",
        body: String::new(),
        list: Vec::new(),
        notes: &[],
        refuse: "Don't allow",
        approve: "Allow access",
        approve_style: ButtonVariant::Danger,
        always: None,
    };
    match prompt {
        PendingPrompt::ClientPairing(pairing) => Wording {
            body: format!(
                "{} is asking for access to your Zinc library and local tools. Only allow this if \
                 you started it yourself just now.",
                claimant(&pairing.client_name, pairing.origin.as_deref())
            ),
            ..base
        },
        PendingPrompt::ProgramOpen(open) => {
            let title = match open.title.trim() {
                "" => open.attachment_key.as_str(),
                title => title,
            };
            Wording {
                title: "Open program or script?",
                body: format!(
                    "\u{201c}{title}\u{201d} ({}) can run code on your computer. Only open files \
                     you trust.",
                    open.path
                ),
                refuse: "Don't open",
                approve: "Open anyway",
                ..base
            }
        }
        PendingPrompt::AssistantCommand(command) => Wording {
            title: "Let the assistant change your library?",
            body: format!(
                "The assistant in AI Chat wants to use the zinc command: {}",
                command.title
            ),
            list: command
                .details
                .iter()
                .map(|(label, value)| format!("{label}: {value}"))
                .collect(),
            notes: &["Zinc asks again before the next change."],
            approve: "Allow",
            approve_style: ButtonVariant::Primary,
            ..base
        },
        PendingPrompt::LibraryChange(change) => {
            let who = claimant(&change.program, change.origin.as_deref());
            let (body, list) = match change.changes.as_slice() {
                [] => (format!("{who} wants to change your Zinc library."), Vec::new()),
                [only] => (format!("{who} wants to {only}."), Vec::new()),
                several => (format!("{who} wants to:"), several.to_vec()),
            };
            Wording {
                title: "Let a program change your library?",
                body,
                list,
                notes: if change.asks_for_key() {
                    &[
                        "Zinc cannot check the name. Only say yes if you started this program yourself.",
                        "Allow: one change, which can concern many papers.",
                        "Always Allow: every change, until you remove the program in Settings > \
                         Integrations.",
                    ]
                } else {
                    &[
                        "Zinc cannot check the name. Only say yes if you started this program yourself.",
                        "Zinc asks again before the next change.",
                    ]
                },
                refuse: "Deny",
                approve: "Allow",
                approve_style: ButtonVariant::Primary,
                always: change.asks_for_key().then_some("Always Allow"),
            }
        }
    }
}

/// The question in a few words, for the title of its window and for screen readers.
pub fn title(prompt: &PendingPrompt) -> &'static str {
    wording(prompt).title
}

pub struct QuestionView {
    wording: Wording,
    /// The text scrolls in the space there is, instead of the question growing with it.
    fills_window: bool,
    armed: bool,
    /// Runs until the buttons work.
    arming: Option<Task<()>>,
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
            armed: false,
            arming: None,
            on_answer: Some(Box::new(on_answer)),
        }
    }

    pub fn answer(&mut self, answer: PromptAnswer, cx: &mut App) {
        if answer != PromptAnswer::Refuse && !self.armed {
            return;
        }
        if let Some(on_answer) = self.on_answer.take() {
            on_answer(answer, cx);
        }
    }

    /// Tells the question about a key. `true` if the person is typing, which was meant for
    /// something else: the caller then takes the focus from the buttons.
    pub fn typed(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let m = &key.modifiers;
        if m.control || m.alt || m.platform {
            return false;
        }
        if matches!(key.key.as_str(), "tab" | "enter" | "space" | "escape") {
            return false;
        }
        self.arm_later(cx);
        cx.notify();
        true
    }

    fn arm_later(&mut self, cx: &mut Context<Self>) {
        self.armed = false;
        self.arming = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ARM_AFTER).await;
            let _ = this.update(cx, |view, cx| {
                view.armed = true;
                view.arming = None;
                cx.notify();
            });
        }));
    }
}

impl Render for QuestionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn again whenever the window comes to the front or leaves it. The click that brings it
        // to the front is not an answer either.
        if !window.is_window_active() {
            self.armed = false;
            self.arming = None;
        } else if !self.armed && self.arming.is_none() {
            self.arm_later(cx);
        }

        let theme = cx.global::<ThemeTokens>().clone();
        let armed = self.armed;
        let yes = |id: &'static str, label: &'static str, style, answer, cx: &mut Context<Self>| {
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
            .flex_wrap()
            .justify_end()
            .gap(px(8.))
            .child(answer_button(
                "question-refuse",
                self.wording.refuse,
                ButtonVariant::Outline,
                PromptAnswer::Refuse,
                &theme,
                cx,
            ))
            .children(self.wording.always.map(|label| {
                yes("question-always", label, ButtonVariant::Outline, PromptAnswer::AlwaysAllow, cx)
            }))
            .child(yes(
                "question-approve",
                self.wording.approve,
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
                    .gap(px(8.))
                    .child("\u{2022}")
                    .child(div().flex_1().min_w_0().child(SharedString::from(line.clone())))
            }))
            .children(self.wording.notes.iter().map(|note| {
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(*note)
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
                    .items_center()
                    .gap(px(10.))
                    .child(icon("shield-check", 20., theme.primary))
                    .child(
                        div()
                            .id("dialog-heading")
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(self.wording.title)
                            .font_family(theme.font_title.clone())
                            .text_size(px(16. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.wording.title),
                    ),
            )
            .child(text)
            .child(buttons)
    }
}

fn answer_button(
    id: &'static str,
    label: &'static str,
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
        assert_eq!(key.always, Some("Always Allow"));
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
}
