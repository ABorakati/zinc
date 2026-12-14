//! The runtime keeps citations working when the citeproc-js engine fails: dead workers are
//! replaced, engine failures fall back to Hayagriva, one-off documents leave open sessions
//! alone, and concurrent edits to a Rust-side session all apply.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;

fn article(key: &str, family: &str, title: &str, year: &str) -> Value {
    json!({
        "key": key,
        "itemType": "journalArticle",
        "title": title,
        "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": family }],
        "publicationTitle": "Journal of Tests",
        "date": year,
    })
}

fn items() -> Vec<Value> {
    vec![
        article("AAAA1111", "Smith", "Recovery after surgery", "2020"),
        article("BBBB2222", "Jones", "Outcomes of transplantation", "2019"),
    ]
}

/// A runtime on `backend` with citeproc-js on disk (`None` locally when citeproc-js is absent;
/// panics under `CI` or `ZN_PARITY_REQUIRE_JS`), with a time limit no legitimate request reaches
/// on a slow machine.
fn runtime(backend: CiteJsBackend) -> Option<CiteRuntime> {
    crate::require_citeproc_path()?;
    let mut rt = CiteRuntime::with_js_backend(backend);
    rt.js_timeout = GENEROUS;
    assert!(
        rt.current_citeproc_path().is_some(),
        "citeproc_commonjs.js discovered but missing on CiteRuntime"
    );
    Some(rt)
}

fn cite(rt: &CiteRuntime) -> FormattedCitation {
    rt.format_items(
        CiteRuntimeEngine::CiteprocJs,
        "apa",
        &items(),
        CiteOutputFormat::Text,
    )
    .expect("formatting succeeds")
}

fn key(doc: &str) -> CiteSessionKey {
    key_in(doc, "apa")
}

fn key_in(doc: &str, style: &str) -> CiteSessionKey {
    CiteSessionKey::new(doc, style, None, CiteOutputFormat::Text)
}

fn clusters() -> Vec<CiteCluster> {
    vec![
        CiteCluster::from_ids("c1", &["AAAA1111".to_owned()]),
        CiteCluster::from_ids("c2", &["BBBB2222".to_owned()]),
    ]
}

#[test]
fn dead_worker_is_replaced_for_formatting_and_sessions() {
    for backend in CiteJsBackend::built_in() {
        let Some(rt) = runtime(backend) else { return };
        let first = cite(&rt);
        assert_eq!(
            first.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
        let open = rt
            .session_open(
                &key("doc"),
                CiteRuntimeEngine::CiteprocJs,
                &items(),
                &clusters(),
                &[],
                true,
            )
            .unwrap();
        assert_eq!(
            open.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );

        let old = rt.live_citeproc_worker().unwrap();
        old.shut_down_for_test();
        assert!(!old.is_alive(), "{backend:?}");
        drop(old);
        assert!(
            rt.citeproc_available(),
            "{backend:?}: a stopped worker is restarted on demand"
        );

        // The session lived in the old worker: the caller is told to re-open it.
        let err = rt
            .session_update_items(&key("doc"), &items(), false)
            .unwrap_err();
        assert_eq!(
            session_error_kind(&err),
            Some(CiteSessionErrorKind::Missing),
            "{backend:?}: {err:#}"
        );

        let again = cite(&rt);
        assert_eq!(
            again.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
        assert_eq!(again.citation, first.citation, "{backend:?}");
        assert_eq!(again.bibliography, first.bibliography, "{backend:?}");
        let reopened = rt
            .session_open(
                &key("doc"),
                CiteRuntimeEngine::CiteprocJs,
                &items(),
                &clusters(),
                &[],
                true,
            )
            .unwrap();
        assert_eq!(
            reopened.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
        assert_eq!(reopened.citations, open.citations, "{backend:?}");
    }
}

/// Time limits for the tests: legitimate requests (an engine build takes seconds in a loaded
/// debug run, and a stopped request clears the engine cache, so the next one builds again) get
/// a limit no machine reaches; runaway requests a short one.
const GENEROUS: Duration = Duration::from_secs(120);
const SHORT: Duration = Duration::from_secs(3);

#[test]
fn runaway_engine_falls_back_to_hayagriva_and_recovers() {
    for backend in CiteJsBackend::built_in() {
        let Some(rt) = runtime(backend) else { return };
        let first = cite(&rt);
        assert_eq!(
            first.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
        let host = rt.live_citeproc_worker().unwrap();
        if backend == CiteJsBackend::V8 {
            host.eval_for_test(
                "globalThis.__saved = [globalThis.__znFormatItems, globalThis.__znSession]; \
                 globalThis.__znFormatItems = function() { for (;;) {} }; \
                 globalThis.__znSession = function() { for (;;) {} };",
            )
            .unwrap();
            host.set_timeout_for_test(SHORT);
        } else {
            // Brimstone has no in-VM interrupt hook, so a runaway script triggers `Wedged` after
            // `2 * timeout + 5s`, marks the worker dead, and the runtime spawns a fresh worker on
            // the next call. Use a bounded stall so the abandoned thread exits cleanly afterwards.
            host.eval_for_test(
                "globalThis.__znFormatItems = function() { const u = Date.now() + 8000; while (Date.now() < u) {} }; \
                 globalThis.__znSession = function() { const u = Date.now() + 8000; while (Date.now() < u) {} };",
            )
            .unwrap();
            host.set_timeout_for_test(Duration::from_millis(200));
        }

        let t = Instant::now();
        let out = cite(&rt);
        assert_eq!(out.engine_used, CiteRuntimeEngine::Hayagriva, "{backend:?}");
        assert!(
            out.bibliography.contains("Smith"),
            "{backend:?}: {}",
            out.bibliography
        );
        assert!(t.elapsed() < GENEROUS / 2, "{backend:?}: {:?}", t.elapsed());

        if backend == CiteJsBackend::V8 {
            // A document session falls back to a Rust-side session on Hayagriva.
            let t = Instant::now();
            let open = rt
                .session_open(
                    &key("doc"),
                    CiteRuntimeEngine::CiteprocJs,
                    &items(),
                    &clusters(),
                    &[],
                    true,
                )
                .unwrap();
            assert_eq!(
                open.engine_used,
                CiteRuntimeEngine::Hayagriva,
                "{backend:?}"
            );
            assert_eq!(open.citation_count, 2, "{backend:?}");
            assert!(t.elapsed() < GENEROUS / 2, "{backend:?}: {:?}", t.elapsed());
            let up = rt
                .session_update_items(&key("doc"), &items(), true)
                .unwrap();
            assert_eq!(up.engine_used, CiteRuntimeEngine::Hayagriva, "{backend:?}");

            assert!(
                host.is_alive(),
                "{backend:?}: a stopped request leaves the worker running"
            );
            host.set_timeout_for_test(GENEROUS);
            host.eval_for_test(
                "globalThis.__znFormatItems = globalThis.__saved[0]; \
                 globalThis.__znSession = globalThis.__saved[1];",
            )
            .unwrap();
            // No stop from the runaway requests reaches these (each rebuilds the cleared engine).
            for _ in 0..2 {
                let again = cite(&rt);
                assert_eq!(
                    again.engine_used,
                    CiteRuntimeEngine::CiteprocJs,
                    "{backend:?}"
                );
                assert_eq!(again.bibliography, first.bibliography, "{backend:?}");
            }
            assert!(
                Arc::ptr_eq(&host, &rt.live_citeproc_worker().unwrap()),
                "{backend:?}: same worker"
            );
        } else {
            assert!(
                !host.is_alive(),
                "{backend:?}: a wedged worker is marked dead"
            );
            // Next request replaces the dead worker automatically and formats on citeproc-js.
            for _ in 0..2 {
                let again = cite(&rt);
                assert_eq!(
                    again.engine_used,
                    CiteRuntimeEngine::CiteprocJs,
                    "{backend:?}"
                );
                assert_eq!(again.bibliography, first.bibliography, "{backend:?}");
            }
            assert!(
                !Arc::ptr_eq(&host, &rt.live_citeproc_worker().unwrap()),
                "{backend:?}: replaced worker"
            );
        }
    }
}

/// Requests right after a stopped one are never cut off by that stop (V8 acts on a stop
/// lazily; the worker cancels any left over before each request).
#[test]
fn a_stop_never_reaches_the_next_request() {
    for backend in CiteJsBackend::built_in() {
        if backend != CiteJsBackend::V8 {
            // Brimstone replaces wedged workers rather than interrupting execution in place.
            continue;
        }
        let Some(rt) = runtime(backend) else { return };
        let first = cite(&rt);
        assert_eq!(
            first.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
        let host = rt.live_citeproc_worker().unwrap();
        host.set_timeout_for_test(Duration::from_secs(1));
        for round in 0..3 {
            let err = host.eval_for_test("for (;;) {}").unwrap_err();
            assert_eq!(
                worker_health::engine_failure(&err),
                Some(worker_health::FailureKind::TimedOut),
                "{backend:?} round {round}: {err:#}"
            );
            // Short work that finishes well inside the limit, right after the stop.
            host.eval_for_test(
                "globalThis.__n = 0; for (let i = 0; i < 1e5; i++) globalThis.__n += i;",
            )
            .unwrap_or_else(|e| panic!("{backend:?} round {round}: {e:#}"));
        }
        host.set_timeout_for_test(GENEROUS);
        let again = cite(&rt);
        assert_eq!(
            again.engine_used,
            CiteRuntimeEngine::CiteprocJs,
            "{backend:?}"
        );
    }
}

#[test]
fn citeproc_js_style_errors_are_reported_not_hidden() {
    for backend in CiteJsBackend::built_in() {
        let Some(rt) = runtime(backend) else { return };
        cite(&rt);
        let host = rt.live_citeproc_worker().unwrap();
        host.eval_for_test(
            "globalThis.__saved = globalThis.__znFormatItems; \
             globalThis.__znFormatItems = function() { throw new Error('this style is broken'); };",
        )
        .unwrap();
        let err = rt
            .format_items(
                CiteRuntimeEngine::CiteprocJs,
                "apa",
                &items(),
                CiteOutputFormat::Text,
            )
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("this style is broken"),
            "{backend:?}: {err:#}"
        );
        host.eval_for_test("globalThis.__znFormatItems = globalThis.__saved;")
            .unwrap();
    }
}

#[test]
fn failed_worker_start_is_retried() {
    let Some(mut rt) = runtime(CiteJsBackend::QuickJs) else {
        return;
    };
    let real = rt.current_citeproc_path().unwrap();
    let dir = std::env::temp_dir().join(format!("zn-cite-respawn-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let late = dir.join("citeproc_commonjs.js");
    rt.set_citeproc_path(Some(late.clone()));
    // Large backoff so the initial suppression check cannot flake on a slow runner.
    rt.spawn_retry_after = Duration::from_secs(60);

    let out = cite(&rt);
    assert_eq!(out.engine_used, CiteRuntimeEngine::Hayagriva);
    assert!(!rt.citeproc_available(), "just failed to start");

    fs::copy(&real, &late).unwrap();
    assert!(!rt.citeproc_available(), "still inside spawn retry backoff");

    // Expire the retry window deterministically without sleeping on wall-clock time.
    rt.spawn_retry_after = Duration::ZERO;
    assert!(rt.citeproc_available());
    assert_eq!(cite(&rt).engine_used, CiteRuntimeEngine::CiteprocJs);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn one_off_documents_leave_open_sessions_alone() {
    for backend in CiteJsBackend::built_in() {
        let Some(rt) = runtime(backend) else { return };
        // Fill the session cap with real documents (IEEE: small enough that the engines' memory
        // budget keeps all of them).
        let key = |doc: &str| key_in(doc, "ieee");
        let docs: Vec<String> = (0..cite_session::DEFAULT_SESSION_CAP)
            .map(|i| format!("doc{i}"))
            .collect();
        let mut opened = Vec::new();
        for d in &docs {
            let u = rt
                .session_open(
                    &key(d),
                    CiteRuntimeEngine::CiteprocJs,
                    &items(),
                    &clusters(),
                    &[],
                    true,
                )
                .unwrap();
            assert_eq!(u.engine_used, CiteRuntimeEngine::CiteprocJs, "{backend:?}");
            opened.push(u);
        }
        for d in &docs {
            rt.session_bibliography(&key(d))
                .unwrap_or_else(|e| panic!("{backend:?}: {d} is not open: {e:#}"));
        }
        for _ in 0..3 {
            let once = rt
                .format_document_once(
                    &key(""),
                    CiteRuntimeEngine::CiteprocJs,
                    &items(),
                    &clusters(),
                    &[],
                    true,
                )
                .unwrap();
            assert_eq!(
                once.engine_used,
                CiteRuntimeEngine::CiteprocJs,
                "{backend:?}"
            );
            assert_eq!(once.citations, opened[0].citations, "{backend:?}");
            assert_eq!(once.bibliography, opened[0].bibliography, "{backend:?}");
        }
        for d in &docs {
            rt.session_update_items(&key(d), &items(), false)
                .unwrap_or_else(|e| panic!("{backend:?}: session {d} was evicted: {e:#}"));
        }
    }
}

#[test]
fn concurrent_updates_to_a_rust_side_session_all_apply() {
    let rt = Arc::new(CiteRuntime::new());
    let n = 8;
    let items: Vec<Value> = (0..n)
        .map(|i| {
            article(
                &format!("ITEM{i:04}"),
                &format!("Author{i}"),
                &format!("Old title {i}"),
                "2020",
            )
        })
        .collect();
    let clusters: Vec<CiteCluster> = (0..n)
        .map(|i| CiteCluster::from_ids(format!("c{i}"), &[format!("ITEM{i:04}")]))
        .collect();
    let k = key("shared");
    rt.session_open(
        &k,
        CiteRuntimeEngine::Hayagriva,
        &items,
        &clusters,
        &[],
        true,
    )
    .unwrap();
    let threads: Vec<_> = (0..n)
        .map(|i| {
            let rt = Arc::clone(&rt);
            let k = k.clone();
            std::thread::spawn(move || {
                let item = article(
                    &format!("ITEM{i:04}"),
                    &format!("Author{i}"),
                    &format!("New title {i}"),
                    "2020",
                );
                rt.session_update_items(&k, &[item], false).unwrap();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let bib = rt.session_bibliography(&k).unwrap();
    for i in 0..n {
        assert!(
            bib.contains(&format!("New title {i}")),
            "update {i} was lost:\n{bib}"
        );
    }
}
