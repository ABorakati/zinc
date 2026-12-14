//! Keeps hover cards from interrupting scrolling.
//!
//! Scrolling suppresses new hover cards until a short cooldown passes, and a card only opens
//! after the cursor has rested on its target for a short dwell. Both timers are GPUI executor
//! timers, so the guard only stores monotonic generation counters: a timer wakes up, compares
//! its generation with the current one, and does nothing when a newer event superseded it.
//! (No `Instant`: GPUI's test clock does not advance it, and the crate also builds for wasm.)

use std::time::Duration;

/// How long hover popups stay suppressed after the most recent scroll event.
pub(super) const SCROLL_COOLDOWN: Duration = Duration::from_millis(300);

/// How long the cursor must stay on a citation/figure/link before opening a hover card.
pub(super) const HOVER_DWELL: Duration = Duration::from_millis(180);

#[derive(Debug, Default)]
pub(super) struct HoverScrollGuard {
    scroll_suppressed: bool,
    scroll_suppress_gen: u64,
    hover_dwell_gen: u64,
    pending_hover_key: Option<String>,
}

impl HoverScrollGuard {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Record a scroll event: suppress hover cards, cancel any pending dwell, and return the
    /// generation the matching cooldown timer must pass to [`Self::finish_scroll`].
    pub(super) fn begin_scroll(&mut self) -> u64 {
        self.scroll_suppressed = true;
        self.scroll_suppress_gen = self.scroll_suppress_gen.wrapping_add(1);
        self.hover_dwell_gen = self.hover_dwell_gen.wrapping_add(1);
        self.pending_hover_key = None;
        self.scroll_suppress_gen
    }

    /// End the cooldown started by `begin_scroll`. Returns `true` if the cooldown cleared, or
    /// `false` when a newer scroll event superseded `generation`.
    pub(super) fn finish_scroll(&mut self, generation: u64) -> bool {
        if self.scroll_suppress_gen == generation {
            self.scroll_suppressed = false;
            true
        } else {
            false
        }
    }

    pub(super) fn current_scroll_gen(&self) -> u64 {
        self.scroll_suppress_gen
    }

    pub(super) fn is_scroll_suppressed(&self) -> bool {
        self.scroll_suppressed
    }

    /// Start a hover dwell for `key`. Returns the generation the dwell timer must pass to
    /// [`Self::should_commit_hover`], or `None` while scrolling.
    pub(super) fn begin_hover(&mut self, key: String) -> Option<u64> {
        if self.scroll_suppressed {
            return None;
        }
        self.hover_dwell_gen = self.hover_dwell_gen.wrapping_add(1);
        self.pending_hover_key = Some(key);
        Some(self.hover_dwell_gen)
    }

    pub(super) fn cancel_hover(&mut self) {
        self.hover_dwell_gen = self.hover_dwell_gen.wrapping_add(1);
        self.pending_hover_key = None;
    }

    pub(super) fn should_commit_hover(&self, generation: u64) -> bool {
        !self.scroll_suppressed && self.hover_dwell_gen == generation
    }

    pub(super) fn pending_key(&self) -> Option<&str> {
        self.pending_hover_key.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_suppresses_hover_and_cancels_pending_dwell() {
        let mut guard = HoverScrollGuard::new();
        let dwell = guard
            .begin_hover("cite:0:0".into())
            .expect("idle guard starts a dwell");
        assert_eq!(guard.pending_key(), Some("cite:0:0"));
        assert!(guard.should_commit_hover(dwell));

        let scroll = guard.begin_scroll();
        assert!(guard.is_scroll_suppressed());
        assert_eq!(guard.pending_key(), None);
        assert!(!guard.should_commit_hover(dwell));
        assert!(guard.begin_hover("cite:0:1".into()).is_none());

        guard.finish_scroll(scroll);
        assert!(!guard.is_scroll_suppressed());
        assert!(guard.begin_hover("cite:0:1".into()).is_some());
    }

    #[test]
    fn older_cooldown_does_not_clear_newer_scroll() {
        let mut guard = HoverScrollGuard::new();
        let first = guard.begin_scroll();
        let second = guard.begin_scroll();
        assert_ne!(first, second);

        guard.finish_scroll(first);
        assert!(guard.is_scroll_suppressed());
        assert!(guard.begin_hover("k".into()).is_none());

        guard.finish_scroll(second);
        assert!(!guard.is_scroll_suppressed());
    }

    #[test]
    fn dwell_cancels_on_leave_and_commits_only_for_current_generation() {
        let mut guard = HoverScrollGuard::new();
        let left = guard.begin_hover("a".into()).expect("dwell starts");
        guard.cancel_hover();
        assert_eq!(guard.pending_key(), None);
        assert!(!guard.should_commit_hover(left));

        let stale = guard.begin_hover("a".into()).expect("dwell starts");
        let current = guard.begin_hover("b".into()).expect("dwell restarts");
        assert_eq!(guard.pending_key(), Some("b"));
        assert!(!guard.should_commit_hover(stale));
        assert!(guard.should_commit_hover(current));
    }

    #[test]
    fn hover_commits_after_scroll_cooldown_expires() {
        let mut guard = HoverScrollGuard::new();
        let scroll = guard.begin_scroll();
        guard.finish_scroll(scroll);
        let dwell = guard.begin_hover("a".into()).expect("cooldown is over");
        assert!(guard.should_commit_hover(dwell));
    }

    #[test]
    fn scroll_during_dwell_blocks_commit_even_after_cooldown() {
        let mut guard = HoverScrollGuard::new();
        let dwell = guard.begin_hover("a".into()).expect("dwell starts");
        let scroll = guard.begin_scroll();
        guard.finish_scroll(scroll);
        assert!(!guard.should_commit_hover(dwell));
    }
}
