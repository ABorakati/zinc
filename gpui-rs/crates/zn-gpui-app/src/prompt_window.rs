//! The headless engine's question window: may a program use the library, may a file that can run
//! code be opened. The desktop app asks the same questions inside its own window.
//!
//! The window can appear while the person is typing somewhere else, so no key approves by
//! default and the approving button does nothing for the first moment.

use std::time::Duration;

use gpui::{
    App, Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, Render, SharedString, Task,
    TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowHandle, WindowKind,
    WindowOptions, div, prelude::*, px, size,
};
use zn_engine_ctl::PendingPrompt;
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, icon};

use crate::window_open::{self, Attempt};

const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 230.0;
/// The approving button works only after the window has been visible this long.
const ARM_AFTER: Duration = Duration::from_millis(800);

type OnAnswer = Box<dyn FnOnce(bool, &mut App)>;

struct Wording {
    title: &'static str,
    body: String,
    refuse: &'static str,
    approve: &'static str,
}

fn wording(prompt: &PendingPrompt) -> Wording {
    match prompt {
        PendingPrompt::ClientPairing(pairing) => {
            let name = pairing.client_name.trim();
            let who = match pairing.origin.as_deref().map(str::trim) {
                Some(origin) if !origin.is_empty() => format!("\u{201c}{name}\u{201d} ({origin})"),
                _ => format!(
                    "A program on this computer that calls itself \u{201c}{name}\u{201d}"
                ),
            };
            Wording {
                title: "Allow access to Zinc?",
                body: format!(
                    "{who} is asking for access to your Zinc library and local tools. Only allow \
                     this if you started it yourself just now."
                ),
                refuse: "Don't allow",
                approve: "Allow access",
            }
        }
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
            }
        }
    }
}

pub struct PromptView {
    wording: Wording,
    focus: FocusHandle,
    armed: bool,
    on_answer: Option<OnAnswer>,
}

impl PromptView {
    pub fn new(
        prompt: &PendingPrompt,
        on_answer: impl FnOnce(bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ARM_AFTER).await;
            let _ = this.update(cx, |view, cx| {
                view.armed = true;
                cx.notify();
            });
        })
        .detach();
        Self {
            wording: wording(prompt),
            focus: cx.focus_handle(),
            armed: false,
            on_answer: Some(Box::new(on_answer)),
        }
    }

    fn answer(&mut self, approved: bool, cx: &mut App) {
        if approved && !self.armed {
            return;
        }
        if let Some(on_answer) = self.on_answer.take() {
            on_answer(approved, cx);
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "escape" => self.answer(false, cx),
            "tab" if ev.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for PromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let approve = button(
            "prompt-approve",
            self.wording.approve,
            None,
            ButtonVariant::Danger,
            30.,
            &theme,
        )
        .debug_selector(|| "prompt-approve".to_owned())
        .when(!self.armed, |b| b.opacity(0.5))
        .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx)));
        let refuse = button(
            "prompt-refuse",
            self.wording.refuse,
            None,
            ButtonVariant::Outline,
            30.,
            &theme,
        )
        .debug_selector(|| "prompt-refuse".to_owned())
        .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx)));

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(14.))
            .p(px(22.))
            .bg(theme.canvas)
            .text_color(theme.foreground)
            .font_family(theme.font_sans.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(icon("shield-check", 20., theme.primary))
                    .child(
                        div()
                            .font_family(theme.font_title.clone())
                            .text_size(px(16. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.wording.title),
                    ),
            )
            .child(
                div()
                    .id("prompt-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .text_size(px(13. * theme.scale))
                    .child(SharedString::from(self.wording.body.clone())),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(refuse)
                    .child(approve),
            )
    }
}

/// Opens the window. `on_answer` runs once: with `true` only for a press of the approving button,
/// with `false` also when the window is closed. `then` gets the window, or why there is none.
pub fn open_prompt_window(
    prompt: &PendingPrompt,
    on_answer: impl FnOnce(bool, &mut App) + 'static,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<PromptView>>, &mut App) + 'static,
) -> Task<()> {
    let title = wording(prompt).title;
    let bounds = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
    let prompt = prompt.clone();
    let attempt = Attempt::new(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_min_size: Some(size(px(400.0), px(200.0))),
            window_decorations: Some(WindowDecorations::Server),
            kind: WindowKind::Normal,
            is_minimizable: false,
            focus: true,
            show: true,
            ..Default::default()
        },
        move |_window, cx| cx.new(|cx| PromptView::new(&prompt, on_answer, cx)),
    );
    window_open::open_window(vec![attempt], cx, move |opened, cx| {
        let opened = opened.and_then(|handle| wire_prompt_window(handle, title, cx));
        then(opened, cx);
    })
}

/// Focus, and closing as a refusal, of a question window that has just opened.
fn wire_prompt_window(
    handle: WindowHandle<PromptView>,
    title: &str,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<PromptView>> {
    handle.update(cx, |view, window, cx| {
        window.focus(&view.focus, cx);
        window.activate_window();
        cx.activate(true);
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            let _ = view.update(cx, |view, cx| view.answer(false, cx));
            true
        });
    })?;
    crate::win_native::force_show_and_lift_title(title, false);
    crate::win_native::apply_window_icon();
    crate::sync_native_window_theme(cx.global::<ThemeTokens>());
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use zn_engine_ctl::PendingClientPairing;

    use super::*;

    fn pairing(origin: Option<&str>) -> PendingPrompt {
        PendingPrompt::ClientPairing(PendingClientPairing {
            id: "prompt-1".to_owned(),
            client_name: "Notes Tool".to_owned(),
            origin: origin.map(str::to_owned),
        })
    }

    fn open(cx: &mut TestAppContext) -> (Rc<RefCell<Vec<bool>>>, VisualTestContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let answers = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&answers);
        let opened = Rc::new(RefCell::new(None));
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_prompt_window(
                &pairing(None),
                move |approved, _| log.borrow_mut().push(approved),
                cx,
                move |window, _| *opened.borrow_mut() = Some(window.expect("window")),
            )
            .detach();
        });
        cx.run_until_parked();
        let handle = opened.borrow_mut().take().expect("window opened");
        let vcx = VisualTestContext::from_window(handle.into(), cx);
        vcx.run_until_parked();
        (answers, vcx)
    }

    fn press(vcx: &mut VisualTestContext, button: &'static str) {
        let at = vcx.debug_bounds(button).expect("button").center();
        vcx.simulate_click(at, Modifiers::none());
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn typing_never_approves_and_neither_does_a_click_the_window_appeared_under(
        cx: &mut TestAppContext,
    ) {
        let (answers, mut vcx) = open(cx);
        press(&mut vcx, "prompt-approve");
        vcx.executor().advance_clock(ARM_AFTER);
        vcx.run_until_parked();
        for key in ["enter", "space", "y", "a"] {
            vcx.simulate_keystrokes(key);
        }
        assert!(answers.borrow().is_empty());

        press(&mut vcx, "prompt-approve");
        press(&mut vcx, "prompt-refuse");
        assert_eq!(*answers.borrow(), [true], "one answer, from the click");
    }

    #[gpui::test]
    fn escape_and_closing_the_window_refuse(cx: &mut TestAppContext) {
        let (answers, mut vcx) = open(cx);
        vcx.simulate_keystrokes("escape");
        assert_eq!(*answers.borrow(), [false]);

        let (answers, mut vcx) = open(cx);
        vcx.simulate_close();
        assert_eq!(*answers.borrow(), [false]);
    }

    #[test]
    fn a_program_without_an_origin_is_not_presented_as_what_it_claims_to_be() {
        let local = wording(&pairing(None)).body;
        assert!(local.starts_with("A program on this computer that calls itself"));
        let extension = wording(&pairing(Some("chrome-extension://abc"))).body;
        assert!(extension.contains("chrome-extension://abc"));
    }
}
