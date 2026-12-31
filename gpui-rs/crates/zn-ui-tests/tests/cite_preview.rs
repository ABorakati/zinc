//! The citation preview in Settings and Copy Citation format in the background: the UI thread
//! returns at once with a "formatting" state, the result lands later, outdated results are
//! dropped, and with "compare all" off only the chosen engine runs.

use std::sync::{Arc, Mutex};

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext, point, px, size,
};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_settings::SettingsView;
use zn_ui_state::{AppState, CiteEngine, CitePreviewResult, ExtraAction, GroupBy, MenuAction, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

struct Rig {
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig(cx: &mut TestAppContext, compare_all: bool) -> Rig {
    let fixture = TempLibraryFixture::seeded("cite-preview").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    // Hayagriva is built in, so the test needs no citeproc-js bundle on disk.
    app_state.cite_engine = CiteEngine::Hayagriva;
    app_state.cite_style = "apa".into();
    app_state.cite_preview_compare_all = compare_all;
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    Rig { state, _fixture: fixture, _env: env }
}

fn select(cx: &mut TestAppContext, state: &Entity<AppState>, key: &str) {
    state.update(cx, |s, cx| {
        let idx = s.items.iter().position(|it| it.key == key).unwrap_or(0);
        s.select_item(key.to_owned(), idx, false, false, cx);
    });
}

fn active_citation(cx: &mut TestAppContext, state: &Entity<AppState>) -> String {
    cx.read(|cx| {
        state
            .read(cx)
            .cite_preview_active
            .as_ref()
            .map(|o| o.citation.clone())
            .unwrap_or_default()
    })
}

#[gpui::test]
fn opening_citation_settings_formats_in_the_background(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    select(cx, &r.state, seed_keys::ITEM_LANCET);
    r.state.update(cx, |s, cx| s.open_settings(Some("cite"), cx));

    // The call returned before any formatting happened.
    cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(s.cite_preview_pending, "preview should be pending right after opening");
        assert!(s.cite_preview_active.is_none(), "no result can exist yet");
    });

    cx.run_until_parked();
    cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(!s.cite_preview_pending);
        let out = s.cite_preview_active.as_ref().expect("preview result");
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(out.citation.contains("Patel"), "{}", out.citation);
        assert!(!out.bibliography.is_empty());
        // Compare off: only the chosen engine ran.
        assert!(s.cite_preview_comparison.is_none(), "compare off must run one engine");
    });
}

#[gpui::test]
fn compare_all_runs_three_engines_and_turning_it_off_reuses_the_result(cx: &mut TestAppContext) {
    let r = rig(cx, true);
    r.state.update(cx, |s, cx| s.open_settings(Some("cite"), cx));
    cx.run_until_parked();
    let generation = cx.read(|cx| {
        let s = r.state.read(cx);
        let cmp = s.cite_preview_comparison.as_ref().expect("three-engine comparison");
        assert_eq!(s.cite_preview_active.as_ref(), Some(&cmp.hayagriva));
        s.cite_preview_generation()
    });

    // Switching to a single engine needs no new run: the three-engine result covers it.
    r.state.update(cx, |s, cx| {
        s.cite_preview_compare_all = false;
        s.ensure_cite_preview(cx);
    });
    cx.read(|cx| {
        let s = r.state.read(cx);
        assert!(!s.cite_preview_pending);
        assert_eq!(s.cite_preview_generation(), generation);
    });
}

#[gpui::test(iterations = 8)]
fn an_outdated_preview_never_replaces_a_newer_one(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    select(cx, &r.state, seed_keys::ITEM_LANCET);
    let first = r.state.update(cx, |s, cx| {
        s.refresh_cite_preview(cx);
        s.cite_preview_generation()
    });
    select(cx, &r.state, seed_keys::ITEM_GPU);
    r.state.update(cx, |s, cx| s.refresh_cite_preview(cx));

    // A result for the first request arriving now is ignored.
    let stale = CitePreviewResult {
        active: zn_cite_runtime::EnginePreviewOutput {
            engine: zn_cite_format::CiteRuntimeEngine::Hayagriva,
            label: "Hayagriva".into(),
            citation: "(stale)".into(),
            bibliography: String::new(),
            elapsed_ms: 0,
            error: None,
            matches_js: None,
        },
        comparison: None,
    };
    let applied = r.state.update(cx, |s, cx| s.apply_cite_preview(first, stale, cx));
    assert!(!applied, "a result for an older request must be dropped");
    assert!(cx.read(|cx| r.state.read(cx).cite_preview_pending));

    // Whatever order the two background jobs finish in, the newer item wins.
    cx.run_until_parked();
    let citation = active_citation(cx, &r.state);
    assert!(citation.contains("Sobo"), "expected the second item, got {citation}");
    assert!(!cx.read(|cx| r.state.read(cx).cite_preview_pending));
}

#[gpui::test]
fn preview_follows_the_selected_item_while_settings_show_citations(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    let state = r.state.clone();
    let _settings = cx.update(|cx| cx.new(|cx| SettingsView::new(state, cx)));
    select(cx, &r.state, seed_keys::ITEM_LANCET);
    r.state.update(cx, |s, cx| s.open_settings(Some("cite"), cx));
    cx.run_until_parked();
    assert!(active_citation(cx, &r.state).contains("Patel"));

    select(cx, &r.state, seed_keys::ITEM_GPU);
    cx.run_until_parked();
    let citation = active_citation(cx, &r.state);
    assert!(citation.contains("Sobo"), "preview should follow the selection, got {citation}");
}

#[gpui::test]
fn library_copies_are_formatted_and_plain_together(cx: &mut TestAppContext) {
    type Copies = Arc<Mutex<Vec<(String, Option<String>)>>>;
    for engine in [CiteEngine::CiteprocRs, CiteEngine::Hayagriva] {
        let r = rig(cx, false);
        let copies = Copies::default();
        let sink = Arc::clone(&copies);
        r.state.update(cx, |s, _| {
            s.cite_engine = engine;
            s.set_rich_clipboard_writer(Arc::new(move |plain, html| {
                sink.lock().unwrap().push((plain.to_owned(), html.map(str::to_owned)));
                true
            }));
        });

        r.state.update(cx, |s, cx| s.copy_citation(seed_keys::ITEM_LANCET, false, cx));
        cx.run_until_parked();
        let (plain, html) = copies.lock().unwrap().pop().expect("citation copied");
        assert!(plain.contains("Patel") && !plain.contains('<'), "{engine:?}: {plain}");
        let html = html.expect("a citation is copied with its formatted text");
        assert_eq!(html.matches("<a ").count(), 1, "{engine:?}: {html}");
        let href = html.split('"').nth(1).unwrap_or_default();
        let cited = zn_doc_cite::decode_zn_cite_href(href).expect("a refreshable link");
        assert_eq!(cited[0].id, seed_keys::ITEM_LANCET);
        assert_ne!(cited[0].citekey, seed_keys::ITEM_LANCET, "the link names the citation key");

        r.state.update(cx, |s, cx| s.copy_citation(seed_keys::ITEM_LANCET, true, cx));
        cx.run_until_parked();
        let (plain, html) = copies.lock().unwrap().pop().expect("bibliography copied");
        assert!(plain.contains("Patel") && !plain.contains("<i>"), "{engine:?}: {plain}");
        let html = html.expect("a reference list is copied with its formatted text");
        assert!(html.contains("Patel") && !html.contains("#zn-cite:"), "{engine:?}: {html}");
        assert!(copies.lock().unwrap().is_empty(), "each copy is written once");
        assert!(
            cx.read_from_clipboard().is_none(),
            "a second, plain-text copy would replace the rich one"
        );
    }
}

#[gpui::test]
fn copied_citation_keys_have_no_formatted_text(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    let formatted = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&formatted);
    r.state.update(cx, |s, cx| {
        s.set_rich_clipboard_writer(Arc::new(move |_, html| {
            *sink.lock().unwrap() = html.map(str::to_owned);
            false
        }));
        s.copy_citation_keys(&[seed_keys::ITEM_LANCET.to_owned()], cx);
    });
    cx.run_until_parked();
    assert_eq!(*formatted.lock().unwrap(), None);
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).expect("a citation key");
    assert!(copied.to_lowercase().contains("patel"), "{copied}");
}

#[gpui::test]
fn copy_citation_writes_the_clipboard_once_formatting_finishes(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    r.state
        .update(cx, |s, cx| s.copy_citation(seed_keys::ITEM_LANCET, false, cx));
    assert!(cx.read_from_clipboard().is_none(), "nothing is copied before formatting finishes");

    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("clipboard text");
    assert!(copied.contains("Patel"), "{copied}");
    assert!(cx.read(|cx| r.state.read(cx).toasts.is_empty()), "copying says nothing");
}

/// Draws `view`, clicks `button` and gives the text on the clipboard.
fn copied_by<V: Render>(cx: &mut VisualTestContext, view: &Entity<V>, button: &'static str) -> String {
    let area = size(px(900.), px(900.));
    cx.simulate_resize(area);
    // The list measures its rows first and draws them after that.
    for _ in 0..3 {
        cx.run_until_parked();
        let drawn = view.clone();
        cx.draw(point(px(0.), px(0.)), area, move |_, _| drawn.into_element());
    }
    let place = cx.debug_bounds(button).unwrap_or_else(|| panic!("no {button}")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
    cx.read_from_clipboard().and_then(|c| c.text()).expect("clipboard text")
}

#[gpui::test]
fn copy_reference_buttons_copy_the_full_reference(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    let title = r.state.update(cx, |s, _| {
        // In a numbered style, the short form of one paper is always "1".
        s.cite_style = "vancouver".into();
        s.view_mode = ViewMode::Cards;
        s.group_by = GroupBy::None;
        s.items.retain(|item| item.key == seed_keys::ITEM_LANCET);
        s.items[0].title.clone()
    });
    select(cx, &r.state, seed_keys::ITEM_LANCET);
    let start = title.split(' ').take(2).collect::<Vec<_>>().join(" ");

    let state = r.state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(state, cx));
    let copied = copied_by(vcx, &list, "card-cite-0");
    assert!(copied.contains("Patel") && copied.contains(&start), "{copied}");
    assert!(!copied.starts_with('1'), "a single reference has no number: {copied}");

    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    let state = r.state.clone();
    let (pane, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(state, cx));
    let copied = copied_by(vcx, &pane, "ip-action-cite");
    assert!(copied.contains("Patel") && copied.contains(&start), "{copied}");
    assert!(!copied.starts_with('1'), "a single reference has no number: {copied}");

    // "Create Bibliography from Items…" makes a list, so it keeps the numbers of the style.
    r.state.update(vcx, |s, cx| {
        let keys = vec![seed_keys::ITEM_LANCET.to_owned()];
        s.run_menu_action(MenuAction::Extra(ExtraAction::CreateBibliography(keys)), cx);
    });
    vcx.run_until_parked();
    let list = vcx.read_from_clipboard().and_then(|c| c.text()).expect("clipboard text");
    assert!(list.starts_with('1') && list.ends_with(&copied), "{list}");
}
