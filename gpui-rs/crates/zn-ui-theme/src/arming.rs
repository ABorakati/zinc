//! Keeps a button that says yes to a question from taking a click or a key that was meant for
//! something else.
//!
//! Such a question can appear, or move, under the pointer while the person is typing or clicking
//! elsewhere. So its yes works only after it has been in front, in its place, for a moment in which
//! nobody typed. Saying no always works.

use std::time::Duration;

use gpui::{Context, Keystroke, Task, Window};

/// How long the question is in front, without typing, before a button says yes.
pub const ARM_AFTER: Duration = Duration::from_millis(800);

/// Whether the yes of one question works yet. The view that shows the question keeps it; `find`
/// is how the timer finds it there again.
#[derive(Default)]
pub struct Arming {
    armed: bool,
    /// Runs until the buttons work.
    timer: Option<Task<()>>,
}

impl Arming {
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// The question is gone, or another one took its place.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Something happened that a click may have been meant for: the wait starts again.
    pub fn restart<V: 'static>(&mut self, find: fn(&mut V) -> &mut Self, cx: &mut Context<V>) {
        self.wait(find, cx);
        cx.notify();
    }

    fn wait<V: 'static>(&mut self, find: fn(&mut V) -> &mut Self, cx: &mut Context<V>) {
        self.armed = false;
        self.timer = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(ARM_AFTER).await;
            let _ = view.update(cx, |view, cx| {
                let arming = find(view);
                arming.armed = true;
                arming.timer = None;
                cx.notify();
            });
        }));
    }

    /// For every time the question is drawn, which includes that its window comes to the front or
    /// leaves it. The click that brings it to the front is not an answer either.
    pub fn follow<V: 'static>(
        &mut self,
        find: fn(&mut V) -> &mut Self,
        window: &Window,
        cx: &mut Context<V>,
    ) {
        if !window.is_window_active() {
            self.reset();
        } else if !self.armed && self.timer.is_none() {
            self.wait(find, cx);
        }
    }

    /// Whether `key` is part of a text, and not a way to reach or press a button.
    pub fn is_text(key: &Keystroke) -> bool {
        let m = &key.modifiers;
        !(m.control || m.alt || m.platform)
            && !matches!(key.key.as_str(), "tab" | "enter" | "space" | "escape")
    }
}
