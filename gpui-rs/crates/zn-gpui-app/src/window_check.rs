//! When the main window looks for what others left for it: requests of the browser and of Word,
//! commands of the tray, the global shortcut, and results of background work.
//!
//! Whoever leaves something raises a [`WakeSignal`], so the window sees it at once. Between
//! that, the window keeps looking, often while something is going on and rarely otherwise.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use zn_base::wake_signal::WakeSignal;

use crate::stall_monitor;

/// Between two checks while the app starts or a dialog for Word is open. Checks are never closer.
const SOON: Duration = Duration::from_millis(50);
/// Between two checks while something is going on.
const OFTEN: Duration = Duration::from_millis(400);
/// Between two checks when nothing is. A result that did not raise the signal waits this long.
const RARELY: Duration = Duration::from_secs(5);
/// The app counts as in use for this long after it changed.
const IN_USE: Duration = Duration::from_secs(5);

/// How soon the window has to look again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Soon,
    Often,
    /// Rarely, unless the app is in use.
    WhenUsed,
}

pub(crate) struct WindowCheck {
    news: Arc<WakeSignal>,
    executor: BackgroundExecutor,
    last_use: Mutex<Instant>,
    /// Nobody uses the app and no work is under way: checking rarely.
    resting: AtomicBool,
}

impl WindowCheck {
    pub(crate) fn new(news: Arc<WakeSignal>, cx: &App) -> Arc<Self> {
        let executor = cx.background_executor().clone();
        Arc::new(Self {
            news,
            last_use: Mutex::new(executor.now()),
            executor,
            resting: AtomicBool::new(false),
        })
    }

    /// The app changed or was scrolled: it is in use, so check often for a while.
    pub(crate) fn used(&self) {
        *self.last_use.lock().unwrap_or_else(PoisonError::into_inner) = self.executor.now();
        if self.resting.swap(false, Ordering::SeqCst) {
            stall_monitor::set_resting(false);
            self.news.raise();
        }
    }

    fn last_use(&self) -> Instant {
        *self.last_use.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `check` for as long as the returned task is kept.
    pub(crate) fn run(
        self: Arc<Self>,
        mut check: impl FnMut(&mut App) -> Next + 'static,
        cx: &App,
    ) -> Task<()> {
        cx.spawn(async move |cx: &mut AsyncApp| {
            let (mut next, mut seen) = (Next::Soon, self.news.seen());
            loop {
                self.wait(next, seen).await;
                let next_seen = self.news.seen();
                if next_seen != seen {
                    // News woke a resting window: watch before `check` runs.
                    // The regular 5 s check leaves `resting` alone so idle stays quiet.
                    self.resting.store(false, Ordering::SeqCst);
                    stall_monitor::set_resting(false);
                }
                seen = next_seen;
                next = cx.update(&mut check);
            }
        })
    }

    async fn wait(&self, next: Next, seen: u64) {
        let start = self.executor.now();
        let delay = match next {
            Next::Soon => SOON,
            Next::Often => OFTEN,
            Next::WhenUsed if start.duration_since(self.last_use()) < IN_USE => OFTEN,
            Next::WhenUsed => RARELY,
        };
        let resting = delay > OFTEN;
        self.resting.store(resting, Ordering::SeqCst);
        stall_monitor::set_resting(resting);
        let mut timer = self.executor.timer(delay);
        poll_fn(|cx| match Pin::new(&mut timer).poll(cx) {
            Poll::Ready(()) => Poll::Ready(()),
            Poll::Pending => self.news.poll_since(seen, cx),
        })
        .await;
        let waited = self.executor.now().duration_since(start);
        self.executor.timer(SOON.saturating_sub(waited)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;

    struct Checked {
        check: Arc<WindowCheck>,
        news: Arc<WakeSignal>,
        times: Rc<Cell<usize>>,
        next: Rc<Cell<Next>>,
        _task: Task<()>,
    }

    impl Checked {
        fn start(cx: &mut TestAppContext) -> Self {
            let news = Arc::new(WakeSignal::default());
            let (times, next) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(Next::WhenUsed)));
            let (check, task) = cx.update(|cx| {
                let check = WindowCheck::new(Arc::clone(&news), cx);
                let (times, next) = (Rc::clone(&times), Rc::clone(&next));
                let run = move |_: &mut App| {
                    times.set(times.get() + 1);
                    next.get()
                };
                (Arc::clone(&check), Arc::clone(&check).run(run, cx))
            });
            Self { check, news, times, next, _task: task }
        }

        /// How many checks run in `time`.
        fn within(&self, time: Duration, cx: &mut TestAppContext) -> usize {
            self.times.set(0);
            let step = Duration::from_millis(10);
            for _ in 0..time.as_millis() / step.as_millis() {
                cx.executor().advance_clock(step);
                cx.run_until_parked();
            }
            self.times.get()
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[gpui::test]
    fn an_app_nobody_uses_checks_rarely(cx: &mut TestAppContext) {
        let app = Checked::start(cx);
        let first = app.within(Duration::from_secs(5), cx);
        assert!((10..=14).contains(&first), "often after the start: {first}");
        let idle = app.within(MINUTE, cx);
        assert!((11..=13).contains(&idle), "every 5 seconds: {idle}");

        app.next.set(Next::Often);
        app.within(RARELY, cx);
        let working = app.within(MINUTE, cx);
        assert!((140..=150).contains(&working), "every 400 ms: {working}");
    }

    #[gpui::test]
    fn news_and_use_end_the_rest_at_once(cx: &mut TestAppContext) {
        let app = Checked::start(cx);
        app.within(MINUTE, cx);
        app.within(RARELY / 2, cx);
        app.times.set(0);
        app.news.raise();
        cx.run_until_parked();
        assert_eq!(app.times.get(), 1, "a request is seen without a wait");

        app.within(RARELY / 2, cx);
        app.times.set(0);
        app.check.used();
        cx.run_until_parked();
        assert_eq!(app.times.get(), 1);
        let used = app.within(IN_USE, cx);
        assert!((11..=13).contains(&used), "often while in use: {used}");
        let idle = app.within(MINUTE, cx);
        assert!((11..=13).contains(&idle), "and rarely again: {idle}");
    }

    #[gpui::test]
    fn only_use_ends_the_rest_of_the_stall_monitor(cx: &mut TestAppContext) {
        let app = Checked::start(cx);
        let resting = || app.check.resting.load(Ordering::SeqCst);
        app.within(IN_USE / 2, cx);
        assert!(!resting(), "the start counts as use");
        app.within(MINUTE, cx);
        for _ in 0..70 {
            app.within(Duration::from_millis(100), cx);
            assert!(resting(), "a check now and then is no use");
        }
        app.check.used();
        assert!(!resting(), "at once, so that the first stall is seen");
        app.within(IN_USE / 2, cx);
        assert!(!resting());
        app.next.set(Next::Often);
        app.within(MINUTE, cx);
        assert!(!resting(), "work is under way");
    }

    #[gpui::test]
    fn news_ends_the_rest_before_check_runs(cx: &mut TestAppContext) {
        let news = Arc::new(WakeSignal::default());
        let times = Rc::new(Cell::new(0));
        let resting_in_check = Rc::new(Cell::new(true));
        let holder: Rc<std::cell::RefCell<Option<Arc<WindowCheck>>>> = Rc::default();
        let (check, _task) = cx.update(|cx| {
            let check = WindowCheck::new(Arc::clone(&news), cx);
            *holder.borrow_mut() = Some(Arc::clone(&check));
            let (times, resting_in_check, holder) = (
                Rc::clone(&times),
                Rc::clone(&resting_in_check),
                Rc::clone(&holder),
            );
            let task = Arc::clone(&check).run(
                move |_| {
                    times.set(times.get() + 1);
                    if let Some(c) = holder.borrow().as_ref() {
                        resting_in_check.set(c.resting.load(Ordering::SeqCst));
                    }
                    Next::WhenUsed
                },
                cx,
            );
            (check, task)
        });
        let step = Duration::from_millis(10);
        let advance = |time: Duration, cx: &mut TestAppContext| {
            for _ in 0..time.as_millis() / step.as_millis() {
                cx.executor().advance_clock(step);
                cx.run_until_parked();
            }
        };
        advance(MINUTE, cx);
        assert!(check.resting.load(Ordering::SeqCst));

        // A regular 5 s check leaves the monitor resting.
        times.set(0);
        resting_in_check.set(false);
        for _ in 0..1000 {
            if times.get() > 0 {
                break;
            }
            cx.executor().advance_clock(step);
            cx.run_until_parked();
        }
        assert!(times.get() > 0, "regular check should run");
        assert!(resting_in_check.get(), "an idle check does not wake the monitor");
        assert!(check.resting.load(Ordering::SeqCst));

        // News wakes the monitor before check() runs, then rests again afterwards.
        times.set(0);
        resting_in_check.set(true);
        news.raise();
        // Two checks are never closer than this.
        advance(SOON, cx);
        assert_eq!(times.get(), 1);
        assert!(!resting_in_check.get(), "news wakes the monitor before check runs");
        assert!(
            check.resting.load(Ordering::SeqCst),
            "and rests again when check returns WhenUsed"
        );
    }

    #[gpui::test]
    fn input_from_any_window_ends_the_rest(cx: &mut TestAppContext) {
        let app = Checked::start(cx);
        let resting = || app.check.resting.load(Ordering::SeqCst);
        let second = cx.add_window(|_, _| gpui::EmptyView);
        let _sub = cx.update(|cx| {
            let check = Arc::clone(&app.check);
            cx.observe_input(move || check.used())
        });
        app.within(MINUTE, cx);
        assert!(resting());

        // Leaving the window does not count as use.
        cx.update(|cx| {
            let _ = second.update(cx, |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::MouseExited(gpui::MouseExitEvent::default()),
                    cx,
                )
            });
        });
        cx.run_until_parked();
        assert!(resting());

        // A click in another window wakes the monitor even without changing AppState.
        cx.update(|cx| {
            let _ = second.update(cx, |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::MouseDown(gpui::MouseDownEvent::default()),
                    cx,
                )
            });
        });
        cx.run_until_parked();
        assert!(!resting());

        // A native menu action also counts as use.
        app.within(MINUTE, cx);
        assert!(resting());
        cx.update(|cx| cx.dispatch_action(&gpui::NoAction));
        cx.run_until_parked();
        assert!(!resting());
    }

    #[gpui::test]
    fn a_flood_of_requests_does_not_keep_the_window_busy(cx: &mut TestAppContext) {
        let app = Checked::start(cx);
        app.within(MINUTE, cx);
        app.times.set(0);
        for _ in 0..1000 {
            app.news.raise();
            cx.executor().advance_clock(Duration::from_millis(1));
            cx.run_until_parked();
        }
        assert!((18..=22).contains(&app.times.get()), "{} in a second", app.times.get());
    }

    #[gpui::test]
    fn news_during_a_check_is_not_lost(cx: &mut TestAppContext) {
        let news = Arc::new(WakeSignal::default());
        let times = Rc::new(Cell::new(0));
        let _task = cx.update(|cx| {
            let check = WindowCheck::new(Arc::clone(&news), cx);
            *check.last_use.lock().unwrap() = check.executor.now() - IN_USE;
            let (news, times) = (Arc::clone(&news), Rc::clone(&times));
            check.run(
                move |_| {
                    times.set(times.get() + 1);
                    if times.get() == 1 {
                        news.raise();
                    }
                    Next::WhenUsed
                },
                cx,
            )
        });
        for _ in 0..2 {
            cx.executor().advance_clock(SOON);
            cx.run_until_parked();
        }
        assert_eq!(times.get(), 2);
    }
}
