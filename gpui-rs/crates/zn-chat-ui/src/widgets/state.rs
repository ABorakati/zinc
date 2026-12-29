//! Bounded persistent state for interactive widgets.
//!
//! Stored as a GPUI `Global` keyed by widget `SharedString` id so sort order, fold state,
//! chart/table toggle, and picked answers survive scrolling out of view and streamed chunks.

use std::collections::HashMap;

use gpui::{App, Global, SharedString, Window};

/// Maximum number of widgets remembered at once; older entries are evicted LRU.
pub(crate) const MAX_STATE_ENTRIES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WidgetState {
    pub sort: Option<(usize, SortDir)>,
    pub expanded: bool,
    pub show_table: bool,
    pub picked: Vec<usize>,
    pub applied_reply: bool,
}

#[derive(Debug)]
pub(crate) struct WidgetStateStore {
    entries: HashMap<SharedString, (u64, WidgetState)>,
    clock: u64,
    limit: usize,
}

impl Default for WidgetStateStore {
    fn default() -> Self {
        Self::with_limit(MAX_STATE_ENTRIES)
    }
}

impl Global for WidgetStateStore {}

impl WidgetStateStore {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            limit: limit.max(1),
        }
    }

    pub(crate) fn get(&self, id: &SharedString) -> WidgetState {
        self.entries
            .get(id)
            .map(|(_, st)| st.clone())
            .unwrap_or_default()
    }

    pub(crate) fn mutate(&mut self, id: SharedString, f: impl FnOnce(&mut WidgetState)) {
        self.clock = self.clock.saturating_add(1);
        let stamp = self.clock;
        if let Some((ts, st)) = self.entries.get_mut(&id) {
            *ts = stamp;
            f(st);
            return;
        }
        if self.entries.len() >= self.limit
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        let mut st = WidgetState::default();
        f(&mut st);
        self.entries.insert(id, (stamp, st));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

pub(crate) fn read_state(id: &SharedString, cx: &App) -> WidgetState {
    cx.try_global::<WidgetStateStore>()
        .map(|store| store.get(id))
        .unwrap_or_default()
}

pub(crate) fn update_state(
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
    f: impl FnOnce(&mut WidgetState),
) {
    cx.default_global::<WidgetStateStore>().mutate(id, f);
    window.refresh();
}
