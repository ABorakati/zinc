//! Headless end-to-end tests for rearranging the item pane's sections.
//!
//! The real `ItemPaneView` is mounted over a throwaway library. Dropping a section on another
//! (what a drag does), the "Move up" / "Move down" menu choices and the reset change the order
//! the pane draws, and the order is saved with the preferences and read back by the next start.
//! `data/library.sqlite` is never touched.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TestAppContext, VisualTestContext, point, px, size,
};
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::{AppState, ItemSection, MenuAction, SectionDestination, SectionMove};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

use ItemSection::{Abstract, AgentFiles, Attachments, Collections, Info, Notes, Related, Tags};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_state(fixture: &TempLibraryFixture) -> AppState {
    AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open library")
}

fn rig<'a>(cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded("item-pane-sections").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = open_state(&fixture);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    let mut r = Rig { cx: vcx, view, state, fixture, _env: env };
    r.select_first_item();
    r
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(520.), px(900.)), move |_, _| v.into_element());
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn select_first_item(&mut self) {
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == seed_keys::ITEM_LANCET).unwrap_or(0);
            s.select_item(seed_keys::ITEM_LANCET.to_owned(), idx, false, false, cx);
        });
        self.settle();
        let has_detail = self.cx.read(|cx| self.state.read(cx).selected_detail.is_some());
        assert!(has_detail, "the item opened");
    }

    /// The sections the pane drew last, top to bottom.
    fn drawn(&self) -> Vec<ItemSection> {
        self.cx.read(|cx| self.view.read(cx).test_rendered_sections())
    }

    /// Drop `dragged` on `before` (or at the end), as dropping a dragged section does.
    fn drop_on(&mut self, dragged: ItemSection, before: Option<ItemSection>) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| v.test_drop_section_before(dragged, before, cx)));
        self.settle();
    }

    /// Choose Move up / Move down from a section's menu.
    fn menu_move(&mut self, section: ItemSection, how: SectionMove) {
        self.state.update(self.cx, |s, cx| {
            s.run_menu_action(MenuAction::MoveItemSection { section, how }, cx)
        });
        self.settle();
    }

    /// The order a fresh start of the app would use (it reads the saved preferences).
    fn order_after_restart(&self) -> Vec<ItemSection> {
        open_state(&self.fixture).item_section_order.clone()
    }
}

/// The sections of an item without agent files.
fn default_sections() -> Vec<ItemSection> {
    without_agent_files(ItemSection::DEFAULT_ORDER.to_vec())
}

fn without_agent_files(mut sections: Vec<ItemSection>) -> Vec<ItemSection> {
    sections.retain(|s| *s != AgentFiles);
    sections
}

#[gpui::test]
fn sections_start_in_the_default_order(cx: &mut TestAppContext) {
    let r = rig(cx);
    assert_eq!(r.drawn(), default_sections());
    assert_eq!(r.drawn(), vec![Info, Abstract, Notes, Attachments, Collections, Tags, Related]);
}

#[gpui::test]
fn dropping_a_section_reorders_the_pane_and_the_order_survives_a_restart(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    // Layout-customising mode is on while sections are dragged.
    r.state.update(r.cx, |s, cx| {
        s.layout_editing = true;
        cx.notify();
    });
    r.settle();
    assert_eq!(r.drawn(), default_sections(), "turning the mode on keeps the order");

    // Tags dropped above Details.
    r.drop_on(Tags, Some(Info));
    assert_eq!(r.drawn(), vec![Tags, Info, Abstract, Notes, Attachments, Collections, Related]);

    // Details dropped on the end zone goes last.
    r.drop_on(Info, None);
    assert_eq!(r.drawn(), vec![Tags, Abstract, Notes, Attachments, Collections, Related, Info]);

    // Dropping a section on itself changes nothing.
    r.drop_on(Notes, Some(Notes));
    assert_eq!(r.drawn(), vec![Tags, Abstract, Notes, Attachments, Collections, Related, Info]);

    // The order is saved: the next start reads it back.
    assert_eq!(without_agent_files(r.order_after_restart()), r.drawn());

    // Leaving the mode keeps the new order.
    r.state.update(r.cx, |s, cx| {
        s.layout_editing = false;
        cx.notify();
    });
    r.settle();
    assert_eq!(r.drawn(), vec![Tags, Abstract, Notes, Attachments, Collections, Related, Info]);
}

#[gpui::test]
fn move_up_and_move_down_choices_reorder_without_dragging(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.menu_move(Abstract, SectionMove::Up);
    assert_eq!(r.drawn(), vec![Abstract, Info, Notes, Attachments, Collections, Tags, Related]);
    // The first section cannot move up, the last cannot move down.
    r.menu_move(Abstract, SectionMove::Up);
    assert_eq!(r.drawn()[0], Abstract);
    r.menu_move(Related, SectionMove::Down);
    assert_eq!(*r.drawn().last().unwrap(), Related);
    r.menu_move(Related, SectionMove::Up);
    assert_eq!(r.drawn(), vec![Abstract, Info, Notes, Attachments, Collections, Related, Tags]);
    assert_eq!(without_agent_files(r.order_after_restart()), r.drawn());
}

#[gpui::test]
fn resetting_puts_the_sections_back_in_the_default_order(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.drop_on(Related, Some(Info));
    r.drop_on(Notes, None);
    assert_ne!(r.drawn(), default_sections());
    assert_ne!(r.order_after_restart(), ItemSection::DEFAULT_ORDER.to_vec());

    r.state.update(r.cx, |s, cx| s.reset_item_section_order(cx));
    r.settle();
    assert_eq!(r.drawn(), default_sections());
    assert_eq!(r.order_after_restart(), ItemSection::DEFAULT_ORDER.to_vec());
}

#[gpui::test]
fn collapsed_sections_stay_collapsed_when_sections_move(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |s, cx| {
        s.collapsed_itempane_sections.insert("notes".to_owned());
        cx.notify();
    });
    r.drop_on(Notes, Some(Info));
    assert_eq!(r.drawn()[0], Notes);
    let collapsed = r.cx.read(|cx| r.state.read(cx).collapsed_itempane_sections.contains("notes"));
    assert!(collapsed, "moving a section keeps it collapsed");
}

#[gpui::test]
fn collapsed_sections_stay_collapsed_after_a_restart(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let after_restart = |r: &Rig| {
        let mut ids: Vec<String> = open_state(&r.fixture).collapsed_itempane_sections.iter().cloned().collect();
        ids.sort();
        ids
    };
    assert!(after_restart(&r).is_empty());

    // A click on a section's header collapses it.
    for section in ["ip-sec-head-info", "ip-sec-head-abstract"] {
        let header = r.cx.debug_bounds(section).unwrap_or_else(|| panic!("{section} is drawn"));
        r.cx.simulate_click(header.center(), Modifiers::default());
        r.settle();
    }
    assert_eq!(after_restart(&r), ["abstract", "info"]);

    // A click on the section's tab opens it again.
    let tab = r.cx.debug_bounds("ip-tab-abstract").expect("tab");
    r.cx.simulate_click(tab.center(), Modifiers::default());
    r.settle();
    assert_eq!(after_restart(&r), ["info"]);
}

#[gpui::test]
fn sections_shown_elsewhere_are_not_drawn_and_are_skipped_when_stepping(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |s, cx| {
        s.detached_sections = vec![Abstract, Notes];
        cx.notify();
    });
    r.settle();
    assert_eq!(r.drawn(), vec![Info, Attachments, Collections, Tags, Related]);

    // Attachments moves up one place among the sections that are shown: above Details.
    r.menu_move(Attachments, SectionMove::Up);
    assert_eq!(r.drawn(), vec![Attachments, Info, Collections, Tags, Related]);

    // A section dropped back on the pane is requested to leave its own panel.
    r.state.update(r.cx, |s, _| s.pending_section_moves.clear());
    r.drop_on(Abstract, Some(Tags));
    let pending = r.cx.read(|cx| r.state.read(cx).pending_section_moves.clone());
    assert_eq!(pending, vec![(Abstract, SectionDestination::ItemPane)]);

    // The saved order covers every section, including the ones shown elsewhere.
    let saved = r.order_after_restart();
    assert_eq!(saved.len(), ItemSection::DEFAULT_ORDER.len());
    let pos = |s: ItemSection| saved.iter().position(|x| *x == s).unwrap();
    assert!(pos(Abstract) + 1 == pos(Tags), "Abstract sits right before Tags");
}

#[gpui::test]
fn agent_files_have_a_section_of_their_own_until_the_user_switches_it_off(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let add = |r: &mut Rig, name: &str, title: &str| {
        let data = serde_json::json!({
            "itemType": "attachment", "parentItem": seed_keys::ITEM_LANCET, "linkMode": "linked_file",
            "title": title, "filename": name, "contentType": "text/markdown",
        });
        r.state.update(r.cx, |s, _| {
            let made = create_item(s.db(), data.as_object().unwrap(), Some(s.library_id), CreateItemOptions::default());
            made.unwrap().data["key"].as_str().unwrap().to_owned()
        })
    };
    let notes = add(&mut r, "AGENTS-methods.md", "Open questions");
    let other = add(&mut r, "readme.md", "AGENTS.md");
    r.state.update(r.cx, |s, cx| s.select_item(seed_keys::ITEM_NEJM.to_owned(), 1, false, false, cx));
    r.settle();
    r.select_first_item();
    let shows = |r: &mut Rig, key: &str| {
        let card: &'static str = format!("ip-att-more-{key}").leak();
        r.cx.debug_bounds(card).is_some()
    };

    let files = |r: &Rig, section: ItemSection| {
        r.cx.read(|cx| r.view.read(cx).test_files_of(section, cx))
    };
    let mut with_agent_files = default_sections();
    with_agent_files.insert(4, AgentFiles);
    assert_eq!(r.drawn(), with_agent_files);
    assert_eq!(files(&r, AgentFiles), [notes.clone()], "the file name counts, not the title");
    assert!(files(&r, Attachments).contains(&other) && !files(&r, Attachments).contains(&notes));

    // Going to the file opens the section that shows it.
    r.state.update(r.cx, |s, cx| {
        s.set_itempane_section_collapsed("agent-files", true);
        s.pending_section_jump = Some((seed_keys::ITEM_LANCET.to_owned(), "attachments".to_owned()));
        s.pending_attachment_jump = Some(notes.clone());
        cx.notify();
    });
    r.settle();
    r.settle();
    let active = r.cx.read(|cx| r.state.read(cx).active_itempane_section.clone());
    assert_eq!(active, "agent-files");
    assert!(shows(&mut r, &notes));

    // Its heading stays in view, because it is the first file there.
    assert_eq!(r.cx.read(|cx| r.view.read(cx).test_held_attachment()), None);

    // The tabs show their names only where all of them fit, which takes more room with one tab more.
    r.cx.simulate_resize(gpui::size(gpui::px(540.), gpui::px(900.)));
    r.settle();
    let names_shown = |r: &Rig| {
        let tabs = r.cx.read(|cx| r.view.read(cx).test_rendered_tab_labels());
        tabs.iter().all(|(_, name)| name.is_some())
    };
    assert!(!names_shown(&r));

    // An item without agent files has no such section.
    r.state.update(r.cx, |s, cx| s.select_item(seed_keys::ITEM_NEJM.to_owned(), 1, false, false, cx));
    r.settle();
    assert_eq!(r.drawn(), default_sections());
    assert!(names_shown(&r));

    // Moving the attachments there takes the agent files along.
    r.menu_move(Attachments, SectionMove::Down);
    r.select_first_item();
    assert_eq!(r.drawn(), vec![Info, Abstract, Notes, Collections, Attachments, AgentFiles, Tags, Related]);
    r.state.update(r.cx, |s, cx| s.reset_item_section_order(cx));

    r.state.update(r.cx, |s, cx| {
        s.agent_files_section = false;
        s.save_prefs_now();
        cx.notify();
    });
    r.settle();
    assert_eq!(r.drawn(), default_sections(), "at once");
    assert!(files(&r, Attachments).contains(&notes) && files(&r, AgentFiles).is_empty());
    assert!(!open_state(&r.fixture).agent_files_section, "saved");
}
