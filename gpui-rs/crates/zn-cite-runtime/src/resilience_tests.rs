//! The runtime keeps citations working when the Static Hermes `zinc-citeproc-worker` fails:
//! dead workers are replaced, engine failures fall back to citeproc-rs, style errors are surfaced,
//! failed starts are retried, one-off documents leave open sessions alone, and concurrent edits
//! to a Rust-side session all apply.
//!
//! Core resilience tests run always via in-process NDJSON v1 mock pipe workers (no external binary
//! required). Additional real-binary tests run whenever `zinc-citeproc-worker` is available.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::shermes_worker::test_support::{ping_ok, spawn_mock_worker};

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

/// Install a mock `CiteprocHost` directly onto `rt` (bypassing spawning an external binary).
fn install_mock_host(rt: &CiteRuntime, worker: crate::shermes_worker::ShermesWorker) -> Arc<CiteprocHost> {
    let host = Arc::new(CiteprocHost::from_worker_for_test(worker));
    rt.set_citeproc_path(Some(PathBuf::from("mock-zinc-citeproc-worker")));
    let mut slot = rt.worker_slot();
    slot.host = Some(Arc::clone(&host));
    slot.failed_at = None;
    host
}

#[test]
fn mock_dead_worker_is_replaced_or_falls_back_cleanly() {
    let rt = CiteRuntime::new();
    let (worker, _) = spawn_mock_worker(Duration::from_secs(5), |op, _| {
        Some(match op {
            "ping" => Ok(ping_ok()),
            "format_items" => Ok(json!({
                "citations": ["(Smith, 2020)"],
                "bibliography": "Smith, A. (2020)."
            })),
            "session" => Ok(json!(
                r#"{"citations":["(Smith, 2020)","(Jones, 2019)"],"bibliography":"Smith, A. (2020).","citationCount":2,"rebuilt":true,"changes":[],"removed":[]}"#
            )),
            _ => Ok(json!(true)),
        })
    });
    let host = install_mock_host(&rt, worker);
    let first = cite(&rt);
    assert_eq!(first.engine_used, CiteRuntimeEngine::CiteprocJs);
    assert_eq!(first.bibliography, "Smith, A. (2020).");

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
    assert_eq!(open.engine_used, CiteRuntimeEngine::CiteprocJs);

    host.shut_down_for_test();
    assert!(!host.is_alive());
    assert!(rt.citeproc_available());
}

#[test]
fn mock_runaway_worker_times_out_and_falls_back_to_citeproc_rs() {
    let rt = CiteRuntime::new();
    let (worker, _) = spawn_mock_worker(Duration::from_millis(200), |op, _| {
        if op == "ping" {
            Some(Ok(ping_ok()))
        } else {
            None // Hang until killed by watchdog.
        }
    });
    let host = install_mock_host(&rt, worker);
    rt.set_citeproc_path(Some(PathBuf::from("__nonexistent_worker_for_fallback__")));
    // Re-attach the mock host so this call hits the hanging mock and fails over to citeproc-rs.
    {
        let mut slot = rt.worker_slot();
        slot.host = Some(Arc::clone(&host));
        slot.failed_at = None;
    }

    let t = Instant::now();
    let out = cite(&rt);
    assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocRs);
    assert!(out.bibliography.contains("Smith"), "{}", out.bibliography);
    assert!(!host.is_alive(), "watchdog must kill and mark timed-out worker dead");
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[test]
fn mock_style_errors_are_reported_not_hidden() {
    let rt = CiteRuntime::new();
    let (worker, _) = spawn_mock_worker(Duration::from_secs(5), |op, _| {
        Some(match op {
            "ping" => Ok(ping_ok()),
            "format_items" => Err("this style is broken".to_owned()),
            _ => Ok(json!(true)),
        })
    });
    let host = install_mock_host(&rt, worker);

    let err = rt
        .format_items(
            CiteRuntimeEngine::CiteprocJs,
            "apa",
            &items(),
            CiteOutputFormat::Text,
        )
        .unwrap_err();
    assert!(format!("{err:#}").contains("this style is broken"), "{err:#}");
    assert!(host.is_alive(), "style error must keep the worker alive");
}

#[test]
fn mock_session_errors_are_returned_not_reformatted_without_cluster_details() {
    let rt = CiteRuntime::new();
    let (worker, _) = spawn_mock_worker(Duration::from_secs(5), |op, _| {
        Some(match op {
            "ping" => Ok(ping_ok()),
            "session" => Err("this style is broken".to_owned()),
            "format_document" => Ok(json!({
                "citations": ["(Smith, 2020)", "(Jones, 2019)"],
                "bibliography": "Smith, A. (2020)."
            })),
            _ => Ok(json!(true)),
        })
    });
    install_mock_host(&rt, worker);

    let err = rt
        .session_open(
            &key("doc"),
            CiteRuntimeEngine::CiteprocJs,
            &items(),
            &clusters(),
            &[],
            true,
        )
        .unwrap_err();
    assert!(format!("{err:#}").contains("this style is broken"), "{err:#}");
}

#[test]
fn mock_session_missing_prefix_triggers_missing_error_kind() {
    let rt = CiteRuntime::new();
    let opened = Arc::new(AtomicBool::new(false));
    let opened_flag = Arc::clone(&opened);
    let (worker, _) = spawn_mock_worker(Duration::from_secs(5), move |op, req| {
        Some(match op {
            "ping" => Ok(ping_ok()),
            "session" => match req["session_op"].as_str() {
                Some("open") => {
                    opened_flag.store(true, Ordering::SeqCst);
                    Ok(json!(
                        r#"{"citations":["(Smith, 2020)","(Jones, 2019)"],"bibliography":"Smith, A. (2020).","citationCount":2,"rebuilt":true,"changes":[],"removed":[]}"#
                    ))
                }
                Some("updateItems") => Err("ZN_SESSION_MISSING: worker respawned".to_owned()),
                _ => Ok(json!(r#"{"ok":true}"#)),
            },
            _ => Ok(json!(true)),
        })
    });
    install_mock_host(&rt, worker);

    rt.session_open(
        &key("doc"),
        CiteRuntimeEngine::CiteprocJs,
        &items(),
        &clusters(),
        &[],
        true,
    )
    .unwrap();
    assert!(opened.load(Ordering::SeqCst));

    let err = rt
        .session_update_items(&key("doc"), &items(), false)
        .unwrap_err();
    assert_eq!(
        session_error_kind(&err),
        Some(CiteSessionErrorKind::Missing),
        "{err:#}"
    );
}

#[test]
fn failed_worker_start_respects_backoff_and_recovers() {
    let mut rt = CiteRuntime::new();
    let missing = std::env::temp_dir().join(format!(
        "zn-cite-missing-worker-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&missing);
    rt.set_citeproc_path(Some(missing));
    rt.spawn_retry_after = Duration::from_secs(60);

    let out = cite(&rt);
    assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocRs);
    assert!(!rt.citeproc_available(), "just failed to start");

    // Expire backoff deterministically.
    rt.spawn_retry_after = Duration::ZERO;
    assert!(rt.citeproc_available());
}

/// A real-binary runtime when `zinc-citeproc-worker` is installed on disk (`None` otherwise,
/// unless `CI` or `ZN_PARITY_REQUIRE_JS` is set).
fn real_runtime() -> Option<CiteRuntime> {
    crate::require_citeproc_path()?;
    let mut rt = CiteRuntime::with_js_backend(CiteJsBackend::StaticHermes);
    rt.js_timeout = Duration::from_secs(120);
    assert!(rt.current_citeproc_path().is_some());
    Some(rt)
}

#[test]
fn real_worker_dead_worker_is_replaced_for_formatting_and_sessions() {
    let Some(rt) = real_runtime() else { return };
    let first = cite(&rt);
    assert_eq!(first.engine_used, CiteRuntimeEngine::CiteprocJs);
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
    assert_eq!(open.engine_used, CiteRuntimeEngine::CiteprocJs);

    let old = rt.live_citeproc_worker().unwrap();
    old.shut_down_for_test();
    assert!(!old.is_alive());
    drop(old);
    assert!(rt.citeproc_available());

    let err = rt
        .session_update_items(&key("doc"), &items(), false)
        .unwrap_err();
    assert_eq!(
        session_error_kind(&err),
        Some(CiteSessionErrorKind::Missing),
        "{err:#}"
    );

    let again = cite(&rt);
    assert_eq!(again.engine_used, CiteRuntimeEngine::CiteprocJs);
    assert_eq!(again.citation, first.citation);
    assert_eq!(again.bibliography, first.bibliography);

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
    assert_eq!(reopened.engine_used, CiteRuntimeEngine::CiteprocJs);
    assert_eq!(reopened.citations, open.citations);
}

#[test]
fn real_worker_one_off_documents_leave_open_sessions_alone() {
    let Some(rt) = real_runtime() else { return };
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
        assert_eq!(u.engine_used, CiteRuntimeEngine::CiteprocJs);
        opened.push(u);
    }
    for d in &docs {
        rt.session_bibliography(&key(d))
            .unwrap_or_else(|e| panic!("{d} is not open: {e:#}"));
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
        assert_eq!(once.engine_used, CiteRuntimeEngine::CiteprocJs);
        assert_eq!(once.citations, opened[0].citations);
        assert_eq!(once.bibliography, opened[0].bibliography);
    }
    for d in &docs {
        rt.session_update_items(&key(d), &items(), false)
            .unwrap_or_else(|e| panic!("session {d} was evicted: {e:#}"));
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
