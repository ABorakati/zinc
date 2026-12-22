//! Typing in the quick search box: each character shows at once, a run of quick keystrokes
//! searches once (after the pause, for the last text), and the busy flag the toolbar spinner
//! follows is set from the first keystroke until the results are on screen.
//!
//! The seeded library is file-backed, so the search runs on a read-only connection in the
//! background. `data/library.sqlite` is never touched.

use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, QuickSearchMode, FILTER_QUERY_DEBOUNCE};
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

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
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
    r.state.update(r.cx, |st, cx| {
        st.set_qmode(QuickSearchMode::TitleCreatorYear, cx)
    });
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
fn quick_keystrokes_show_at_once_and_search_once_after_the_pause(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-typing");
    let mut typed = String::new();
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
    }

    r.wait_for_results();
    assert!(!r.pending(), "not busy once the results are in");
    assert_eq!(
        r.runs(),
        1,
        "the whole word searched once, not once per letter"
    );
    assert_eq!(r.box_text(), WORD);
    assert_search_results(&r);
}

#[gpui::test]
fn enter_searches_at_once_and_clearing_resets_at_once(cx: &mut TestAppContext) {
    let mut r = rig(cx, "quick-search-enter-and-clear");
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
