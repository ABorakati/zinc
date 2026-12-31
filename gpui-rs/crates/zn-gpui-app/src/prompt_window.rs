//! The headless engine's question window: may a program use or change the library, may a file that
//! can run code be opened. The desktop app asks the same questions in a dialog of its own window.

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Render, Task, TitlebarOptions, Window,
    WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions, div, prelude::*, px,
    size,
};
use zn_engine_ctl::{PendingPrompt, PromptAnswer};
use zn_ui_chrome::question::{self, QuestionView};
use zn_ui_theme::ThemeTokens;

use crate::window_open::{self, Attempt};

const WIDTH: f32 = 460.0;

fn height(prompt: &PendingPrompt) -> f32 {
    match prompt {
        PendingPrompt::LibraryChange(change) if change.changes.len() > 1 => 380.0,
        PendingPrompt::AssistantCommand(_) => 380.0,
        PendingPrompt::LibraryChange(_) => 290.0,
        PendingPrompt::ProgramOpen(_) | PendingPrompt::ClientPairing(_) => 230.0,
    }
}

pub struct PromptView {
    question: Entity<QuestionView>,
    focus: FocusHandle,
}

impl PromptView {
    pub fn new(
        prompt: &PendingPrompt,
        on_answer: impl FnOnce(PromptAnswer, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            question: cx.new(|_| QuestionView::new(prompt, true, on_answer)),
            focus: cx.focus_handle(),
        }
    }

    fn refuse(&mut self, cx: &mut App) {
        self.question.update(cx, |question, cx| question.answer(PromptAnswer::Refuse, cx));
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.question.update(cx, |question, cx| question.typed(&ev.keystroke, cx)) {
            window.focus(&self.focus, cx);
            cx.stop_propagation();
            return;
        }
        match ev.keystroke.key.as_str() {
            "escape" => self.refuse(cx),
            "tab" if ev.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for PromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .p(px(22.))
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .child(self.question.clone())
    }
}

/// Opens the window. `on_answer` runs once: with a yes only for a press of its button, and with
/// [`PromptAnswer::Refuse`] also when the window is closed. `then` gets the window, or why there is
/// none.
pub fn open_prompt_window(
    prompt: &PendingPrompt,
    on_answer: impl FnOnce(PromptAnswer, &mut App) + 'static,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<PromptView>>, &mut App) + 'static,
) -> Task<()> {
    let title = question::title(prompt);
    let title_for_wire = title.clone();
    let bounds = Bounds::centered(None, size(px(WIDTH), px(height(prompt))), cx);
    let prompt = prompt.clone();
    let attempt = Attempt::new(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title),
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
        let opened =
            opened.and_then(|handle| wire_prompt_window(handle, title_for_wire.as_ref(), cx));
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
            let _ = view.update(cx, |view, cx| view.refuse(cx));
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

    use gpui::{KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext};
    use zn_engine_ctl::PendingLibraryChange;
    use zn_ui_theme::ARM_AFTER;

    use super::*;

    fn open(cx: &mut TestAppContext) -> (Rc<RefCell<Vec<PromptAnswer>>>, VisualTestContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let answers = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&answers);
        let opened = Rc::new(RefCell::new(None));
        let prompt = PendingPrompt::LibraryChange(PendingLibraryChange {
            id: "prompt-1".to_owned(),
            program: "Notes Tool".to_owned(),
            origin: None,
            changes: Vec::new(),
        });
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_prompt_window(
                &prompt,
                move |answer, _| log.borrow_mut().push(answer),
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

    /// Presses and releases each key: a button takes Enter and Space when they are released.
    fn type_keys(vcx: &mut VisualTestContext, keys: &'static str) {
        for key in keys.split(' ') {
            let keystroke = Keystroke::parse(key).unwrap();
            vcx.simulate_keystrokes(key);
            vcx.simulate_event(KeyUpEvent { keystroke });
            vcx.run_until_parked();
        }
    }

    fn wait(vcx: &mut VisualTestContext) {
        vcx.executor().advance_clock(ARM_AFTER);
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn typing_never_approves_and_neither_does_a_click_the_window_appeared_under(
        cx: &mut TestAppContext,
    ) {
        let (answers, mut vcx) = open(cx);
        press(&mut vcx, "question-approve");
        press(&mut vcx, "question-always");
        wait(&mut vcx);
        type_keys(&mut vcx, "enter space y a");
        // Text with tabs in it: the focus reaches the buttons, and the next letter takes it back.
        type_keys(&mut vcx, "a tab tab b space c tab tab tab enter d enter e space");
        assert!(answers.borrow().is_empty());

        press(&mut vcx, "question-approve");
        assert!(answers.borrow().is_empty(), "somebody typed a moment ago");
        wait(&mut vcx);
        press(&mut vcx, "question-approve");
        press(&mut vcx, "question-refuse");
        assert_eq!(*answers.borrow(), [PromptAnswer::Allow], "one answer, from the click");
    }

    #[gpui::test]
    fn the_click_that_brings_the_window_to_the_front_does_not_approve(cx: &mut TestAppContext) {
        let (answers, mut vcx) = open(cx);
        wait(&mut vcx);
        vcx.deactivate_window();
        vcx.run_until_parked();
        press(&mut vcx, "question-always");
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        press(&mut vcx, "question-always");
        assert!(answers.borrow().is_empty());
        wait(&mut vcx);
        press(&mut vcx, "question-always");
        assert_eq!(*answers.borrow(), [PromptAnswer::AlwaysAllow]);
    }

    #[gpui::test]
    fn the_keyboard_can_answer_on_purpose(cx: &mut TestAppContext) {
        let (answers, mut vcx) = open(cx);
        wait(&mut vcx);
        type_keys(&mut vcx, "tab tab tab enter");
        assert_eq!(*answers.borrow(), [PromptAnswer::Allow]);
    }

    #[gpui::test]
    fn escape_and_closing_the_window_refuse(cx: &mut TestAppContext) {
        let (answers, mut vcx) = open(cx);
        vcx.simulate_keystrokes("escape");
        assert_eq!(*answers.borrow(), [PromptAnswer::Refuse]);

        let (answers, mut vcx) = open(cx);
        vcx.simulate_close();
        assert_eq!(*answers.borrow(), [PromptAnswer::Refuse]);
    }
}
