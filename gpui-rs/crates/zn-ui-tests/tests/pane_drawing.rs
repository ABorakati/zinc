//! The sidebar, the item list and the item pane keep their last drawing until they are notified,
//! so a change in one does not draw the others again. These tests mount a whole `ZincApp` and
//! check that a pane is still drawn again for everything it shows.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};
use zn_gpui_app::ZincApp;
use zn_http_fetch::favicon_cache;
use zn_http_fetch::proxies::{ProxyConfig, ProxyRule};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_state::{ActiveAdvancedSearch, AppState, LibraryView, PreparePreviews, SavedSearchCondition};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    rig_with(cx, label, |_| {})
}

fn rig_with<'a>(cx: &'a mut TestAppContext, label: &str, change: impl FnOnce(&mut AppState)) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.suppress_startup_connector_prompt();
    change(&mut app_state);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    vcx.simulate_resize(size(px(1400.), px(900.)));
    vcx.run_until_parked();
    Rig { cx: vcx, app, state, _fixture: fixture, _env: env }
}

impl Rig<'_> {
    /// A new frame in which no pane was notified.
    fn draw_the_app_again(&mut self) {
        self.app.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
        self.cx.simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    fn press_down_after(&mut self, milliseconds: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(milliseconds));
        self.cx.simulate_keystrokes("down");
        self.cx.run_until_parked();
    }

    /// Not with a key: a press on the item pane takes the keyboard from the list.
    fn select(&mut self, index: usize) {
        self.state.update(self.cx, |st, cx| {
            let key = st.items[index].key.clone();
            st.select_item(key, index, false, false, cx);
        });
        self.cx.run_until_parked();
    }

    /// The abstract of the selected item, and the one the item pane shows.
    fn selected_and_drawn_abstract(&mut self) -> (Option<String>, Option<String>) {
        self.cx.read(|cx| {
            let detail = self.state.read(cx).selected_detail.as_ref();
            let selected = detail
                .map(|d| d.data.get("abstractNote").and_then(|v| v.as_str()).unwrap_or("").to_owned());
            (selected, self.app.read(cx).item_pane().read(cx).test_rendered_abstract())
        })
    }

    /// The papers with a PDF have no abstract, the other items do.
    fn shows_the_paper(&mut self) -> bool {
        self.selected_and_drawn_abstract().1.as_deref() == Some("")
    }

    fn paper_has_its_page(&self) -> bool {
        self.cx.read(|cx| self.app.read(cx).item_pane().read(cx).test_header_preview_pages("PAPERPD1").contains(&0))
    }

    fn banner_is_drawn(&mut self) -> bool {
        self.cx.debug_bounds("storage-quota-banner").is_some()
    }
}

#[gpui::test]
fn a_pane_is_drawn_again_only_when_what_it_shows_changes(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-drawing");
    assert!(!r.banner_is_drawn());

    // Changed behind the list's back: another view's redraw leaves the list as it was.
    r.state.update(r.cx, |st, _| st.storage_quota_exceeded = Some("Storage is full".into()));
    r.draw_the_app_again();
    assert!(!r.banner_is_drawn(), "the item list was drawn again without being notified");

    // The state tells its observers, and the list notices the banner.
    r.state.update(r.cx, |_, cx| cx.notify());
    r.cx.run_until_parked();
    assert!(r.banner_is_drawn(), "the item list did not notice the storage banner");
}

/// Drawing the item pane takes longer than drawing the list, so with an arrow key held down it waits
/// until the selection stops.
#[gpui::test]
fn the_item_pane_waits_while_the_selection_moves(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-moving-selection");
    r.click("card-surface-1");
    r.press_down_after(500);
    let (first, drawn) = r.selected_and_drawn_abstract();
    assert_eq!(drawn, first, "a single press is shown at once");

    r.press_down_after(90);
    r.press_down_after(90);
    let (last, drawn) = r.selected_and_drawn_abstract();
    assert_ne!(last, first);
    assert_eq!(drawn, first, "the pane was drawn while the selection moved");

    r.cx.executor().advance_clock(Duration::from_millis(120));
    r.cx.run_until_parked();
    let (_, drawn) = r.selected_and_drawn_abstract();
    assert_eq!(drawn, last);
}

/// Adds papers with a PDF to the list, and shows an item that has none.
fn add_papers(r: &mut Rig<'_>) {
    crate::attachment_previews::seed_papers(&r._fixture);
    r.state.update(r.cx, |st, _| {
        // Nothing is made ahead.
        st.on_battery = || true;
        st.reload_items_sync();
    });
    select_key(r, seed_keys::ITEM_LANCET);
    r.cx.executor().advance_clock(Duration::from_millis(500));
    r.cx.run_until_parked();
    assert!(!r.shows_the_paper());
}

fn select_key(r: &mut Rig<'_>, key: &str) {
    r.state.update(r.cx, |st, cx| {
        let index = st.items.iter().position(|item| item.key == key).expect("the item is in the list");
        st.select_item(key.to_owned(), index, false, false, cx);
    });
}

fn was_read(r: &Rig<'_>, file: &str) -> bool {
    r.cx.read(|cx| r.app.read(cx).item_pane().read(cx).test_preview_kind(file)) == Some("pdf")
}

/// Selects a paper with a PDF, and runs the work in the background step by step until the PDF has been read.
fn read_a_paper(r: &mut Rig<'_>) {
    add_papers(r);
    select_key(r, "PAPERIT1");
    while !was_read(r, "PAPERPD1") {
        assert!(!r.shows_the_paper(), "the pane changed before the file was read");
        assert!(r.cx.executor().tick());
    }
}

#[gpui::test]
fn the_item_pane_changes_in_one_step_together_with_the_preview(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-one-step");
    read_a_paper(&mut r);
    // No time passes.
    while !r.shows_the_paper() {
        assert!(r.cx.executor().tick());
    }
    assert!(r.paper_has_its_page(), "the pane changed before its preview was there");
}

#[gpui::test]
fn the_item_pane_does_not_wait_long_for_the_preview(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-no-preview");
    read_a_paper(&mut r);
    std::fs::remove_file(r._fixture.dir.join("linked-files").join("paper1.pdf")).expect("remove the file");
    r.cx.run_until_parked();
    assert!(!r.shows_the_paper(), "the pane waits for the page");
    r.cx.executor().advance_clock(Duration::from_millis(50));
    r.cx.run_until_parked();
    assert!(r.shows_the_paper() && !r.paper_has_its_page());
}

/// Otherwise it would stay on an earlier paper for as long as the selection moves.
#[gpui::test]
fn the_item_pane_does_not_wait_twice_while_the_selection_moves(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-waits-once");
    read_a_paper(&mut r);
    // Its page never comes, and the selection moves on while the pane waits for it.
    std::fs::remove_file(r._fixture.dir.join("linked-files").join("paper1.pdf")).expect("remove the file");
    r.cx.run_until_parked();
    assert!(!r.shows_the_paper());
    let had_its_page = Rc::new(Cell::new(None));
    let first = had_its_page.clone();
    let pane = r.cx.read(|cx| r.app.read(cx).item_pane().clone());
    r.cx.update(|_, cx| {
        cx.observe(&pane, move |pane, cx| {
            let page_is_there = pane.read(cx).test_header_preview_pages("PAPERPD2").contains(&0);
            first.set(first.get().or(Some(page_is_there)));
        })
        .detach();
    });
    select_key(&mut r, "PAPERIT2");
    r.cx.executor().advance_clock(Duration::from_millis(120));
    r.cx.run_until_parked();
    assert_eq!(had_its_page.get(), Some(false), "the pane waited again");
}

#[gpui::test]
fn the_item_pane_does_not_wait_for_a_preview_it_does_not_show(cx: &mut TestAppContext) {
    let mut r = rig_with(cx, "pane-only-title", |st| st.itempane_header_height = Some(120.));
    add_papers(&mut r);
    select_key(&mut r, "PAPERIT1");
    assert!(r.shows_the_paper() && !was_read(&r, "PAPERPD1"));

    // Nor does it make any ahead.
    r.state.update(r.cx, |st, cx| {
        st.prepare_previews = PreparePreviews::Always;
        cx.notify();
    });
    select_key(&mut r, "PAPERIT2");
    for _ in 0..12 {
        r.cx.executor().advance_clock(Duration::from_millis(100));
        r.cx.run_until_parked();
    }
    let made = r.cx.read(|cx| r.app.read(cx).item_pane().read(cx).test_prepared_previews());
    assert!(made.is_empty(), "{made:?}");
}

/// Otherwise the pane would be drawn for the new paper, with an empty preview, while an arrow key is held down.
#[gpui::test]
fn a_late_preview_of_an_earlier_paper_does_not_draw_the_pane(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-late-preview");
    add_papers(&mut r);
    select_key(&mut r, "PAPERIT1");
    // The selection moves on before the file of the first paper has been read. No time passes.
    select_key(&mut r, "PAPERIT2");
    r.cx.run_until_parked();
    assert!(was_read(&r, "PAPERPD1") && !was_read(&r, "PAPERPD2"));
    assert!(!r.shows_the_paper(), "the pane did not wait until the selection stops");
    r.cx.executor().advance_clock(Duration::from_millis(200));
    r.cx.run_until_parked();
    r.cx.executor().advance_clock(Duration::from_millis(50));
    r.cx.run_until_parked();
    assert!(r.shows_the_paper() && was_read(&r, "PAPERPD2"));
}

#[gpui::test]
fn a_closed_item_pane_reads_no_files(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-closed");
    add_papers(&mut r);
    r.click("topbar-right-toggle");
    assert!(!r.cx.read(|cx| r.state.read(cx).right_open));
    for paper in ["PAPERIT1", "PAPERIT2", "PAPERIT3"] {
        select_key(&mut r, paper);
        r.cx.executor().advance_clock(Duration::from_millis(500));
        r.cx.run_until_parked();
    }
    // The pane cannot know that it was closed until it was not drawn for the first of them.
    assert!(!was_read(&r, "PAPERPD2") && !was_read(&r, "PAPERPD3"));

    r.click("topbar-right-toggle");
    assert!(was_read(&r, "PAPERPD3"));
}

/// Otherwise a click on a field would put the text of an earlier item into the selected one.
#[gpui::test]
fn a_click_on_an_item_pane_that_is_behind_edits_nothing(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-behind");
    r.click("card-surface-1");
    r.press_down_after(500);
    r.press_down_after(30);
    r.click("ip-header-title");
    assert_eq!(r.cx.read(|cx| r.state.read(cx).editing_field.clone()), None);

    // The press brought the pane up to date, so the next click edits the selected item.
    let (selected, drawn) = r.selected_and_drawn_abstract();
    assert_eq!(drawn, selected);
    r.click("ip-header-title");
    assert!(r.cx.read(|cx| r.state.read(cx).editing_field.is_some()));
}

/// Otherwise, if a loading list moves the selection meanwhile, the release would click a button that
/// belongs to an earlier item.
#[gpui::test]
fn the_item_pane_does_not_wait_while_the_mouse_is_pressed_on_it(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-pressed");
    r.click("card-surface-1");
    let title = r.cx.debug_bounds("ip-header-title").expect("the title").center();
    let outside = r.cx.debug_bounds("card-surface-1").expect("an item").center();
    for release in [title, outside] {
        r.click("card-surface-1");
        r.press_down_after(500);
        r.cx.simulate_mouse_down(title, MouseButton::Left, Modifiers::default());
        for index in [2, 3] {
            r.select(index);
        }
        let (selected, drawn) = r.selected_and_drawn_abstract();
        assert_eq!(drawn, selected);
        r.cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
        r.cx.run_until_parked();

        // From the release on, it waits again.
        r.click("card-surface-1");
        r.press_down_after(500);
        r.press_down_after(30);
        let (selected, drawn) = r.selected_and_drawn_abstract();
        assert_ne!(drawn, selected);
        r.cx.executor().advance_clock(Duration::from_millis(500));
        r.cx.run_until_parked();
    }
}

/// Opening a collection clears the selection and then selects the first item. That is not a moving
/// selection, and the empty pane should not stay.
#[gpui::test]
fn the_item_pane_does_not_wait_after_an_empty_selection(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-empty-selection");
    r.click("card-surface-1");
    r.press_down_after(500);
    r.state.update(r.cx, |st, cx| {
        st.selected_keys.clear();
        st.primary_selected = None;
        st.selected_detail = None;
        cx.notify();
    });
    r.cx.run_until_parked();
    assert_eq!(r.selected_and_drawn_abstract().1, None);

    r.press_down_after(30);
    let (selected, drawn) = r.selected_and_drawn_abstract();
    assert!(selected.is_some());
    assert_eq!(drawn, selected);
}

/// Below 760 px both side panes are closed, and their buttons in the top bar show one of them while
/// `left_open` or `right_open` is false.
#[gpui::test]
fn an_item_pane_opened_in_a_narrow_window_follows_the_selection(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-narrow-item");
    r.cx.simulate_resize(size(px(700.), px(900.)));
    r.cx.run_until_parked();
    r.click("topbar-right-toggle");
    assert!(!r.cx.read(|cx| r.state.read(cx).right_open));

    // Row 0 is the heading of the first year.
    r.click("card-surface-1");
    let (first, drawn) = r.selected_and_drawn_abstract();
    assert!(first.is_some());
    assert_eq!(drawn, first);

    r.cx.simulate_keystrokes("down");
    r.cx.run_until_parked();
    let (second, drawn) = r.selected_and_drawn_abstract();
    assert_ne!(second, first, "Down did not select another item");
    assert_eq!(drawn, second, "the item pane still shows the first item");
}

#[gpui::test]
fn a_sidebar_opened_in_a_narrow_window_shows_what_changes(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-narrow-sidebar");
    r.cx.simulate_resize(size(px(700.), px(900.)));
    r.cx.run_until_parked();
    r.click("topbar-left-toggle");
    assert!(!r.cx.read(|cx| r.state.read(cx).left_open));
    assert!(r.cx.debug_bounds("sidebar-multi-select-bar").is_none());

    r.state.update(r.cx, |st, cx| {
        let library = st.library_id;
        st.selected_views = vec![(library, LibraryView::MyLibrary), (library, LibraryView::Trash)];
        cx.notify();
    });
    r.cx.run_until_parked();
    assert!(r.cx.debug_bounds("sidebar-multi-select-bar").is_some());
}

#[gpui::test]
fn the_search_bar_follows_a_renamed_collection(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-search-collection");
    r.state.update(r.cx, |st, cx| {
        st.active_advanced_search = Some(ActiveAdvancedSearch {
            match_all: true,
            conditions: vec![SavedSearchCondition {
                field: "collection".into(),
                operator: "is".into(),
                value: seed_keys::COL_CLINICAL.into(),
            }],
            options: Default::default(),
        });
        cx.notify();
    });
    r.cx.run_until_parked();
    let end_of_name = |r: &mut Rig| {
        r.cx.debug_bounds("adv-filter-chip-remove-0").expect("the condition is shown").left()
    };
    let before = end_of_name(&mut r);

    r.state.update(r.cx, |st, cx| {
        let c = st.collections.iter_mut().find(|c| c.key == seed_keys::COL_CLINICAL).unwrap();
        c.name = "AI".into();
        cx.notify();
    });
    r.cx.run_until_parked();
    assert!(end_of_name(&mut r) < before, "the search bar still has the old name");
}

/// Zinc pins the key of an item that has not changed for a while, and nothing else about the item
/// changes then.
#[gpui::test]
fn a_citation_key_that_zinc_pins_is_marked_as_pinned(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-citekey");
    r.click("card-surface-1");
    r.state.update(r.cx, |st, cx| {
        st.bbt_tick_at(0, cx);
        st.bbt_tick_at(0, cx);
        st.db()
            .execute("UPDATE items SET date_modified = '2024-03-09T00:00:00Z'", &[])
            .expect("the items get an old date");
        st.bbt_set_number("autoPinDelay", 600., cx).expect("the setting is saved");
    });
    r.cx.run_until_parked();
    assert!(r.cx.debug_bounds("ip-citekey-pin").is_some());
    assert!(r.cx.debug_bounds("ip-citekey-pinned").is_none());

    r.state.update(r.cx, |st, cx| st.bbt_tick_at(0, cx));
    r.cx.run_until_parked();
    assert!(r.cx.debug_bounds("ip-citekey-pinned").is_some());
}

#[gpui::test]
fn the_library_sign_in_button_follows_the_library_proxy(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-sign-in");
    let use_proxy_for = |r: &mut Rig, host: &str| {
        let rule = ProxyRule {
            scheme: "https://%h.proxy.example/%p".into(),
            hosts: vec![host.to_owned()],
            auto_associate: false,
        };
        let config = ProxyConfig { proxies: vec![rule], ..ProxyConfig::default() };
        r.state.update(r.cx, |st, cx| st.set_proxy_config(config, cx));
        r.cx.run_until_parked();
    };
    use_proxy_for(&mut r, "other.example");
    r.state.update(r.cx, |st, cx| {
        st.card_fetch_site_icons = false;
        st.create_new_item("journalArticle", "A paper behind a sign-in", cx);
        let key = st.primary_selected.clone().expect("the new item is selected");
        st.patch_item_field(&key, "url", "https://publisher.example/paper".into(), cx);
    });
    r.cx.run_until_parked();
    assert!(r.cx.debug_bounds("ip-att-toolbar-library-pdf").is_none());

    use_proxy_for(&mut r, "publisher.example");
    assert!(r.cx.debug_bounds("ip-att-toolbar-library-pdf").is_some());
}

/// Other slow sites are ahead of this one, so its icon comes long after the first look for it.
#[gpui::test]
fn a_site_icon_that_arrives_late_is_shown(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-site-icon");
    let _cache = IconCache::enter(&r);
    let icon = favicon_cache::cache_path_for_host("slow.example");
    r.state.update(r.cx, |st, cx| {
        st.create_new_item("journalArticle", "A paper from a slow site", cx);
        let key = st.primary_selected.clone().expect("the new item is selected");
        st.patch_item_field(&key, "url", "https://slow.example/paper".into(), cx);
    });
    r.cx.run_until_parked();
    assert!(r.cx.debug_bounds("ip-header-favicon").is_some());

    let wait = |r: &mut Rig, seconds: u64| {
        for _ in 0..seconds {
            r.cx.executor().advance_clock(Duration::from_secs(1));
            r.cx.run_until_parked();
        }
    };
    wait(&mut r, 20);
    assert!(r.cx.debug_bounds("ip-header-site-icon").is_none());

    std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
    std::fs::write(&icon, b"icon").unwrap();
    wait(&mut r, 20);
    assert!(r.cx.debug_bounds("ip-header-site-icon").is_some());
}

/// Keeps the icon cache in the fixture's folder and fetches nothing.
struct IconCache(Option<std::ffi::OsString>);

impl IconCache {
    fn enter(r: &Rig) -> Self {
        favicon_cache::set_prewarm_enabled(false);
        let old = std::env::var_os("XDG_CACHE_HOME");
        // SAFETY: the rig holds the lock under which tests change the environment.
        unsafe { std::env::set_var("XDG_CACHE_HOME", r._fixture.appdata_dir.join("cache")) };
        Self(old)
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        // SAFETY: as in `enter`; the rig is dropped after this.
        match self.0.take() {
            Some(old) => unsafe { std::env::set_var("XDG_CACHE_HOME", old) },
            None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
        }
        favicon_cache::set_prewarm_enabled(true);
    }
}

/// GPUI builds the accessibility tree from what is drawn in a frame, so a pane that kept its
/// drawing would vanish from screen readers.
#[gpui::test]
fn screen_readers_keep_every_pane(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-a11y");
    r.cx.simulate_accessibility_activation();
    r.cx.run_until_parked();
    for frame in 0..3 {
        r.draw_the_app_again();
        let tree = r
            .cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("the tree is recorded");
        assert!(tree.contains("Item list"), "frame {frame}: the item list is missing");
    }
}

#[gpui::test]
fn the_item_pane_can_take_more_of_a_larger_window(cx: &mut TestAppContext) {
    let mut r = rig(cx, "item-pane-width");
    let width = |r: &mut Rig<'_>, window_w: f32| {
        r.cx.simulate_resize(size(px(window_w), px(900.)));
        r.draw_the_app_again();
        r.cx.debug_bounds("ip-scroll-body").expect("the item pane").size.width
    };
    width(&mut r, 3000.);
    let pane = r.cx.debug_bounds("ip-scroll-body").expect("the item pane");
    // The divider is in the gap to the left of the pane.
    let divider = gpui::point(pane.left() - px(7.), pane.center().y);
    r.cx.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_move(gpui::point(px(10.), divider.y), MouseButton::Left, Modifiers::default());
    r.cx.simulate_mouse_up(gpui::point(px(10.), divider.y), MouseButton::Left, Modifiers::default());
    let wide = width(&mut r, 3000.);
    assert!((px(1780.)..=px(1800.)).contains(&wide), "60% of the window: {wide}");
    let small = width(&mut r, 1280.);
    assert!(small < px(700.), "the list keeps its room: {small}");
    let expected = r.cx.read(|cx| r.state.read(cx).drawn_side_widths).expect("the panes were drawn").1;
    assert!((f32::from(small) - expected).abs() < 5., "the list expects {expected}, not {small}");
    // A click on the divider, with a hand that is not quite still, is no new choice.
    for moves in [vec![-1.], vec![1.], vec![1., 0.], vec![40., 0.]] {
        width(&mut r, 1280.);
        let pane = r.cx.debug_bounds("ip-scroll-body").expect("the item pane");
        let divider = gpui::point(pane.left() - px(7.), pane.center().y);
        r.cx.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
        let mut end = divider;
        for dx in &moves {
            end = gpui::point(divider.x + px(*dx), divider.y);
            r.cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        }
        r.cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        assert_eq!(width(&mut r, 3000.), wide, "the chosen width comes back after {moves:?}");
    }
}
