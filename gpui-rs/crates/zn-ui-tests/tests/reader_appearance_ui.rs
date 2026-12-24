//! Settings > Reader > Page appearance and the PDFs that are already open.

use std::time::Duration;

use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px, size};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf};
use zn_ui_reader::session_and_ops::{load_reader_session, save_reader_session};
use zn_ui_reader::{PageAppearance, ReaderSession, ReaderView};
use zn_ui_state::AppState;

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
}

#[gpui::test]
fn page_appearance_in_settings_changes_open_documents(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("reader-appearance-live").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let pdf = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());
    let st = state.clone();
    let (reader, cx) = cx.add_window_view(move |_, cx| {
        ReaderView::new("ATT-LOOK".into(), "Sample Article".into(), pdf, st, cx)
    });
    cx.simulate_resize(size(px(1300.), px(900.)));
    for _ in 0..50 {
        cx.run_until_parked();
        if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    reader.update(cx, |v, cx| v.set_reading_view(false, cx));
    draw(cx);
    let appearance =
        |cx: &VisualTestContext| cx.read(|cx| reader.read(cx).appearance_for_test());
    let set_default = |cx: &mut VisualTestContext, value: &str| {
        state.update(cx, |st, cx| {
            st.reader_appearance = value.to_owned();
            cx.notify();
        });
        draw(cx);
    };

    assert_eq!(appearance(cx), PageAppearance::Normal);
    set_default(cx, "dark");
    assert_eq!(appearance(cx), PageAppearance::Dark);

    // A choice made in the toolbar holds for this document until the setting changes again.
    let toggle = cx.debug_bounds("reader-appearance").expect("toolbar button");
    cx.simulate_click(toggle.center(), Modifiers::default());
    draw(cx);
    assert_eq!(appearance(cx), PageAppearance::Sepia);
    state.update(cx, |_, cx| cx.notify());
    draw(cx);
    assert_eq!(appearance(cx), PageAppearance::Sepia);
    set_default(cx, "normal");
    assert_eq!(appearance(cx), PageAppearance::Normal);
}

#[gpui::test]
fn a_document_that_did_not_load_keeps_its_saved_place(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("reader-unloaded-place").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let place = ReaderSession {
        current_page: 79,
        scroll_y: 1234.0,
        page_rotations: vec![(2, 90)],
        ..ReaderSession::default()
    };
    save_reader_session("ATT-UNLOADED", &place);
    let missing = std::env::temp_dir().join("zinc-no-such-document.pdf");
    let st = state.clone();
    let (reader, cx) = cx.add_window_view(move |_, cx| {
        let path = Some(missing.to_string_lossy().into_owned());
        ReaderView::new("ATT-UNLOADED".into(), "Missing".into(), path, st, cx)
    });
    draw(cx);
    state.update(cx, |st, cx| {
        st.reader_appearance = "dark".to_owned();
        cx.notify();
    });
    draw(cx);
    let saved = || {
        let s = load_reader_session("ATT-UNLOADED").expect("saved session");
        (s.current_page, s.scroll_y, s.page_rotations)
    };
    assert_eq!(saved(), (79, 1234.0, vec![(2, 90)]), "after a change in Settings");
    cx.update(|window, _| window.remove_window());
    let closed = reader.downgrade();
    drop(reader);
    state.update(cx, |_, cx| cx.notify()); // closed views are released with the next update
    cx.run_until_parked();
    assert!(closed.upgrade().is_none(), "the document is closed");
    assert_eq!(saved(), (79, 1234.0, vec![(2, 90)]), "after closing the tab");
}
