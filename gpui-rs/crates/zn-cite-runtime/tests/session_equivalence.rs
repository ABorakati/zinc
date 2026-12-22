//! Document citation sessions on the desktop Static Hermes worker: after any random sequence of
//! insert / edit / delete / move operations, the session's clusters and bibliography must equal a
//! full `format_document` of the final document (disambiguation, ibid./subsequent forms in note
//! styles, renumbering in numeric styles). The same property is checked in the browser glue by
//! `js/citeproc_session.test.ts`.
//!
//! Timings: `cargo test --release -p zn-cite-runtime --test session_equivalence session_timing -- --ignored --nocapture`

use std::collections::HashMap;
use std::time::Instant;

use serde_json::{Value, json};
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::{
    CiteJsBackend, CiteRuntime, CiteSessionErrorKind, CiteSessionKey, CiteSessionUpdate, ClusterRef,
    session_error_kind,
};

const APA: &str = include_str!("fixtures/apa.csl");
const VANCOUVER: &str = include_str!("fixtures/vancouver.csl");
const IEEE: &str = include_str!("fixtures/ieee.csl");
const CHICAGO_NOTE: &str = include_str!("fixtures/chicago-note.csl");
const OSCOLA: &str = include_str!("fixtures/oscola.csl");

fn is_note(xml: &str) -> bool {
    xml[..xml.len().min(2000)].contains("class=\"note\"")
}

struct Rng(u32);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as usize) % n
    }
}

/// Few names and years, so author-date and note styles must disambiguate.
fn make_items(n: usize) -> Vec<Value> {
    let fam = ["Smith", "Jones", "Smith", "Brown", "Lee"];
    let giv = ["Jane", "Alan", "John", "Mary", "Kim"];
    (0..n)
        .map(|i| {
            let mut authors = vec![json!({ "family": fam[i % 5], "given": giv[(i * 3) % 5] })];
            if i % 3 == 0 {
                authors.push(json!({ "family": "Patel", "given": "Ravi" }));
            }
            json!({
                "id": format!("IT{i}"),
                "type": if i % 4 == 3 { "book" } else { "article-journal" },
                "title": format!("Study number {i} of recovery"),
                "author": authors,
                "container-title": "Journal of Tests",
                "publisher": "Test Press",
                "volume": (1 + i % 7).to_string(),
                "page": format!("{}-{}", 10 + i, 20 + i),
                "issued": { "date-parts": [[2018 + (i % 3) as i64]] },
            })
        })
        .collect()
}

struct Doc {
    note: bool,
    clusters: Vec<CiteCluster>,
    texts: HashMap<String, String>,
    rebuilt: usize,
}

impl Doc {
    fn ctx(&self) -> Vec<ClusterRef> {
        self.clusters
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), if self.note { i as u32 + 1 } else { 0 }))
            .collect()
    }
    fn with_note(&self, at: usize) -> CiteCluster {
        let mut c = self.clusters[at].clone();
        c.note_index = self.note.then_some(at as u32 + 1);
        c
    }
    fn apply(&mut self, out: &CiteSessionUpdate) {
        self.rebuilt += out.rebuilt as usize;
        for ch in &out.changes {
            self.texts.insert(ch.id.clone(), ch.text.clone());
        }
        for id in &out.removed {
            self.texts.remove(id);
        }
    }
    fn ids(&self) -> Vec<Vec<String>> {
        self.clusters
            .iter()
            .map(|c| c.items.iter().map(|i| i.id.clone()).collect())
            .collect()
    }
}

fn rand_cluster(r: &mut Rng, id: String, n_items: usize, locators: bool) -> CiteCluster {
    let k = 1 + r.next(3);
    let mut ids: Vec<String> = Vec::new();
    while ids.len() < k {
        let i = if r.next(2) == 1 {
            r.next(4)
        } else {
            r.next(n_items)
        };
        let s = format!("IT{i}");
        if !ids.contains(&s) {
            ids.push(s);
        }
    }
    let mut c = CiteCluster::from_ids(id, &ids);
    if locators {
        for it in &mut c.items {
            if r.next(3) == 0 {
                it.locator = Some((1 + r.next(30)).to_string());
                it.label = Some("page".to_owned());
            }
        }
    }
    c
}

/// One random step; returns the operation's name.
fn step(
    rt: &CiteRuntime,
    key: &CiteSessionKey,
    doc: &mut Doc,
    r: &mut Rng,
    next: &mut usize,
    n_items: usize,
    locators: bool,
) -> &'static str {
    let op = if doc.clusters.len() < 2 {
        0
    } else {
        r.next(10)
    };
    let out = if op < 4 {
        let at = r.next(doc.clusters.len() + 1);
        let c = rand_cluster(r, format!("k{next}"), n_items, locators);
        *next += 1;
        doc.clusters.insert(at, c);
        let ctx = doc.ctx();
        rt.session_update_citation(
            key,
            &doc.with_note(at),
            &ctx[..at],
            &ctx[at + 1..],
            &[],
            false,
        )
    } else if op < 7 {
        let at = r.next(doc.clusters.len());
        let id = doc.clusters[at].id.clone();
        doc.clusters[at] = rand_cluster(r, id, n_items, locators);
        let ctx = doc.ctx();
        rt.session_update_citation(
            key,
            &doc.with_note(at),
            &ctx[..at],
            &ctx[at + 1..],
            &[],
            false,
        )
    } else if op < 9 {
        let at = r.next(doc.clusters.len());
        let gone = doc.clusters.remove(at);
        let ctx = doc.ctx();
        rt.session_remove_citations(key, &[gone.id], Some(&ctx), false)
    } else {
        let from = r.next(doc.clusters.len());
        let c = doc.clusters.remove(from);
        let at = r.next(doc.clusters.len() + 1);
        doc.clusters.insert(at, c);
        let ctx = doc.ctx();
        rt.session_update_citation(
            key,
            &doc.with_note(at),
            &ctx[..at],
            &ctx[at + 1..],
            &[],
            false,
        )
    };
    let out = out.unwrap_or_else(|e| panic!("session op failed: {e:#}"));
    assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocJs);
    doc.apply(&out);
    [
        "insert", "insert", "insert", "insert", "edit", "edit", "edit", "delete", "delete", "move",
    ][op]
}

fn run_random(
    rt: &CiteRuntime,
    name: &str,
    xml: &str,
    seeds: &[u32],
    steps: usize,
    locators: bool,
) -> (usize, usize) {
    let note = is_note(xml);
    let items = make_items(14);
    let (mut ops, mut rebuilt_total) = (0, 0);
    for &seed in seeds {
        let mut r = Rng(seed.wrapping_mul(7919).wrapping_add(name.len() as u32) | 1);
        let key = CiteSessionKey::new(
            &format!("{name}-{seed}-{locators}"),
            xml,
            None,
            CiteOutputFormat::Html,
        );
        let mut doc = Doc {
            note,
            clusters: Vec::new(),
            texts: HashMap::new(),
            rebuilt: 0,
        };
        let mut next = 0;
        for _ in 0..6 {
            doc.clusters
                .push(rand_cluster(&mut r, format!("k{next}"), 14, locators));
            next += 1;
        }
        let open_clusters: Vec<CiteCluster> =
            (0..doc.clusters.len()).map(|i| doc.with_note(i)).collect();
        let out = rt
            .session_open(
                &key,
                CiteRuntimeEngine::CiteprocJs,
                &items,
                &open_clusters,
                &[],
                false,
            )
            .unwrap();
        doc.apply(&out);
        doc.rebuilt = 0;
        for s in 0..steps {
            let kind = step(rt, &key, &mut doc, &mut r, &mut next, 14, locators);
            ops += 1;
            let got: Vec<String> = doc
                .clusters
                .iter()
                .map(|c| {
                    doc.texts
                        .get(&c.id)
                        .cloned()
                        .unwrap_or_else(|| "<missing>".into())
                })
                .collect();
            let (want, want_bib) = if locators {
                // format_document takes plain id lists: compare with a fresh session's full pass.
                let fresh = CiteSessionKey::new("reference", xml, None, CiteOutputFormat::Html);
                let all: Vec<CiteCluster> =
                    (0..doc.clusters.len()).map(|i| doc.with_note(i)).collect();
                let full = rt
                    .session_open(
                        &fresh,
                        CiteRuntimeEngine::CiteprocJs,
                        &items,
                        &all,
                        &[],
                        true,
                    )
                    .unwrap();
                (full.citations.unwrap(), full.bibliography.unwrap())
            } else {
                rt.format_document(
                    CiteRuntimeEngine::CiteprocJs,
                    xml,
                    &items,
                    &doc.ids(),
                    CiteOutputFormat::Html,
                )
                .unwrap()
            };
            assert_eq!(got, want, "{name} seed {seed} step {s} after {kind}");
            assert_eq!(
                rt.session_bibliography(&key).unwrap(),
                want_bib,
                "{name} seed {seed} step {s} bibliography"
            );
            if let Ok(c) = rt.session_citations(&key) {
                assert_eq!(c.len(), doc.clusters.len());
            }
        }
        rebuilt_total += doc.rebuilt;
        rt.session_close(&key);
    }
    (ops, rebuilt_total)
}

/// One runtime per JavaScript engine built in (`StaticHermes`); empty locally when
/// `zinc-citeproc-worker` is missing, and fails fast under `CI` or `ZN_PARITY_REQUIRE_JS`.
fn runtimes() -> Vec<CiteRuntime> {
    let mut out = Vec::new();
    for backend in CiteJsBackend::built_in() {
        let rt = CiteRuntime::with_js_backend(backend);
        if !rt.citeproc_available() {
            if std::env::var_os("CI").is_some()
                || std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some()
            {
                panic!(
                    "zinc-citeproc-worker not found while CI or ZN_PARITY_REQUIRE_JS is set \
                     (set ZN_CITEPROC_WORKER or install zinc-citeproc-worker)"
                );
            }
            if out.is_empty() {
                eprintln!(
                    "zinc-citeproc-worker not found; skipping (set ZN_PARITY_REQUIRE_JS=1 to fail)"
                );
            }
            return Vec::new();
        }
        assert_eq!(rt.js_backend_in_use(), Some(backend), "engine did not start");
        eprintln!("-- {backend:?}");
        out.push(rt);
    }
    out
}

fn random_seeds() -> Vec<u32> {
    match std::env::var("ZN_SESSION_SEEDS") {
        Ok(n) => (1..=n.parse().unwrap()).collect(),
        Err(_) => vec![3, 11],
    }
}

fn run_random_edits_seeds(name: &str, xml: &str, seeds: &[u32]) {
    for rt in runtimes() {
        let (ops, rebuilt) = run_random(&rt, name, xml, seeds, 30, false);
        println!(
            "{name}: {ops} random operations matched format_document ({rebuilt} took a full pass)"
        );
    }
}

fn run_random_edits_style(name: &str, xml: &str) {
    let seeds = random_seeds();
    run_random_edits_seeds(name, xml, &seeds);
}

fn run_locators_style(name: &str, xml: &str) {
    for rt in runtimes() {
        run_random(&rt, name, xml, &[5], 25, true);
    }
}

// Split per style (and per seed for the two heavy note styles, chicago-note and oscola) so
// cargo-nextest runs every slice in parallel across cores instead of serializing ~190 s of
// Static Hermes work on a single sidecar worker process.

#[test]
fn session_matches_full_format_document_for_random_edits_apa() {
    run_random_edits_style("apa", APA);
}

#[test]
fn session_matches_full_format_document_for_random_edits_vancouver() {
    run_random_edits_style("vancouver", VANCOUVER);
}

#[test]
fn session_matches_full_format_document_for_random_edits_ieee() {
    run_random_edits_style("ieee", IEEE);
}

#[test]
fn session_matches_full_format_document_for_random_edits_chicago_note_seed_3() {
    let seeds = match std::env::var("ZN_SESSION_SEEDS") {
        Ok(n) => (1..=n.parse::<u32>().unwrap()).filter(|s| s % 2 == 1).collect(),
        Err(_) => vec![3],
    };
    run_random_edits_seeds("chicago-note", CHICAGO_NOTE, &seeds);
}

#[test]
fn session_matches_full_format_document_for_random_edits_chicago_note_seed_11() {
    let seeds = match std::env::var("ZN_SESSION_SEEDS") {
        Ok(n) => (1..=n.parse::<u32>().unwrap()).filter(|s| s % 2 == 0).collect(),
        Err(_) => vec![11],
    };
    run_random_edits_seeds("chicago-note", CHICAGO_NOTE, &seeds);
}

#[test]
fn session_matches_full_format_document_for_random_edits_oscola_seed_3() {
    let seeds = match std::env::var("ZN_SESSION_SEEDS") {
        Ok(n) => (1..=n.parse::<u32>().unwrap()).filter(|s| s % 2 == 1).collect(),
        Err(_) => vec![3],
    };
    run_random_edits_seeds("oscola", OSCOLA, &seeds);
}

#[test]
fn session_matches_full_format_document_for_random_edits_oscola_seed_11() {
    let seeds = match std::env::var("ZN_SESSION_SEEDS") {
        Ok(n) => (1..=n.parse::<u32>().unwrap()).filter(|s| s % 2 == 0).collect(),
        Err(_) => vec![11],
    };
    run_random_edits_seeds("oscola", OSCOLA, &seeds);
}

#[test]
fn session_matches_full_format_with_locators_oscola() {
    run_locators_style("oscola", OSCOLA);
}

#[test]
fn session_matches_full_format_with_locators_chicago_note() {
    run_locators_style("chicago-note", CHICAGO_NOTE);
}

#[test]
fn session_matches_full_format_with_locators_ieee() {
    run_locators_style("ieee", IEEE);
}

#[test]
fn missing_stale_and_item_updates() {
    for rt in runtimes() {
        let key = CiteSessionKey::new("doc-x", "apa", None, CiteOutputFormat::Text);
        let c = CiteCluster::from_ids("a", &["IT1".to_owned()]);
        let err = rt
            .session_update_citation(&key, &c, &[], &[], &[], false)
            .unwrap_err();
        assert_eq!(
            session_error_kind(&err),
            Some(CiteSessionErrorKind::Missing)
        );

        let mut items = make_items(4);
        let out = rt
            .session_open(
                &key,
                CiteRuntimeEngine::CiteprocJs,
                &items,
                &[c.clone()],
                &[],
                true,
            )
            .unwrap();
        assert_eq!(out.citations.as_ref().unwrap().len(), 1);
        assert!(out.bibliography.unwrap().contains("Study number 1"));

        // A new cluster citing an item the session has not seen, sent along with the update.
        let extra = json!({ "id": "NEW1", "type": "book", "title": "Brand new", "author": [{ "family": "Zed", "given": "Q" }], "issued": { "date-parts": [[2001]] } });
        let c2 = CiteCluster {
            id: "b".into(),
            items: vec![CiteClusterItem {
                id: "NEW1".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = rt
            .session_update_citation(&key, &c2, &[("a".into(), 0)], &[], &[extra], false)
            .unwrap();
        assert!(
            out.changes
                .iter()
                .any(|ch| ch.id == "b" && ch.text.contains("Zed")),
            "{out:?}"
        );

        // Item data edited in the library.
        items[1]["author"] = json!([{ "family": "Renamed", "given": "R" }]);
        let out = rt.session_update_items(&key, &items[1..2], false).unwrap();
        assert_eq!(out.changes.len(), 1);
        assert!(out.changes[0].text.contains("Renamed"));

        // Context naming an unknown citation: stale, and the session is dropped.
        let err = rt
            .session_update_citation(&key, &c, &[("nope".into(), 0)], &[], &[], false)
            .unwrap_err();
        assert_eq!(session_error_kind(&err), Some(CiteSessionErrorKind::Stale));
        let err = rt.session_bibliography(&key).unwrap_err();
        assert_eq!(
            session_error_kind(&err),
            Some(CiteSessionErrorKind::Missing)
        );
    }
}

#[test]
fn sessions_are_evicted_least_recently_used() {
    for rt in runtimes() {
        let items = make_items(3);
        let c = CiteCluster::from_ids("a", &["IT0".to_owned()]);
        // IEEE: a small engine, so only the count cap applies (APA sessions are also capped by memory)
        let keys: Vec<CiteSessionKey> = (0..6)
            .map(|i| CiteSessionKey::new(&format!("lru{i}"), IEEE, None, CiteOutputFormat::Text))
            .collect();
        for k in &keys {
            rt.session_open(
                k,
                CiteRuntimeEngine::CiteprocJs,
                &items,
                &[c.clone()],
                &[],
                false,
            )
            .unwrap();
        }
        for k in &keys[..2] {
            let err = rt.session_bibliography(k).unwrap_err();
            assert_eq!(
                session_error_kind(&err),
                Some(CiteSessionErrorKind::Missing),
                "{k:?}"
            );
        }
        for k in &keys[2..] {
            assert!(
                rt.session_bibliography(k).is_ok(),
                "{} should still be open",
                k.doc_id
            );
        }
    }
}

#[test]
fn large_sessions_are_evicted_by_memory_keeping_the_newest() {
    for rt in runtimes() {
        let (items, clusters) = bench_doc(20);
        // ~110-195 MB per APA engine, depending on the engine: four do not fit the session budget
        let keys: Vec<CiteSessionKey> = (0..4)
            .map(|i| CiteSessionKey::new(&format!("mem{i}"), APA, None, CiteOutputFormat::Text))
            .collect();
        for k in &keys {
            rt.session_open(
                k,
                CiteRuntimeEngine::CiteprocJs,
                &items,
                &clusters,
                &[],
                false,
            )
            .unwrap();
        }
        let open: Vec<bool> = keys
            .iter()
            .map(|k| rt.session_bibliography(k).is_ok())
            .collect();
        assert!(open[3], "the newest session is kept: {open:?}");
        assert!(!open[0], "the oldest session is dropped: {open:?}");
        // an evicted document re-opens and keeps working
        let out = rt
            .session_open(
                &keys[0],
                CiteRuntimeEngine::CiteprocJs,
                &items,
                &clusters,
                &[],
                false,
            )
            .unwrap();
        assert_eq!(out.citations.unwrap().len(), clusters.len());
    }
}

#[test]
fn hayagriva_sessions_reformat_and_diff() {
    let rt = CiteRuntime::new();
    let key = CiteSessionKey::new("doc-h", "apa", None, CiteOutputFormat::Text);
    let items = make_items(6);
    let clusters: Vec<CiteCluster> = (0..4)
        .map(|i| CiteCluster::from_ids(format!("c{i}"), &[format!("IT{i}")]))
        .collect();
    let out = rt
        .session_open(
            &key,
            CiteRuntimeEngine::Hayagriva,
            &items,
            &clusters,
            &[],
            true,
        )
        .unwrap();
    assert_eq!(out.engine_used, CiteRuntimeEngine::Hayagriva);
    assert_eq!(out.changes.len(), 4);
    let c = CiteCluster::from_ids("new", &["IT5".to_owned()]);
    let pre: Vec<ClusterRef> = clusters.iter().map(|c| (c.id.clone(), 0)).collect();
    let out = rt
        .session_update_citation(&key, &c, &pre, &[], &[], false)
        .unwrap();
    assert!(out.changes.iter().any(|ch| ch.id == "new"));
    let mut ids: Vec<Vec<String>> = clusters
        .iter()
        .map(|c| vec![c.items[0].id.clone()])
        .collect();
    ids.push(vec!["IT5".into()]);
    let (want, _) = rt
        .format_document(
            CiteRuntimeEngine::Hayagriva,
            "apa",
            &items,
            &ids,
            CiteOutputFormat::Text,
        )
        .unwrap();
    let got: Vec<String> = rt
        .session_citations(&key)
        .unwrap()
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    assert_eq!(got, want);
    let out = rt
        .session_remove_citations(&key, &["c0".into()], None, false)
        .unwrap();
    assert_eq!(out.removed, vec!["c0".to_owned()]);
    assert_eq!(out.citation_count, 4);
}

fn bench_doc(n: usize) -> (Vec<Value>, Vec<CiteCluster>) {
    let items: Vec<Value> = (0..n.max(60))
        .map(|i| {
            json!({
                "id": format!("B{i}"),
                "type": "article-journal",
                "title": format!("A long study title number {i} about outcomes after surgery"),
                "author": [{ "family": format!("Family{}", i % 40), "given": "Ann" }, { "family": "Other", "given": "Bo" }],
                "container-title": "Journal of Benchmarks",
                "volume": (i % 30).to_string(),
                "page": format!("{}-{}", 100 + i, 110 + i),
                "issued": { "date-parts": [[1990 + (i % 30) as i64]] },
                "DOI": format!("10.1000/b.{i}"),
            })
        })
        .collect();
    let clusters = (0..n)
        .map(|c| {
            CiteCluster::from_ids(
                format!("c{c}"),
                &[format!("B{}", c % 60), format!("B{}", (c * 7 + 3) % 60)],
            )
        })
        .collect();
    (items, clusters)
}

/// Median of `f` over `runs` runs, in ms.
fn median_ms(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut v: Vec<f64> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
#[ignore]
fn session_timing() {
    for rt in runtimes() {
        for (name, xml) in [("apa", APA), ("ieee", IEEE), ("chicago-note", CHICAGO_NOTE)] {
            let note = is_note(xml);
            for n in [50usize, 200] {
                let (items, mut clusters) = bench_doc(n);
                for (i, c) in clusters.iter_mut().enumerate() {
                    c.note_index = note.then_some(i as u32 + 1);
                }
                let ids: Vec<Vec<String>> = clusters
                    .iter()
                    .map(|c| c.items.iter().map(|i| i.id.clone()).collect())
                    .collect();
                // warm the engine cache
                rt.format_document(
                    CiteRuntimeEngine::CiteprocJs,
                    xml,
                    &items,
                    &ids,
                    CiteOutputFormat::Html,
                )
                .unwrap();
                let full = median_ms(3, || {
                    rt.format_document(
                        CiteRuntimeEngine::CiteprocJs,
                        xml,
                        &items,
                        &ids,
                        CiteOutputFormat::Html,
                    )
                    .unwrap();
                });
                let key = CiteSessionKey::new(
                    &format!("bench-{name}-{n}"),
                    xml,
                    None,
                    CiteOutputFormat::Html,
                );
                let t = Instant::now();
                rt.session_open(
                    &key,
                    CiteRuntimeEngine::CiteprocJs,
                    &items,
                    &clusters,
                    &[],
                    false,
                )
                .unwrap();
                let open = t.elapsed().as_secs_f64() * 1e3;
                let ctx = |cl: &[CiteCluster]| -> Vec<ClusterRef> {
                    cl.iter()
                        .enumerate()
                        .map(|(i, c)| (c.id.clone(), if note { i as u32 + 1 } else { 0 }))
                        .collect()
                };
                // edit the middle cluster's locator (the most common update: same items)
                let mid = n / 2;
                let mut k = 0;
                let mut rebuilt = 0;
                let edit = median_ms(7, || {
                    k += 1;
                    let mut c = clusters[mid].clone();
                    c.items[0].locator = Some(k.to_string());
                    let cx = ctx(&clusters);
                    let out = rt
                        .session_update_citation(&key, &c, &cx[..mid], &cx[mid + 1..], &[], false)
                        .unwrap();
                    rebuilt += out.rebuilt as usize;
                });
                // append a new citation of an already-cited item at the end (typing forwards)
                let mut appended = 0;
                let append = median_ms(7, || {
                    appended += 1;
                    let c = CiteCluster {
                        id: format!("app{appended}"),
                        items: vec![CiteClusterItem {
                            id: format!("B{}", appended % 60),
                            ..Default::default()
                        }],
                        note_index: note.then_some((n + appended) as u32),
                        unsorted: false,
                    };
                    let cx = rt.session_citations(&key).unwrap();
                    let pre: Vec<ClusterRef> = cx
                        .iter()
                        .enumerate()
                        .map(|(i, (id, _))| (id.clone(), if note { i as u32 + 1 } else { 0 }))
                        .collect();
                    let out = rt
                        .session_update_citation(&key, &c, &pre, &[], &[], false)
                        .unwrap();
                    rebuilt += out.rebuilt as usize;
                });
                // insert in the middle (renumbers following notes in note styles / numbers in numeric)
                let mut inserted = 0;
                let insert = median_ms(5, || {
                    inserted += 1;
                    let cx = rt.session_citations(&key).unwrap();
                    let at = cx.len() / 2;
                    let mut c = CiteCluster::from_ids(
                        format!("ins{inserted}"),
                        &[format!("B{}", inserted % 60)],
                    );
                    c.note_index = note.then_some(at as u32 + 1);
                    let all: Vec<ClusterRef> = cx
                        .iter()
                        .enumerate()
                        .map(|(i, (id, _))| {
                            (
                                id.clone(),
                                if note {
                                    (i + (i >= at) as usize) as u32 + 1
                                } else {
                                    0
                                },
                            )
                        })
                        .collect();
                    let out = rt
                        .session_update_citation(&key, &c, &all[..at], &all[at..], &[], false)
                        .unwrap();
                    rebuilt += out.rebuilt as usize;
                });
                println!(
                    "{name:>12} n={n:>3}: full format_document {full:>8.1} ms | session open {open:>8.1} ms | edit middle {edit:>7.1} ms | append {append:>7.1} ms | insert middle {insert:>8.1} ms | full passes {rebuilt}/19"
                );
                rt.session_close(&key);
            }
        }
    }
}
