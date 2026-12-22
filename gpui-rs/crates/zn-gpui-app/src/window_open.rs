//! The one place Zinc opens a window.
//!
//! The window does not exist yet when [`open_window`] returns: it is opened by a task on the
//! foreground executor, and whatever needs the handle goes into the continuation. GPUI 2.3's
//! `App::open_window` works this way; with the GPUI in use now the task wraps its immediate call.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{App, Entity, Render, Task, Window, WindowHandle, WindowOptions};

/// One way to open a window. A later attempt is the fallback for an earlier one, as for a
/// Wayland compositor without layer surfaces.
pub struct Attempt<V> {
    options: WindowOptions,
    build: Box<dyn FnOnce(&mut Window, &mut App) -> Entity<V>>,
}

impl<V> Attempt<V> {
    pub fn new(
        options: WindowOptions,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> Self {
        Self {
            options,
            build: Box::new(build),
        }
    }
}

/// Opens a window with the first of `attempts` that works, then runs `then` with its handle, or
/// with the last attempt's error.
///
/// Dropping the task before it has run cancels the open, so keep it while the window is wanted
/// and drop it to close a window that is still opening. Neither happens once the app is shutting
/// down, and `then` does not run.
#[must_use = "dropping the task cancels the window; keep it or detach it"]
pub fn open_window<V: 'static + Render>(
    attempts: Vec<Attempt<V>>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<V>>, &mut App) + 'static,
) -> Task<()> {
    open_window_using(
        attempts,
        |attempt, cx| cx.open_window(attempt.options, attempt.build),
        cx,
        then,
    )
}

/// [`open_window`] with the platform call passed in, so tests can make a window kind fail.
fn open_window_using<V: 'static + Render>(
    attempts: Vec<Attempt<V>>,
    mut open: impl FnMut(Attempt<V>, &mut App) -> anyhow::Result<WindowHandle<V>> + 'static,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<V>>, &mut App) + 'static,
) -> Task<()> {
    let quitting = Rc::new(Cell::new(false));
    let on_quit = cx.on_app_quit({
        let quitting = Rc::clone(&quitting);
        move |_| {
            quitting.set(true);
            async {}
        }
    });
    cx.spawn(async move |cx| {
        let _on_quit = on_quit;
        // Read before touching the app, which stays borrowed while it shuts down.
        if quitting.get() {
            return;
        }
        cx.update(|cx| {
            let mut opened = Err(anyhow::anyhow!("no window kind to open"));
            for attempt in attempts {
                opened = open(attempt, cx);
                if opened.is_ok() {
                    break;
                }
            }
            then(opened, cx);
        });
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;

    use gpui::{AppContext as _, Context, IntoElement, TestAppContext, WindowKind, div};

    use super::*;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn attempt(kind: WindowKind) -> Attempt<Blank> {
        let options = WindowOptions {
            kind,
            ..Default::default()
        };
        Attempt::new(options, |_, cx| cx.new(|_| Blank))
    }

    type Opened = Rc<RefCell<Vec<anyhow::Result<WindowHandle<Blank>>>>>;

    #[gpui::test]
    fn a_failed_first_window_kind_falls_back_to_the_next_one(cx: &mut TestAppContext) {
        let tried = Rc::new(RefCell::new(Vec::new()));
        let opened = Opened::default();
        cx.update(|cx| {
            let tried = Rc::clone(&tried);
            let opened = Rc::clone(&opened);
            open_window_using(
                vec![attempt(WindowKind::PopUp), attempt(WindowKind::Floating)],
                move |attempt, cx| {
                    let kind = attempt.options.kind.clone();
                    tried.borrow_mut().push(format!("{kind:?}"));
                    anyhow::ensure!(kind != WindowKind::PopUp, "no layer surfaces");
                    cx.open_window(attempt.options, attempt.build)
                },
                cx,
                move |window, _| opened.borrow_mut().push(window),
            )
            .detach();
            assert!(cx.windows().is_empty(), "the window does not exist yet");
        });
        cx.run_until_parked();

        assert_eq!(*tried.borrow(), ["PopUp", "Floating"]);
        assert!(matches!(opened.borrow().as_slice(), [Ok(_)]));
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    #[gpui::test]
    fn the_last_error_is_reported_when_no_window_kind_works(cx: &mut TestAppContext) {
        let opened = Opened::default();
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_window_using(
                vec![attempt(WindowKind::PopUp), attempt(WindowKind::Floating)],
                |attempt, _| Err(anyhow::anyhow!("{:?} failed", attempt.options.kind)),
                cx,
                move |window, _| opened.borrow_mut().push(window),
            )
            .detach();
        });
        cx.run_until_parked();

        let opened = opened.borrow();
        let [Err(err)] = opened.as_slice() else {
            panic!("one failure");
        };
        assert_eq!(err.to_string(), "Floating failed");
    }

    #[gpui::test]
    fn quitting_while_a_window_opens_opens_none(cx: &mut TestAppContext) {
        let opened = Opened::default();
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_window(vec![attempt(WindowKind::Normal)], cx, move |window, _| {
                opened.borrow_mut().push(window)
            })
            .detach();
            cx.shutdown();
        });
        cx.run_until_parked();

        assert!(opened.borrow().is_empty());
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }

    #[gpui::test]
    fn dropping_the_task_cancels_the_window(cx: &mut TestAppContext) {
        let opened = Opened::default();
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            drop(open_window(
                vec![attempt(WindowKind::Normal)],
                cx,
                move |window, _| opened.borrow_mut().push(window),
            ));
        });
        cx.run_until_parked();

        assert!(opened.borrow().is_empty());
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }
}
