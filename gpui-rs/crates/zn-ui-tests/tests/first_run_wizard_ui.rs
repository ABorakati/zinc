//! Headless GPUI UI tests for the 5-step First-Run Onboarding Wizard:
//! Step 1 (Library & Import) → Step 2 (Citation Engine) → Step 3 (Web & Word Connectors)
//! → Step 4 (AI) → Step 5 (Sync & Sign In) → Finish.

use std::fs;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};
use zn_ui_chrome::{FirstRunStep, OverlayHostView};
use zn_ui_state::{ActiveDialog, AppState, CiteEngine};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::bind_text_input_keys;

fn open_first_run_state(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
) -> (Entity<AppState>, EnvIsolationGuard) {
    let env = EnvIsolationGuard::enter(Some(fixture));
    let mut app_state =
        AppState::open_fast(Some(":memory:".to_owned()), false).expect("open empty first-run state");
    app_state.open_dialog = Some(ActiveDialog::FirstRun);
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    (state, env)
}

fn draw_view<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
) {
    let v = view.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
        v.into_element()
    });
    vcx.run_until_parked();
}

fn click_selector<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    selector: &'static str,
    w: f32,
    h: f32,
) {
    draw_view(vcx, view, w, h);
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected element `{selector}` to be rendered"));
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    draw_view(vcx, view, w, h);
}

#[gpui::test]
fn first_run_wizard_walks_through_all_five_steps_and_persists_engine(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("first-run-wizard-5-steps").expect("fixture");
    let (state, _env) = open_first_run_state(cx, &fixture);
    let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));

    // Step 1: Library & Import
    draw_view(vcx, &overlay, 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Library
    );
    for sel in [
        "first-run-badge",
        "first-run-create",
        "first-run-open-existing",
        "first-run-import",
        "first-run-import-other",
        "first-run-demo",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "Step 1 must render `{sel}`"
        );
    }

    // Create a new library → advances to Step 2 (Citation Engine) while keeping wizard open
    click_selector(vcx, &overlay, "first-run-create", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::CitationEngine
    );
    assert!(matches!(
        state.read_with(vcx, |s, _| s.open_dialog.clone()),
        Some(ActiveDialog::FirstRun)
    ));
    for sel in [
        "first-run-engine-citeproc-rs",
        "first-run-engine-citeproc-js",
        "first-run-engine-hayagriva",
        "first-run-next",
        "first-run-skip",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "Step 2 must render `{sel}`"
        );
    }

    // Switching citation engine cards updates AppState immediately
    click_selector(vcx, &overlay, "first-run-engine-hayagriva", 1200., 860.);
    assert_eq!(
        state.read_with(vcx, |s, _| s.cite_engine),
        CiteEngine::Hayagriva
    );
    click_selector(vcx, &overlay, "first-run-engine-citeproc-rs", 1200., 860.);
    assert_eq!(
        state.read_with(vcx, |s, _| s.cite_engine),
        CiteEngine::CiteprocRs
    );

    // Step 3: Browser & Word Processor Connectors
    click_selector(vcx, &overlay, "first-run-next", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Connectors
    );
    for sel in [
        "first-run-connector-browser",
        "first-run-connector-word",
        "first-run-connector-libreoffice",
        "first-run-connector-universal",
        "first-run-get-extension",
        "first-run-next",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "Step 3 must render `{sel}`"
        );
    }

    // Step 4: AI (Optional). AI Chat stays off until it is turned on here.
    click_selector(vcx, &overlay, "first-run-next", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Ai
    );
    assert!(vcx.debug_bounds("first-run-connector-ai").is_some());
    assert!(!state.read_with(vcx, |s, _| s.ai_chat.enabled));
    click_selector(vcx, &overlay, "first-run-ai-chat", 1200., 860.);
    assert!(state.read_with(vcx, |s, _| s.ai_chat.enabled));
    click_selector(vcx, &overlay, "first-run-ai-chat", 1200., 860.);
    assert!(!state.read_with(vcx, |s, _| s.ai_chat.enabled));
    click_selector(vcx, &overlay, "first-run-ai-chat", 1200., 860.);

    // Step 5: Sync & Sign In (Optional)
    click_selector(vcx, &overlay, "first-run-next", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Sync
    );
    for sel in [
        "first-run-sync-zotero",
        "first-run-sync-local",
        "first-run-zotero-oauth",
        "first-run-zotero-keys",
        "first-run-zotero-connect",
        "first-run-finish",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "Step 5 must render `{sel}`"
        );
    }

    // Finish closes the wizard and opens the configured library
    click_selector(vcx, &overlay, "first-run-finish", 1200., 860.);
    assert!(
        state.read_with(vcx, |s, _| s.open_dialog.is_none()),
        "Finish must close the first-run wizard"
    );
    assert!(
        state.read_with(vcx, |s, _| s.ai_chat.enabled),
        "the choice for AI Chat must stay after setup"
    );
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Library
    );
}

#[gpui::test]
fn first_run_wizard_skip_button_opens_library_from_step_two(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("first-run-wizard-skip").expect("fixture");
    let (state, _env) = open_first_run_state(cx, &fixture);
    let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));

    click_selector(vcx, &overlay, "first-run-create", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::CitationEngine
    );
    click_selector(vcx, &overlay, "first-run-skip", 1200., 860.);
    assert!(
        state.read_with(vcx, |s, _| s.open_dialog.is_none()),
        "Skip & open library must close the wizard immediately"
    );
}

#[gpui::test]
fn first_run_import_reference_file_creates_library_and_imports_bibtex(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("first-run-import-other-bib").expect("fixture");
    let (state, _env) = open_first_run_state(cx, &fixture);
    let bib_path = fixture.dir.join("onboarding.bib");
    fs::write(
        &bib_path,
        "@article{curie1898,\n  author = {Curie, Marie},\n  title = {Rayons emis par les composes de l'uranium},\n  journal = {Comptes Rendus},\n  year = {1898}\n}\n",
    )
    .expect("write bib fixture");

    let path_str = bib_path.to_string_lossy().into_owned();
    let res = state.update(cx, |st, cx| {
        st.import_reference_file_first_run(&path_str, cx)
    });
    assert!(res.is_ok(), "import_reference_file_first_run failed: {res:?}");
    cx.run_until_parked();

    let titles: Vec<String> = state.read_with(cx, |st, _| {
        st.items.iter().map(|i| i.title.clone()).collect()
    });
    assert!(
        titles
            .iter()
            .any(|t| t.contains("Rayons emis par les composes")),
        "expected imported BibTeX article in fresh library, got {titles:?}"
    );
}

#[gpui::test]
fn first_run_ai_skill_button_adds_and_removes_in_temp_home(cx: &mut TestAppContext) {
    use zn_engine_ctl::ai_skill::{AiSkill, SkillPlace};
    use zn_engine_ctl::terminal_command::BundledCommand;

    let fixture = TempLibraryFixture::empty("first-run-ai-skill").expect("fixture");
    let temp_home = fixture.dir.join("fake-home");
    fs::create_dir_all(&temp_home).expect("create fake home");
    let fake_zinc = fixture.dir.join("bin").join("zinc.exe");

    let (state, _env) = open_first_run_state(cx, &fixture);
    let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));

    // Step 1 → Step 2 (creates a new library, replacing AppState)
    click_selector(vcx, &overlay, "first-run-create", 1200., 860.);
    state.update(vcx, |st, _| {
        st.ai_skill_test_place = Some(SkillPlace::new(
            temp_home.clone(),
            BundledCommand::Direct(fake_zinc.clone()),
        ));
    });
    // Step 2 → Step 3 → Step 4 (AI, which probes the AI skill status)
    click_selector(vcx, &overlay, "first-run-next", 1200., 860.);
    click_selector(vcx, &overlay, "first-run-next", 1200., 860.);
    assert_eq!(
        overlay.read_with(vcx, |o, _| o.first_run_step()),
        FirstRunStep::Ai
    );
    draw_view(vcx, &overlay, 1200., 960.);

    // Off by default: neither skill file exists until clicked.
    let claude_skill = temp_home
        .join(".claude")
        .join("skills")
        .join("zinc")
        .join("SKILL.md");
    let agents_skill = temp_home
        .join(".agents")
        .join("skills")
        .join("zinc")
        .join("SKILL.md");
    assert_eq!(state.read_with(vcx, |s, _| s.ai_skill), AiSkill::Off);
    assert!(!claude_skill.exists());
    assert!(!agents_skill.exists());

    // Click "Add AI Skill" on Step 4 → installs both files in temp home.
    click_selector(vcx, &overlay, "first-run-ai-skill", 1200., 960.);
    assert_eq!(state.read_with(vcx, |s, _| s.ai_skill), AiSkill::On);
    assert!(claude_skill.is_file());
    assert!(agents_skill.is_file());
    let installed = fs::read_to_string(&claude_skill).expect("read installed skill");
    assert!(installed.contains(&fake_zinc.to_string_lossy().into_owned()));

    // Click "Remove AI Skill" → removes both files and empty `zinc` folders.
    click_selector(vcx, &overlay, "first-run-ai-skill", 1200., 960.);
    assert_eq!(state.read_with(vcx, |s, _| s.ai_skill), AiSkill::Off);
    assert!(!claude_skill.exists());
    assert!(!agents_skill.exists());
    assert!(!claude_skill.parent().unwrap().exists());
    assert!(!agents_skill.parent().unwrap().exists());
}
