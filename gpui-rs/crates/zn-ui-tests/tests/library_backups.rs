//! Settings > Files & Storage > Library backups: going back to a backup, by clicking.

use gpui::{AppContext as _, IntoElement, TestAppContext, VisualTestContext, point, px, size};
use zn_base::traits::SqlBackend;
use zn_db::library_copies::{ask_restore, copy_before_sync, restore_is_asked};
use zn_gpui_app::ZincApp;
use zn_gpui_app::app::StartupError;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_settings::SettingsView;
use zn_ui_state::AppState;

/// A library with one backup, whose items were all deleted after it.
fn emptied_after_a_backup(label: &str) -> (TempLibraryFixture, i64) {
    let fixture = TempLibraryFixture::seeded(label).unwrap();
    let db = fixture.open_db().unwrap();
    let items = count(&fixture);
    assert!(items > 0);
    copy_before_sync(&db, fixture.db_path_str().unwrap(), || {}).unwrap().unwrap();
    db.execute("DELETE FROM items", &[]).unwrap();
    assert_eq!(count(&fixture), 0);
    (fixture, items)
}

fn count(fixture: &TempLibraryFixture) -> i64 {
    let rows = fixture.open_db().unwrap().query_rows("SELECT count(*) AS n FROM items", &[]).unwrap();
    rows[0].get_i64("n").unwrap()
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not shown"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn a_backup_is_restored_from_settings_after_a_question(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, items) = emptied_after_a_backup("restore-settings");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let library = fixture.db_path_str().unwrap().to_owned();
    let mut state = AppState::open(Some(library.clone()), false).unwrap();
    state.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(state.build_theme_tokens()));
    let state = cx.new(|_| state);
    state.update(cx, |s, cx| {
        s.open_settings(Some("files"), cx);
        s.settings_query = "library backups".to_owned();
    });
    let mut restart = cx.expect_restart();
    let shown = state.clone();
    let (settings, cx) = cx.add_window_view(move |_, cx| SettingsView::new(shown, cx));
    let draw = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let settings = settings.clone();
        cx.draw(point(px(0.), px(0.)), size(px(1280.), px(800.)), move |_, _| {
            settings.into_element()
        });
        cx.run_until_parked();
    };
    draw(cx);
    click(cx, "settings-restore-backup-1");
    draw(cx);
    assert!(!restore_is_asked(&library), "the first click only asks");
    click(cx, "settings-restore-confirm");
    assert!(restore_is_asked(&library));
    assert!(matches!(restart.try_recv(), Ok(Some(_))), "Zinc did not restart");

    // This program still holds the library, so nothing may be replaced yet.
    let too_early = AppState::open(Some(library.clone()), false).unwrap();
    let told = |state: &AppState, title: &str| state.toasts.iter().any(|t| t.title == title);
    assert!(told(&too_early, "This backup was not restored"));
    assert_eq!(count(&fixture), 0);
    drop(too_early);

    // The start that follows, played in a second folder that nothing holds.
    let next = TempLibraryFixture::empty("restore-next-start").unwrap();
    let next_library = next.db_path_str().unwrap().to_owned();
    let folder = |path: &str| std::path::Path::new(path).parent().unwrap().to_owned();
    let copies = cx.read(|cx| state.read(cx).library_copies(&library));
    let copy = copies.into_iter().find(|c| c.what == "Daily backup").unwrap().path;
    let copy_there = folder(&next_library).join(copy.file_name().unwrap());
    std::fs::copy(&copy, &copy_there).unwrap();
    ask_restore(&next_library, &copy_there).unwrap();
    assert!(AppState::needs_startup_upgrade(&next_library));
    let reopened = AppState::open(Some(next_library.clone()), false).unwrap();
    assert!(told(&reopened, "Your backup is back"));
    assert_eq!(count(&next), items);
    let kept = reopened.library_copies(&next_library);
    assert!(kept.iter().any(|c| c.what == "Backup before you went back to an earlier one"), "{kept:?}");
}

#[gpui::test]
fn a_library_that_cannot_be_opened_offers_its_backup(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, items) = emptied_after_a_backup("restore-damaged");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let library = fixture.db_path_str().unwrap().to_owned();
    std::fs::write(&library, vec![b'x'; 40_000]).unwrap();
    let Err(reason) = AppState::open(Some(library.clone()), false) else {
        panic!("a damaged library must not open");
    };

    let state = AppState::open(Some(":memory:".to_owned()), false).unwrap();
    cx.update(|cx| cx.set_global(state.build_theme_tokens()));
    let state = cx.new(|_| state);
    let mut restart = cx.expect_restart();
    let error = StartupError {
        title: "Zinc could not open your library",
        path: library.clone(),
        reason: reason.to_string(),
        offer_backup: true,
    };
    let (_app, cx) = cx.add_window_view(move |_, cx| {
        let mut app = ZincApp::new(state, cx);
        app.show_startup_error(error, cx);
        app
    });
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.run_until_parked();
    click(cx, "startup-error-restore");
    assert!(matches!(restart.try_recv(), Ok(Some(_))), "Zinc did not restart");

    drop(AppState::open(Some(library), false).unwrap());
    assert_eq!(count(&fixture), items);
}

#[gpui::test]
fn the_backups_before_a_sync_are_turned_off_after_a_question(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, _) = emptied_after_a_backup("backups-off");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let library = fixture.db_path_str().unwrap().to_owned();
    let mut state = AppState::open(Some(library.clone()), false).unwrap();
    state.suppress_startup_connector_prompt();
    cx.update(|cx| {
        cx.set_global(state.build_theme_tokens());
        ZincApp::init_chat_theme_for_test(cx);
    });
    let state = cx.new(|_| state);
    state.update(cx, |s, cx| {
        s.open_settings(Some("files"), cx);
        s.settings_query = "library backups".to_owned();
    });
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.run_until_parked();
    let pass = |cx: &mut VisualTestContext, seconds: u64| {
        for _ in 0..seconds {
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
        }
    };
    let is_on = |cx: &mut VisualTestContext| cx.read(|cx| state.read(cx).backs_up_before_sync());
    let before_sync = |cx: &mut VisualTestContext| {
        let copies = cx.read(|cx| state.read(cx).library_copies(&library));
        copies.iter().filter(|c| c.before_sync).count()
    };
    let warning = |cx: &mut VisualTestContext| {
        cx.read(|cx| state.read(cx).first_sync_warning(zn_ui_state::SyncPartner::LocalZotero))
    };
    assert!(is_on(cx));
    assert!(warning(cx).contains("Zinc copies its library first"));
    assert!(cx.debug_bounds("settings-backup-own-script").is_some());

    let excludes = |cx: &mut VisualTestContext| cx.read(|cx| state.read(cx).backups_exclude_cache_data());
    click(cx, "settings-backup-exclude-cache");
    click(cx, "backup-change-cancel");
    click(cx, "settings-backup-exclude-cache");
    assert!(cx.debug_bounds("backup-change-own").is_none(), "Zinc still makes its daily backup");
    pass(cx, 4);
    click(cx, "backup-change-confirm");
    assert!(!excludes(cx), "4 seconds are too early");
    pass(cx, 1);
    click(cx, "backup-change-confirm");
    assert!(excludes(cx) && is_on(cx));
    assert!(cx.debug_bounds("backup-change-confirm").is_none());
    click(cx, "settings-backup-exclude-cache");
    assert!(!excludes(cx), "complete backups again, without a question");

    click(cx, "settings-backup-before-sync");
    click(cx, "backup-change-own");
    click(cx, "backup-change-delete");
    click(cx, "backup-change-cancel");
    assert!(is_on(cx), "cancelled at once");
    assert!(cx.debug_bounds("backup-change-confirm").is_none());
    pass(cx, 5);
    click(cx, "settings-backup-before-sync");
    pass(cx, 5);
    click(cx, "backup-change-confirm");
    assert!(is_on(cx), "the button needs the tick, and the one before Cancel was forgotten");
    click(cx, "backup-change-cancel");
    click(cx, "settings-backup-before-sync");
    click(cx, "backup-change-own");
    pass(cx, 4);
    click(cx, "backup-change-confirm");
    cx.simulate_keystrokes("enter");
    assert!(is_on(cx), "4 seconds are too early, and the time before the dialog does not count");
    pass(cx, 1);
    cx.simulate_keystrokes("enter");
    assert!(is_on(cx), "only the button turns them off");
    click(cx, "backup-change-confirm");
    assert!(!is_on(cx));
    assert!(cx.debug_bounds("backup-change-confirm").is_none());
    assert!(cx.debug_bounds("settings-backup-exclude-cache").is_none(), "it concerns these backups only");
    assert!(cx.debug_bounds("settings-backup-own-script").is_some(), "the command is there in any case");
    assert_eq!(before_sync(cx), 1, "the box ticked before Cancel was forgotten");
    assert!(warning(cx).contains("Zinc makes no copy of it first"));
    let for_zotero_org = cx.read(|cx| state.read(cx).first_sync_warning(zn_ui_state::SyncPartner::ZoteroOrg));
    assert!(for_zotero_org.contains("Zinc makes no copy of it first"));

    // On again at once, and off with the other box ticked.
    click(cx, "settings-backup-before-sync");
    assert!(is_on(cx));
    click(cx, "settings-backup-before-sync");
    click(cx, "backup-change-own");
    click(cx, "backup-change-delete");
    pass(cx, 5);
    click(cx, "backup-change-confirm");
    for _ in 0..200 {
        if before_sync(cx) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert_eq!(before_sync(cx), 0);
    assert!(!is_on(cx));
}
