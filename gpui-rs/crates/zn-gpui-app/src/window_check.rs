//! When the main window looks for what others left for it: requests of the browser and of Word,
//! commands of the tray, the global shortcut, and results of background work.
//!
//! Whoever leaves something raises a [`WakeSignal`], so the window sees it at once. Between
//! that, the window keeps looking, often while something is going on and rarely otherwise.

use std::cell::Cell;
use std::future::poll_fn;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use zn_base::wake_signal::WakeSignal;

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
    last_use: Cell<Instant>,
    /// Waiting for longer than [`OFTEN`].
    resting: Cell<bool>,
}

impl WindowCheck {
    pub(crate) fn new(news: Arc<WakeSignal>, cx: &App) -> Rc<Self> {
        let executor = cx.background_executor().clone();
        Rc::new(Self {
            news,
            last_use: Cell::new(executor.now()),
            executor,
            resting: Cell::new(false),
        })
    }

    /// The app changed: it is in use, so check often for a while.
    pub(crate) fn used(&self) {
        self.last_use.set(self.executor.now());
        if self.resting.get() {
            self.news.raise();
        }
    }

    /// Runs `check` for as long as the returned task is kept.
    pub(crate) fn run(
        self: Rc<Self>,
        mut check: impl FnMut(&mut App) -> Next + 'static,
        cx: &App,
    ) -> Task<()> {
        cx.spawn(async move |cx: &mut AsyncApp| {
            let (mut next, mut seen) = (Next::Soon, self.news.seen());
            loop {
                self.wait(next, seen).await;
                seen = self.news.seen();
                next = cx.update(&mut check);
            }
        })
    }

    async fn wait(&self, next: Next, seen: u64) {
        let start = self.executor.now();
        let delay = match next {
            Next::Soon => SOON,
            Next::Often => OFTEN,
            Next::WhenUsed if start.duration_since(self.last_use.get()) < IN_USE => OFTEN,
            Next::WhenUsed => RARELY,
        };
        self.resting.set(delay > OFTEN);
        let mut timer = self.executor.timer(delay);
        poll_fn(|cx| match Pin::new(&mut timer).poll(cx) {
            Poll::Ready(()) => Poll::Ready(()),
            Poll::Pending => self.news.poll_since(seen, cx),
        })
        .await;
        self.resting.set(false);
        let waited = self.executor.now().duration_since(start);
        self.executor.timer(SOON.saturating_sub(waited)).await;
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    struct Checked {
        check: Rc<WindowCheck>,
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
                (Rc::clone(&check), Rc::clone(&check).run(run, cx))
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
            check.last_use.set(check.executor.now() - IN_USE);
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
