//! The citation preview in Settings and Copy Citation format in the background: the UI thread
//! returns at once with a "formatting" state, the result lands later, outdated results are
//! dropped, and with "compare all" off only the chosen engine runs.

use gpui::{AppContext as _, Entity, TestAppContext};
use zn_ui_settings::SettingsView;
use zn_ui_state::{AppState, CiteEngine, CitePreviewResult};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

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
        assert!(out.citation.contains("Borakati"), "{}", out.citation);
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
            engine: zn_cite_runtime::CiteRuntimeEngine::Hayagriva,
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
    assert!(active_citation(cx, &r.state).contains("Borakati"));

    select(cx, &r.state, seed_keys::ITEM_GPU);
    cx.run_until_parked();
    let citation = active_citation(cx, &r.state);
    assert!(citation.contains("Sobo"), "preview should follow the selection, got {citation}");
}

#[gpui::test]
fn copy_citation_writes_the_clipboard_once_formatting_finishes(cx: &mut TestAppContext) {
    let r = rig(cx, false);
    r.state
        .update(cx, |s, cx| s.copy_citation(seed_keys::ITEM_LANCET, false, cx));
    assert!(
        cx.read(|cx| r.state.read(cx).toasts.is_empty()),
        "nothing is copied before formatting finishes"
    );

    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("clipboard text");
    assert!(copied.contains("Borakati"), "{copied}");
    cx.read(|cx| {
        let toasts = &r.state.read(cx).toasts;
        assert_eq!(toasts.last().map(|t| t.title.as_str()), Some("Copied citation"));
    });
}
