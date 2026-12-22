//! Settings > Citations: previewing a style from the list without installing it, and the plain
//! sentences and layout rules of the preview panel.
//!
//! No network: the style download is replaced by a stub fetcher (`AppState::set_style_fetcher`)
//! that hands out bundled CSL files. The two-column layout is checked through its pure
//! breakpoint functions, because element bounds are not available in the headless test window.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use zn_cite_runtime::{resolve_repo_preview_xml, resolve_style_xml};
use zn_cite_format::CiteRuntimeEngine;
use zn_ui_state::{
    cite_columns_for_pane, cite_preview_column_width, format_duration_ms, settings_pane_width,
    speed_vs_citeproc_js, timing_sentence, AppState, CiteColumns, CiteEngine, CitePreviewSample,
    OnlineStylePreviewStatus, StyleFetcher, CITE_PREVIEW_MIN_PX, CITE_SIDE_BY_SIDE_MIN_PANE_PX,
    SETTINGS_NAV_WIDTH_PX, SPEED_SAMPLE_NOTE,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

type Calls = Arc<Mutex<Vec<String>>>;

struct Rig {
    state: Entity<AppState>,
    calls: Calls,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// A fetcher that records every id it is asked for and answers with a bundled style: ids that
/// start with `ieee` give IEEE, ids starting with `nature` give Nature, `broken` fails.
fn stub_fetcher(calls: &Calls) -> StyleFetcher {
    let calls = Arc::clone(calls);
    Arc::new(move |id: &str| {
        calls.lock().unwrap().push(id.to_owned());
        if id.starts_with("broken") {
            return Err(format!(
                "Could not download style '{id}' from zotero.org: connection refused"
            ));
        }
        let bundled = if id.starts_with("nature") {
            "nature"
        } else {
            "ieee"
        };
        resolve_style_xml(bundled).ok_or_else(|| format!("no bundled style {bundled}"))
    })
}

fn rig(cx: &mut TestAppContext) -> Rig {
    let fixture = TempLibraryFixture::seeded("style-preview").expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    // Hayagriva is built in, so the test needs no citeproc-js bundle on disk.
    app_state.cite_engine = CiteEngine::Hayagriva;
    app_state.cite_style = "apa".into();
    app_state.cite_preview_compare_all = false;
    let calls: Calls = Arc::default();
    app_state.set_style_fetcher(stub_fetcher(&calls));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    Rig {
        state,
        calls,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig {
    fn select(&self, cx: &mut TestAppContext, id: &str, installed: bool) {
        let (id, title) = (id.to_owned(), format!("Title of {id}"));
        self.state
            .update(cx, |s, cx| s.select_style_preview(id, title, installed, cx));
    }

    /// Let the tasks start (the pause timer is created when its task is first polled), wait out
    /// the pause, then let the download and formatting finish.
    fn settle(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
    }

    fn status(&self, cx: &mut TestAppContext) -> Option<(String, OnlineStylePreviewStatus)> {
        cx.read(|cx| {
            self.state
                .read(cx)
                .selected_style_preview()
                .map(|p| (p.id.clone(), p.status.clone()))
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[gpui::test]
fn selecting_an_online_style_previews_it_without_installing(cx: &mut TestAppContext) {
    let r = rig(cx);
    r.select(cx, "ieee-online-only", false);

    // The click returned at once: "Loading preview…" is showing and nothing was downloaded yet
    // (the download waits out a short pause).
    cx.run_until_parked();
    let (_, status) = r.status(cx).expect("a selection");
    assert_eq!(status, OnlineStylePreviewStatus::Loading);
    assert!(
        r.calls().is_empty(),
        "no download before the pause ends: {:?}",
        r.calls()
    );

    r.settle(cx);
    assert_eq!(r.calls(), vec!["ieee-online-only".to_owned()]);
    let (id, status) = r.status(cx).expect("a selection");
    assert_eq!(id, "ieee-online-only");
    let OnlineStylePreviewStatus::Ready(out) = status else {
        panic!("expected a finished preview, got {status:?}");
    };
    assert!(out.error.is_none(), "{:?}", out.error);
    // A numeric style: the citation is a number, not the authors' names (APA would name them).
    assert!(
        out.citation.contains('1') && !out.citation.contains("Patel"),
        "numeric style, got {}",
        out.citation
    );
    assert!(
        out.bibliography.contains("Patel"),
        "{}",
        out.bibliography
    );

    // Previewing changed nothing: the style in use is still APA and nothing was installed.
    cx.read(|cx| assert_eq!(r.state.read(cx).cite_style, "apa"));
    assert!(
        !zn_cite_runtime::user_styles_dir()
            .join("ieee-online-only.csl")
            .exists(),
        "a preview must not install the style"
    );
}

#[gpui::test]
fn a_newer_selection_supersedes_an_older_pending_one(cx: &mut TestAppContext) {
    let r = rig(cx);
    r.select(cx, "ieee-first", false);
    let first = cx.read(|cx| r.state.read(cx).style_preview_generation());
    r.select(cx, "nature-second", false);

    r.settle(cx);
    // The first selection never started a download: its pause was cut short by the second.
    assert_eq!(
        r.calls(),
        vec!["nature-second".to_owned()],
        "only the latest is downloaded"
    );
    let (id, status) = r.status(cx).expect("a selection");
    assert_eq!(id, "nature-second");
    assert!(
        matches!(status, OnlineStylePreviewStatus::Ready(_)),
        "{status:?}"
    );

    // A result for the older request that arrives late is dropped.
    let applied = r.state.update(cx, |s, cx| {
        s.apply_style_preview(first, OnlineStylePreviewStatus::Failed("stale".into()), cx)
    });
    assert!(!applied, "an outdated result must be ignored");
    let (id, status) = r.status(cx).expect("a selection");
    assert_eq!(id, "nature-second");
    assert!(
        matches!(status, OnlineStylePreviewStatus::Ready(_)),
        "{status:?}"
    );
}

#[gpui::test]
fn selecting_again_after_a_download_finished_replaces_its_result(cx: &mut TestAppContext) {
    let r = rig(cx);
    r.select(cx, "ieee-a", false);
    r.settle(cx);
    let first = cx.read(|cx| r.state.read(cx).style_preview_generation());
    assert!(matches!(
        r.status(cx).unwrap().1,
        OnlineStylePreviewStatus::Ready(_)
    ));

    r.select(cx, "nature-b", false);
    let (id, status) = r.status(cx).expect("a selection");
    assert_eq!(id, "nature-b");
    assert_eq!(
        status,
        OnlineStylePreviewStatus::Loading,
        "the old style's text is gone"
    );
    assert!(!r.state.update(cx, |s, cx| {
        s.apply_style_preview(first, OnlineStylePreviewStatus::Failed("stale".into()), cx)
    }));

    r.settle(cx);
    assert_eq!(r.calls(), vec!["ieee-a".to_owned(), "nature-b".to_owned()]);
    assert!(matches!(
        r.status(cx).unwrap().1,
        OnlineStylePreviewStatus::Ready(_)
    ));
}

#[gpui::test]
fn a_failed_download_shows_the_error_and_selecting_again_retries(cx: &mut TestAppContext) {
    let r = rig(cx);
    r.select(cx, "broken-style", false);
    r.settle(cx);
    let (_, status) = r.status(cx).expect("a selection");
    assert_eq!(
        status,
        OnlineStylePreviewStatus::Failed(
            "Could not download style 'broken-style' from zotero.org: connection refused".into()
        )
    );

    // Clicking the same row again after a failure tries again (here the stub now works).
    let calls = Arc::clone(&r.calls);
    r.state.update(cx, |s, _| {
        let fetch = stub_fetcher(&calls);
        s.set_style_fetcher(Arc::new(move |_id: &str| fetch("ieee-retry")));
    });
    r.select(cx, "broken-style", false);
    r.settle(cx);
    assert!(
        matches!(r.status(cx).unwrap().1, OnlineStylePreviewStatus::Ready(_)),
        "{:?}",
        r.status(cx)
    );
}

#[gpui::test]
fn an_installed_style_is_previewed_without_any_download(cx: &mut TestAppContext) {
    let r = rig(cx);
    r.select(cx, "ieee", true);
    r.settle(cx);
    assert!(
        r.calls().is_empty(),
        "installed styles are not downloaded: {:?}",
        r.calls()
    );
    let OnlineStylePreviewStatus::Ready(out) = r.status(cx).unwrap().1 else {
        panic!("expected a finished preview");
    };
    assert!(
        out.citation.contains('1') && !out.citation.contains("Patel"),
        "{}",
        out.citation
    );

    // Going back to the style in use drops the selection and cancels anything pending.
    r.select(cx, "nature-pending", false);
    r.state.update(cx, |s, cx| s.clear_style_preview(cx));
    r.settle(cx);
    assert!(r.status(cx).is_none());
    assert!(
        r.calls().is_empty(),
        "a cleared selection must not download: {:?}",
        r.calls()
    );
}

#[gpui::test]
fn switching_reference_type_sample_updates_both_active_and_side_preview(cx: &mut TestAppContext) {
    let r = rig(cx);
    // Open a side preview alongside the active APA preview.
    r.select(cx, "ieee", true);
    r.settle(cx);

    let active_out = |cx: &mut TestAppContext| -> zn_cite_runtime::EnginePreviewOutput {
        cx.read(|cx| {
            r.state
                .read(cx)
                .cite_preview_active
                .clone()
                .expect("active preview")
        })
    };
    let side_out = |cx: &mut TestAppContext| -> zn_cite_runtime::EnginePreviewOutput {
        let (_, status) = r.status(cx).expect("side preview selected");
        let OnlineStylePreviewStatus::Ready(out) = status else {
            panic!("expected ready side preview, got {status:?}");
        };
        out
    };

    // JournalArticle
    r.state.update(cx, |s, cx| {
        s.set_cite_preview_sample(CitePreviewSample::JournalArticle, cx)
    });
    r.settle(cx);
    let act_article = active_out(cx);
    let side_article = side_out(cx);
    assert!(act_article.error.is_none(), "{:?}", act_article.error);
    assert!(side_article.error.is_none(), "{:?}", side_article.error);
    assert!(
        act_article.bibliography.contains("Smith")
            && act_article
                .bibliography
                .contains("New England Journal of Medicine"),
        "{}",
        act_article.bibliography
    );
    assert!(
        side_article.bibliography.contains("Smith")
            && side_article
                .bibliography
                .contains("New England Journal of Medicine"),
        "{}",
        side_article.bibliography
    );

    // Book
    r.state.update(cx, |s, cx| {
        s.set_cite_preview_sample(CitePreviewSample::Book, cx)
    });
    r.settle(cx);
    let act_book = active_out(cx);
    let side_book = side_out(cx);
    assert!(act_book.error.is_none(), "{:?}", act_book.error);
    assert!(side_book.error.is_none(), "{:?}", side_book.error);
    assert!(
        act_book.bibliography.contains("Henderson") && act_book.bibliography.contains("Oxford"),
        "{}",
        act_book.bibliography
    );
    assert!(
        side_book.bibliography.contains("Henderson") && side_book.bibliography.contains("Oxford"),
        "{}",
        side_book.bibliography
    );
    assert_ne!(act_book.bibliography, act_article.bibliography);
    assert_ne!(side_book.bibliography, side_article.bibliography);

    // Webpage
    r.state.update(cx, |s, cx| {
        s.set_cite_preview_sample(CitePreviewSample::Webpage, cx)
    });
    r.settle(cx);
    let act_web = active_out(cx);
    let side_web = side_out(cx);
    assert!(act_web.error.is_none(), "{:?}", act_web.error);
    assert!(side_web.error.is_none(), "{:?}", side_web.error);
    assert!(
        act_web.bibliography.contains("World Health Organization")
            || act_web.bibliography.contains("who.int"),
        "{}",
        act_web.bibliography
    );
    assert!(
        side_web.bibliography.contains("World Health Organization")
            || side_web.bibliography.contains("who.int"),
        "{}",
        side_web.bibliography
    );
    assert_ne!(act_web.bibliography, act_book.bibliography);
    assert_ne!(side_web.bibliography, side_book.bibliography);

    // BookSection
    r.state.update(cx, |s, cx| {
        s.set_cite_preview_sample(CitePreviewSample::BookSection, cx)
    });
    r.settle(cx);
    let act_chapter = active_out(cx);
    let side_chapter = side_out(cx);
    assert!(act_chapter.error.is_none(), "{:?}", act_chapter.error);
    assert!(side_chapter.error.is_none(), "{:?}", side_chapter.error);
    assert!(
        act_chapter.bibliography.contains("Patel") && act_chapter.bibliography.contains("Handbook"),
        "{}",
        act_chapter.bibliography
    );
    assert!(
        side_chapter.bibliography.contains("Patel")
            && side_chapter.bibliography.contains("Handbook"),
        "{}",
        side_chapter.bibliography
    );
    assert_ne!(act_chapter.bibliography, act_web.bibliography);
    assert_ne!(side_chapter.bibliography, side_web.bibliography);

    // AllTypes (4 distinct reference types formatted together)
    r.state.update(cx, |s, cx| {
        s.set_cite_preview_sample(CitePreviewSample::AllTypes, cx)
    });
    r.settle(cx);
    let act_all = active_out(cx);
    let side_all = side_out(cx);
    assert!(act_all.error.is_none(), "{:?}", act_all.error);
    assert!(side_all.error.is_none(), "{:?}", side_all.error);
    let act_lines = act_all
        .bibliography
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    let side_lines = side_all
        .bibliography
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    assert_eq!(act_lines, 4, "APA AllTypes:\n{}", act_all.bibliography);
    assert_eq!(side_lines, 4, "IEEE AllTypes:\n{}", side_all.bibliography);
    assert!(
        act_all.bibliography.contains("Smith")
            && act_all.bibliography.contains("Henderson")
            && act_all.bibliography.contains("Patel")
            && (act_all.bibliography.contains("World Health Organization")
                || act_all.bibliography.contains("who.int")),
        "{}",
        act_all.bibliography
    );
    assert!(
        side_all.bibliography.contains("Smith")
            && side_all.bibliography.contains("Henderson")
            && side_all.bibliography.contains("Patel")
            && (side_all.bibliography.contains("World Health Organization")
                || side_all.bibliography.contains("who.int")),
        "{}",
        side_all.bibliography
    );
}

// ----- the style a dependent style needs ------------------------------------------------------

const JAMA_DEPENDENT: &str = include_str!("../../zn-cite-runtime/styles/jama.csl");

const ORPHAN_DEPENDENT: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" default-locale="en-US"><info><title>Orphan</title><id>http://www.zotero.org/styles/orphan-test</id><link href="http://www.zotero.org/styles/orphan-test" rel="self"/><link href="http://www.zotero.org/styles/no-such-parent-style-x" rel="independent-parent"/></info></style>"#;

#[test]
fn a_dependent_style_with_a_local_parent_needs_no_second_download() {
    let calls = Mutex::new(Vec::new());
    let xml = resolve_repo_preview_xml("jama-copy", &|id| {
        calls.lock().unwrap().push(id.to_owned());
        Ok(JAMA_DEPENDENT.to_owned())
    })
    .expect("preview xml");
    assert_eq!(xml, JAMA_DEPENDENT);
    assert_eq!(*calls.lock().unwrap(), vec!["jama-copy".to_owned()]);
}

#[test]
fn a_dependent_style_downloads_its_missing_parent_through_the_same_fetcher() {
    let apa = resolve_style_xml("apa").expect("bundled apa");
    let calls = Mutex::new(Vec::new());
    let xml = resolve_repo_preview_xml("orphan-test", &|id| {
        calls.lock().unwrap().push(id.to_owned());
        if id == "orphan-test" {
            Ok(ORPHAN_DEPENDENT.to_owned())
        } else {
            Ok(apa.clone())
        }
    })
    .expect("preview xml");
    assert_eq!(xml, apa, "the parent's style formats the preview");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            "orphan-test".to_owned(),
            "no-such-parent-style-x".to_owned()
        ]
    );

    let err = resolve_repo_preview_xml("orphan-test", &|id| {
        if id == "orphan-test" {
            Ok(ORPHAN_DEPENDENT.to_owned())
        } else {
            Err("offline".into())
        }
    })
    .expect_err("parent download fails");
    assert!(
        err.contains("no-such-parent-style-x") && err.contains("offline"),
        "{err}"
    );
}

#[test]
fn an_invalid_style_id_is_refused_before_any_download() {
    let err = resolve_repo_preview_xml("../etc/passwd", &|_| panic!("must not download"))
        .expect_err("invalid id");
    assert!(err.contains("Invalid citation style identifier"), "{err}");
}

// ----- plain sentences and layout (pure) -----------------------------------------------------

#[test]
fn durations_read_as_plain_text() {
    assert_eq!(format_duration_ms(0), "under 1 ms");
    assert_eq!(format_duration_ms(12), "12 ms");
    assert_eq!(format_duration_ms(999), "999 ms");
    assert_eq!(format_duration_ms(1500), "1.5 seconds");
}

#[test]
fn the_timing_sentence_says_what_was_timed() {
    assert_eq!(
        timing_sentence(1, 12, CiteRuntimeEngine::Hayagriva),
        "Formatted 1 citation and the reference list in 12 ms, including loading the style."
    );
    assert_eq!(
        timing_sentence(3, 0, CiteRuntimeEngine::CiteprocRs),
        "Formatted 3 citations and the reference list in under 1 ms, including loading the style."
    );
    // citeproc-js also starts its worker on the first call, which the timer covers.
    let js = timing_sentence(1, 2300, CiteRuntimeEngine::CiteprocJs);
    assert!(js.contains("in 2.3 seconds"), "{js}");
    assert!(js.contains("starting the formatter"), "{js}");
}

#[test]
fn speed_is_given_relative_to_citeproc_js() {
    assert_eq!(speed_vs_citeproc_js(5, 21), "4.2× faster than citeproc-js");
    assert_eq!(speed_vs_citeproc_js(13, 10), "1.3× slower than citeproc-js");
    assert_eq!(speed_vs_citeproc_js(4, 100), "25× faster than citeproc-js");
    assert_eq!(speed_vs_citeproc_js(50, 10), "5.0× slower than citeproc-js");
    // Equal, or within 5%: no claim either way. Under 1 ms counts as 1 ms.
    assert_eq!(speed_vs_citeproc_js(10, 10), "About as fast as citeproc-js");
    assert_eq!(speed_vs_citeproc_js(0, 1), "About as fast as citeproc-js");
    assert_eq!(speed_vs_citeproc_js(0, 3), "3.0× faster than citeproc-js");
}

#[test]
fn the_sample_note_points_to_the_whole_document_figures() {
    assert!(SPEED_SAMPLE_NOTE.contains("very small sample"));
    assert!(SPEED_SAMPLE_NOTE.contains("How do these differ?"));
}

/// Element bounds are not available in the headless window, so the two-column layout is tested
/// through the pure functions that pick it.
#[test]
fn the_style_list_and_preview_sit_side_by_side_only_in_a_wide_pane() {
    assert_eq!(
        cite_columns_for_pane(CITE_SIDE_BY_SIDE_MIN_PANE_PX),
        CiteColumns::SideBySide
    );
    assert_eq!(cite_columns_for_pane(1400.0), CiteColumns::SideBySide);
    assert_eq!(cite_columns_for_pane(899.9), CiteColumns::Stacked);
    assert_eq!(cite_columns_for_pane(0.0), CiteColumns::Stacked);

    // The pane is the window minus the left menu: a 1136 px window is exactly 900 px of pane.
    assert_eq!(settings_pane_width(900.0 + SETTINGS_NAV_WIDTH_PX), 900.0);
    assert_eq!(
        cite_columns_for_pane(settings_pane_width(1135.0)),
        CiteColumns::Stacked
    );
    assert_eq!(
        cite_columns_for_pane(settings_pane_width(1136.0)),
        CiteColumns::SideBySide
    );
    assert_eq!(settings_pane_width(100.0), 0.0, "never negative");
}

#[test]
fn the_preview_column_takes_forty_percent_but_never_less_than_320_px() {
    assert_eq!(cite_preview_column_width(1000.0), 400.0);
    assert_eq!(cite_preview_column_width(800.0), CITE_PREVIEW_MIN_PX);
    assert_eq!(cite_preview_column_width(500.0), CITE_PREVIEW_MIN_PX);
}
