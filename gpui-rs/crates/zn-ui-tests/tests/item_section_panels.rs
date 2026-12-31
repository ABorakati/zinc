//! Headless end-to-end tests for item pane sections moved out of the item pane into the window
//! layout.
//!
//! The real `ZincApp` window is mounted over a throwaway library. A section dropped below the
//! item list becomes a panel of its own that shows the selected item's section, the item pane no
//! longer draws it, the arrangement is saved with the layout and read back by the next start,
//! and closing the panel, resetting the layout or choosing a preset puts the section back.
//! `data/library.sqlite` is never touched, and the layout and preferences files live in the
//! test's own config folder.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_gpui_app::ZincApp;
use zn_gpui_app::layout_editor::{DockDropTarget, PaneSlot};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::{AppState, ItemSection, SectionDestination};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

use ItemSection::{Abstract, Attachments, Collections, Info, Notes, Related, Tags};

const LANCET_ABSTRACT: &str = "Prospective multi-centre evaluation of radiology foundation models across 42 hospitals with site-level calibration.";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_state(fixture: &TempLibraryFixture) -> AppState {
    AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open library")
}

fn rig<'a>(cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded("item-section-panels").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = open_state(&fixture);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    let mut r = Rig { cx: vcx, app, state, fixture, _env: env };
    r.state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_LANCET).unwrap_or(0);
        s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
    });
    r.settle();
    let has_detail = r.cx.read(|cx| r.state.read(cx).selected_detail.is_some());
    assert!(has_detail, "the item opened");
    r
}

impl Rig<'_> {
    fn draw(&mut self, app: &Entity<ZincApp>) {
        let a = app.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(1500.), px(950.)), move |_, _| a.into_element());
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        let app = self.app.clone();
        self.draw(&app);
        // A second pass shows what changed because of the first one.
        self.cx.run_until_parked();
        self.draw(&app);
    }

    fn layout(&self) -> Vec<Vec<Vec<PaneSlot>>> {
        self.cx.read(|cx| self.app.read(cx).test_layout())
    }

    fn item_pane(&self) -> Entity<ItemPaneView> {
        self.cx.read(|cx| self.app.read(cx).item_pane().clone())
    }

    /// Sections the item pane drew last.
    fn in_item_pane(&self) -> Vec<ItemSection> {
        let v = self.item_pane();
        self.cx.read(|cx| v.read(cx).test_rendered_sections())
    }

    fn panel(&self, section: ItemSection) -> Option<Entity<ItemPaneView>> {
        self.cx.read(|cx| self.app.read(cx).test_section_panel(section))
    }

    fn app_update(&mut self, f: impl FnOnce(&mut ZincApp, &mut gpui::Context<ZincApp>)) {
        self.app.update(self.cx, f);
        self.settle();
    }

    fn drop_below_item_list(&mut self, section: ItemSection) {
        self.app_update(|a, cx| {
            a.test_drop_section(section, DockDropTarget::SplitBelow { col: 1, stack: 0 }, cx)
        });
    }
}

/// The sections of an item without agent files.
fn default_sections() -> Vec<ItemSection> {
    ItemSection::DEFAULT_ORDER.into_iter().filter(|s| *s != ItemSection::AgentFiles).collect()
}

fn default_layout() -> Vec<Vec<Vec<PaneSlot>>> {
    vec![
        vec![vec![PaneSlot::Sidebar]],
        vec![vec![PaneSlot::ItemList]],
        vec![vec![PaneSlot::Inspector]],
    ]
}

#[gpui::test]
fn a_section_dropped_below_the_item_list_becomes_a_panel_of_its_own(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.app_update(|a, cx| a.test_set_layout_edit(true, cx));
    assert_eq!(r.layout(), default_layout());
    assert_eq!(r.in_item_pane(), default_sections());
    assert!(r.panel(Abstract).is_none());

    r.drop_below_item_list(Abstract);

    // The panel sits under the item list, in the same column.
    assert_eq!(
        r.layout(),
        vec![
            vec![vec![PaneSlot::Sidebar]],
            vec![vec![PaneSlot::ItemList], vec![PaneSlot::Section(Abstract)]],
            vec![vec![PaneSlot::Inspector]],
        ]
    );
    // It shows the selected item's abstract.
    let panel = r.panel(Abstract).expect("a panel for the Abstract");
    assert_eq!(r.cx.read(|cx| panel.read(cx).test_rendered_sections()), vec![Abstract]);
    assert_eq!(
        r.cx.read(|cx| panel.read(cx).test_rendered_abstract()).as_deref(),
        Some(LANCET_ABSTRACT)
    );
    // The item pane no longer draws it, so it never shows twice.
    assert_eq!(r.in_item_pane(), vec![Info, Attachments, Notes, Collections, Tags, Related]);
    assert_eq!(r.cx.read(|cx| r.state.read(cx).detached_sections.clone()), vec![Abstract]);
}

#[gpui::test]
fn the_panel_follows_the_selection_and_edits(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.drop_below_item_list(Abstract);

    // An edit made elsewhere shows in the panel.
    r.state.update(r.cx, |s, cx| {
        s.patch_item_field(seed_keys::ITEM_LANCET, "abstractNote", json!("A rewritten abstract."), cx)
    });
    r.settle();
    let panel = r.panel(Abstract).expect("panel");
    assert_eq!(
        r.cx.read(|cx| panel.read(cx).test_rendered_abstract()).as_deref(),
        Some("A rewritten abstract.")
    );

    // Selecting another item shows that item's abstract.
    r.state.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_NEJM).unwrap_or(0);
        s.select_item(seed_keys::ITEM_NEJM.to_owned(), idx, false, false, cx);
    });
    r.settle();
    let panel = r.panel(Abstract).expect("panel");
    let shown = r.cx.read(|cx| panel.read(cx).test_rendered_abstract()).unwrap_or_default();
    assert!(shown.starts_with("Standardised perioperative pathways"), "got {shown:?}");
}

#[gpui::test]
fn the_arrangement_is_saved_with_the_layout_and_survives_a_restart(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.drop_below_item_list(Abstract);
    r.app_update(|a, cx| {
        a.test_drop_section(Tags, DockDropTarget::AfterColumn(2), cx);
    });
    let saved = r.layout();
    assert_eq!(saved.len(), 4, "Tags has a column of its own at the right edge");

    // A new start reads the saved layout back.
    let state2 = cx_state(&mut r);
    let st2 = state2.clone();
    let app2 = r.cx.update(|_, cx| cx.new(|cx| ZincApp::new(st2, cx)));
    r.draw(&app2);
    r.cx.run_until_parked();
    r.draw(&app2);
    assert_eq!(r.cx.read(|cx| app2.read(cx).test_layout()), saved);
    assert_eq!(
        r.cx.read(|cx| state2.read(cx).detached_sections.clone()),
        vec![Abstract, Tags],
        "the item pane of the new start knows which sections are shown elsewhere"
    );
    assert!(r.cx.read(|cx| app2.read(cx).test_section_panel(Abstract)).is_some());
    let pane2 = r.cx.read(|cx| app2.read(cx).item_pane().clone());
    let drawn = r.cx.read(|cx| pane2.read(cx).test_rendered_sections());
    assert!(!drawn.contains(&Abstract) && !drawn.contains(&Tags), "got {drawn:?}");
}

fn cx_state(r: &mut Rig<'_>) -> Entity<AppState> {
    let state = open_state(&r.fixture);
    let st = r.cx.update(|_, cx| cx.new(|_| state));
    st.update(r.cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_LANCET).unwrap_or(0);
        s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
    });
    st
}

#[gpui::test]
fn closing_a_panel_or_dropping_it_on_the_item_pane_puts_the_section_back(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.drop_below_item_list(Notes);
    r.drop_below_item_list(Abstract);
    assert_eq!(r.in_item_pane(), vec![Info, Attachments, Collections, Tags, Related]);

    // Closing the Notes panel (its close button asks the layout to take the section back).
    r.state.update(r.cx, |s, cx| s.request_section_move(Notes, SectionDestination::ItemPane, cx));
    r.settle();
    assert!(r.panel(Notes).is_none());
    assert_eq!(r.in_item_pane(), vec![Info, Attachments, Notes, Collections, Tags, Related]);

    // Dragging the Abstract panel's grip onto the Tags section of the item pane puts it there.
    let pane = r.item_pane();
    pane.update(r.cx, |v, cx| v.test_drop_section_before(Abstract, Some(Tags), cx));
    r.settle();
    assert!(r.panel(Abstract).is_none());
    assert_eq!(r.layout(), default_layout());
    assert_eq!(r.in_item_pane(), vec![Info, Attachments, Notes, Collections, Abstract, Tags, Related]);
}

#[gpui::test]
fn the_move_menu_can_send_a_section_below_the_item_list_or_to_its_own_column(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.app_update(|a, cx| a.test_menu_move_section(Tags, SectionDestination::BelowItemList, cx));
    assert_eq!(
        r.layout()[1],
        vec![vec![PaneSlot::ItemList], vec![PaneSlot::Section(Tags)]],
    );
    r.app_update(|a, cx| a.test_menu_move_section(Related, SectionDestination::OwnColumn, cx));
    assert_eq!(r.layout().last().unwrap(), &vec![vec![PaneSlot::Section(Related)]]);
    assert_eq!(r.in_item_pane(), vec![Info, Abstract, Attachments, Notes, Collections]);
}

#[gpui::test]
fn resetting_the_layout_puts_every_section_back_in_the_default_order(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.drop_below_item_list(Abstract);
    r.app_update(|a, cx| {
        a.test_drop_section(Notes, DockDropTarget::AfterColumn(2), cx);
    });
    // Rearranged inside the item pane too.
    let pane = r.item_pane();
    pane.update(r.cx, |v, cx| v.test_drop_section_before(Related, Some(Info), cx));
    r.settle();
    assert_eq!(r.in_item_pane()[0], Related);

    r.app_update(|a, cx| a.test_reset_layout(cx));
    assert_eq!(r.layout(), default_layout());
    assert!(r.panel(Abstract).is_none() && r.panel(Notes).is_none());
    assert_eq!(r.in_item_pane(), default_sections());

    // The reset is saved too.
    let state2 = cx_state(&mut r);
    assert_eq!(
        r.cx.read(|cx| state2.read(cx).item_section_order.clone()),
        ItemSection::DEFAULT_ORDER.to_vec()
    );
    let st2 = state2.clone();
    let app2 = r.cx.update(|_, cx| cx.new(|cx| ZincApp::new(st2, cx)));
    assert_eq!(r.cx.read(|cx| app2.read(cx).test_layout()), default_layout());
}

#[gpui::test]
fn a_click_on_an_attachment_scrolls_the_panel_of_the_files(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let main = r.cx.read(|cx| {
        let detail = r.state.read(cx).selected_detail.clone().expect("the item");
        zn_ui_state::attachment_kind::primary_attachment(&detail.children).expect("the main file").key.clone()
    });
    let db = r.fixture.open_db().expect("db");
    for n in 0..30 {
        let link = json!({
            "itemType": "attachment", "parentItem": seed_keys::ITEM_LANCET, "linkMode": "linked_url",
            "title": format!("Link {n}"), "url": format!("https://example.org/{n}"),
        });
        let options = zn_db::db::items::CreateItemOptions { key: Some(format!("LINKS{n:03}")), now_iso: None };
        zn_db::db::items::create_item(&db, link.as_object().unwrap(), Some(1), options).expect("link");
    }
    r.state.update(r.cx, |s, cx| {
        s.load_selected_detail_sync();
        cx.notify();
    });
    r.drop_below_item_list(Attachments);
    let panel = r.panel(Attachments).expect("the panel");
    let mut scrolled_to = |key: &str| {
        r.state.update(r.cx, |s, cx| {
            s.pending_section_jump = Some((seed_keys::ITEM_LANCET.to_owned(), "attachments".into()));
            s.pending_attachment_jump = Some(key.to_owned());
            cx.notify();
        });
        for _ in 0..4 {
            r.settle();
        }
        r.cx.read(|cx| panel.read(cx).test_panel_scroll_y())
    };
    assert!(scrolled_to("LINKS009") > 100.);
    assert_eq!(scrolled_to(&main), 0., "the first one shows the beginning");
}
