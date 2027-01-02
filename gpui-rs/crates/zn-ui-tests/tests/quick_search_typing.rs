//! Typing in the quick search box: each character shows at once. The normal mode searches after
//! every letter; in the heavy modes a run of quick keystrokes searches once (after the pause, for
//! the last text). The busy flag is set from the first keystroke until the results are on screen,
//! and the toolbar spinner follows it only when that takes long.
//!
//! The seeded library is file-backed, so the search runs on a read-only connection in the
//! background. `data/library.sqlite` is never touched.

use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, QuickSearchMode, FILTER_QUERY_DEBOUNCE, SEARCH_IS_SLOW};
use zn_test_fixtures::{seed_keys, EnvIsolationGuard, TempLibraryFixture};

/// Longer than a typist's gap between two characters, shorter than the pause.
const KEY_GAP: Duration = Duration::from_millis(40);
const WORD: &str = "patel";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    /// Items in the whole library, shown while nothing is searched.
    all_items: usize,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str, mode: QuickSearchMode) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        view,
        state,
        all_items: 0,
        _fixture: fixture,
        _env: env,
    };
    // Reloads the list at once, so the whole library is on screen.
    r.state.update(r.cx, |st, cx| st.set_qmode(mode, cx));
    r.all_items = r.items().len();
    assert!(r.all_items >= 4, "the seeded library has several items");
    r.redraw();
    let view = r.view.clone();
    r.cx.update(|window, cx| view.update(cx, |pane, cx| pane.focus_search(window, cx)));
    r.redraw();
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1000.), px(800.)),
            move |_, _| v.into_element(),
        );
    }

    /// Type `text` into the focused search box, one character at a time with `KEY_GAP` between.
    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.cx.simulate_input(&ch.to_string());
            self.cx.executor().advance_clock(KEY_GAP);
            self.cx.run_until_parked();
            self.redraw();
        }
    }

    fn items(&self) -> Vec<String> {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .items
                .iter()
                .map(|i| i.key.clone())
                .collect()
        })
    }

    fn box_text(&self) -> String {
        self.cx.read(|cx| self.view.read(cx).search_text(cx))
    }

    fn pending(&self) -> bool {
        self.cx.read(|cx| self.state.read(cx).search_pending)
    }

    fn slow(&self) -> bool {
        self.cx.read(|cx| self.state.read(cx).search_is_slow())
    }

    /// Put `text` in the search box, and let nothing else happen yet.
    fn set_text(&mut self, text: &str) {
        self.state.update(self.cx, |st, cx| st.type_filter_query(text.to_owned(), cx));
    }

    /// Put `text` in the search box and stop at the moment when its search has started.
    fn start_search(&mut self, text: &str) {
        let runs = self.runs();
        self.set_text(text);
        while self.runs() == runs {
            assert!(self.cx.executor().tick(), "the search starts without a pause");
        }
        assert!(self.pending(), "the search still runs");
    }

    fn rows_revision(&self) -> u64 {
        self.cx.read(|cx| self.state.read(cx).list_rows_revision())
    }

    /// How far down the list is scrolled, from 0 to 1.
    fn scroll_fraction(&self) -> f32 {
        self.cx
            .read(|cx| self.view.read(cx).scroll_fraction())
            .unwrap_or(0.)
    }

    fn runs(&self) -> u32 {
        self.cx.read(|cx| self.state.read(cx).filter_query_runs)
    }

    /// Let the pause end, then let the background query finish.
    fn wait_for_results(&mut self) {
        self.cx
            .executor()
            .advance_clock(FILTER_QUERY_DEBOUNCE + Duration::from_millis(20));
        self.cx.run_until_parked();
        self.redraw();
    }
}

fn assert_search_results(r: &Rig<'_>) {
    let items = r.items();
    assert!(
        items.iter().any(|k| k == seed_keys::ITEM_LANCET),
        "the search finds the Lancet item, got {items:?}"
    );
    assert!(
        items.len() < r.all_items,
        "the list is narrowed: {} of {} items",
        items.len(),
        r.all_items
    );
}

#[gpui::test]
fn the_normal_mode_shows_results_after_every_letter(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-at-once", QuickSearchMode::TitleCreatorYear);
    for (letter, ch) in WORD.chars().enumerate() {
        r.cx.simulate_input(&ch.to_string());
        r.cx.run_until_parked();
        r.redraw();
        assert!(!r.pending(), "the results are in without a pause");
        assert_eq!(r.runs() as usize, letter + 1);
        assert!(!r.slow(), "no spinner for a short search");
    }
    assert_eq!(r.box_text(), WORD);
    assert_search_results(&r);
}

#[gpui::test]
fn only_the_newest_text_is_searched_after_a_slow_search(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-newest", QuickSearchMode::TitleCreatorYear);
    let rows = r.rows_revision();
    r.start_search("p");
    for text in ["pa", "pat", "zzzz", WORD] {
        r.set_text(text);
    }
    assert_eq!(r.rows_revision(), rows);
    r.cx.run_until_parked();
    assert_eq!(r.runs(), 2, "one search for the first letter and one for the newest text");
    assert_eq!(r.rows_revision(), rows + 1, "the outdated results never came on screen");
    assert!(!r.pending());
    assert_search_results(&r);

    // The box is cleared, or the mode changed, while a search runs.
    r.start_search("pate");
    r.set_text("");
    r.cx.run_until_parked();
    assert_eq!(r.items().len(), r.all_items);
    r.start_search("pate");
    r.state.update(r.cx, |st, cx| st.set_qmode(QuickSearchMode::Everything, cx));
    r.cx.run_until_parked();
    assert!(!r.pending());
    assert_search_results(&r);

    // The search box still works after that.
    r.state.update(r.cx, |st, cx| st.set_qmode(QuickSearchMode::TitleCreatorYear, cx));
    r.set_text("zzzz");
    r.cx.run_until_parked();
    assert!(!r.pending());
    assert_eq!(r.items().len(), 0);
}

#[gpui::test]
fn the_list_shows_that_it_waits_only_when_it_takes_long(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-slow", QuickSearchMode::Everything);
    r.set_text(WORD);
    r.cx.executor().advance_clock(SEARCH_IS_SLOW - Duration::from_millis(20));
    r.cx.run_until_parked();
    assert!(r.pending() && !r.slow());
    r.cx.executor().advance_clock(Duration::from_millis(30));
    r.cx.run_until_parked();
    assert!(r.pending() && r.slow());
    r.wait_for_results();
    assert!(!r.slow());
}

#[gpui::test]
fn quick_keystrokes_show_at_once_and_search_once_after_the_pause(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-typing", QuickSearchMode::Everything);
    let mut typed = String::new();
    let rows = r.rows_revision();
    for ch in WORD.chars() {
        typed.push(ch);
        r.type_text(&ch.to_string());
        assert_eq!(r.box_text(), typed, "the box shows every character at once");
        assert!(r.pending(), "busy from the first keystroke on");
        assert_eq!(r.runs(), 0, "no search while the typing goes on");
        assert_eq!(
            r.items().len(),
            r.all_items,
            "the list keeps its rows until the pause ends"
        );
        assert_eq!(
            r.rows_revision(),
            rows,
            "a letter must not make the list go through all its items again"
        );
    }

    r.wait_for_results();
    assert!(!r.pending(), "not busy once the results are in");
    assert_eq!(
        r.runs(),
        1,
        "the whole word searched once, not once per letter"
    );
    assert_eq!(r.box_text(), WORD);
    assert_ne!(r.rows_revision(), rows, "the results are new rows");
    assert_search_results(&r);
}

#[gpui::test]
fn the_list_stays_where_it_was_scrolled_to_until_the_results_are_in(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-scroll", QuickSearchMode::Everything);
    r.cx.simulate_event(ScrollEvent {
        position: point(px(500.), px(200.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-150.))),
        ..Default::default()
    });
    r.redraw();
    let scrolled = r.scroll_fraction();
    assert!(scrolled > 0.05, "the wheel scrolled the list: {scrolled}");

    r.type_text(WORD);
    assert!(r.pending());
    // Not exactly the same: the row with the search text takes some height from the list.
    assert!(
        r.scroll_fraction() > scrolled / 2.,
        "typing moved the list from {scrolled} to {}",
        r.scroll_fraction()
    );

    // Opening an item meanwhile does not move the list either.
    r.state.update(r.cx, |st, cx| {
        st.toggle_item_children(seed_keys::ITEM_LANCET, cx)
    });
    r.redraw();
    assert!(r.pending());
    assert!(r.scroll_fraction() > 0.05, "opening an item moved the list to the top");

    r.wait_for_results();
    assert_search_results(&r);
    assert!(r.scroll_fraction() < 0.01, "the results start at the top");
}

#[gpui::test]
fn enter_searches_at_once_and_clearing_resets_at_once(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-enter-and-clear", QuickSearchMode::Everything);
    r.type_text(WORD);
    assert!(r.pending());
    assert_eq!(r.runs(), 0);

    // Enter: no waiting for the pause (the clock does not move).
    r.state.update(r.cx, |st, cx| st.flush_filter_query(cx));
    r.cx.run_until_parked();
    assert!(!r.pending(), "Enter ran the search without the pause");
    assert_eq!(r.runs(), 1);
    assert_search_results(&r);

    // The pause that was running when Enter came must not search a second time.
    r.wait_for_results();
    assert_eq!(r.runs(), 1, "the outdated pause did nothing");

    // Clearing the box: the whole library is back at once, with no search to wait for.
    r.state
        .update(r.cx, |st, cx| st.type_filter_query(String::new(), cx));
    assert!(!r.pending());
    assert_eq!(r.items().len(), r.all_items);
}

#[gpui::test]
fn the_list_of_a_new_tab_also_stays_until_the_results_are_in(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("quick-search-new-tab").expect("seed temp library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) =
        cx.add_window_view(move |window, cx| {
            let library = cx.new(|cx| ItemsPaneView::new(st, cx));
            ItemsPaneView::for_new_tab("tab".to_owned(), &library, window, cx)
        });
    state.update(vcx, |st, cx| {
        st.set_qmode(QuickSearchMode::Everything, cx)
    });
    vcx.simulate_resize(size(px(1000.), px(600.)));
    vcx.run_until_parked();
    let bounds = vcx.debug_bounds("new-tab-page").expect("the page is drawn");
    vcx.simulate_event(ScrollEvent {
        position: point(bounds.center().x, bounds.bottom() - px(60.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-400.))),
        ..Default::default()
    });
    vcx.run_until_parked();
    let first = vcx.read(|cx| view.read(cx).first_paper_shown(cx));
    let scrolled = |vcx: &VisualTestContext| vcx.read(|cx| view.read(cx).scroll_fraction().unwrap_or(0.));
    assert!(scrolled(vcx) > 0.05, "the wheel scrolled the list");

    vcx.update(|window, cx| view.update(cx, |tab, cx| tab.focus_search(window, cx)));
    vcx.simulate_input(WORD);
    vcx.run_until_parked();
    assert!(vcx.read(|cx| state.read(cx).search_pending));
    assert_eq!(vcx.read(|cx| view.read(cx).first_paper_shown(cx)).map(|(key, _)| key), first.map(|(key, _)| key));

    vcx.executor()
        .advance_clock(FILTER_QUERY_DEBOUNCE + Duration::from_millis(20));
    vcx.run_until_parked();
    assert!(!vcx.read(|cx| state.read(cx).search_pending));
    assert!(scrolled(vcx) < 0.01, "the results start at the top");
}
