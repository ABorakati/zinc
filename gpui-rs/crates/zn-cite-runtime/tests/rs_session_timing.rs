//! How long citeproc-rs document sessions take for the edits the Word timing test makes, compared
//! with formatting the whole document from scratch. Off by default (timing, not correctness):
//!   cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-cite-runtime \
//!     --test rs_session_timing -- --ignored --nocapture

use std::time::Instant;

use serde_json::{Value, json};
use zn_cite_runtime::{CiteCluster, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey, ClusterRef};

const APA: &str = include_str!("../../../../core/test/cite/fixtures/apa.csl");
const VANCOUVER: &str = include_str!("../../../../core/test/cite/fixtures/vancouver.csl");

const N_ITEMS: usize = 120;
const N_CITES: usize = 200;

fn rng(mut seed: u64) -> impl FnMut() -> f64 {
    move || {
        seed = (seed.wrapping_mul(1103515245).wrapping_add(12345)) & 0x7fff_ffff;
        seed as f64 / 0x7fff_ffff as f64
    }
}

fn items() -> Vec<Value> {
    let surnames = ["Smith", "Jones", "Brown", "Patel", "Garcia", "Chen", "Okafor", "Novak"];
    (0..N_ITEMS)
        .map(|i| {
            // every 8th item shares a surname and year with its neighbour so author-date styles
            // must disambiguate
            let fam = surnames[i % surnames.len()];
            let year = 2000 + (i / 16) as i64;
            json!({
                "id": format!("it{i}"),
                "type": "article-journal",
                "title": format!("Study number {i} of outcomes"),
                "author": [{ "family": fam, "given": format!("A{}", i % 3) }],
                "container-title": "Journal of Tests",
                "volume": format!("{}", i % 40 + 1),
                "page": format!("{}-{}", i + 1, i + 9),
                "issued": { "date-parts": [[year]] }
            })
        })
        .collect()
}

fn clusters() -> Vec<CiteCluster> {
    let mut r = rng(7);
    (0..N_CITES)
        .map(|c| {
            let n = 1 + (r() * 3.0) as usize;
            let ids: Vec<String> = (0..n).map(|_| format!("it{}", (r() * N_ITEMS as f64) as usize)).collect();
            let mut ids2 = ids.clone();
            ids2.dedup();
            CiteCluster::from_ids(format!("c{c}"), &ids2)
        })
        .collect()
}

fn ctx(cl: &[CiteCluster]) -> Vec<ClusterRef> {
    cl.iter().map(|c| (c.id.clone(), 0)).collect()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn time_style(name: &str, xml: &str) {
    let rt = CiteRuntime::new();
    let items = items();
    let mut cl = clusters();
    let key = CiteSessionKey::new(&format!("timing-{name}"), xml, None, CiteOutputFormat::Html);
    let full_key = CiteSessionKey::new(&format!("timing-full-{name}"), xml, None, CiteOutputFormat::Html);

    // warm the style / locale caches
    rt.format_document_once(&full_key, CiteRuntimeEngine::CiteprocRs, &items, &cl, &[], true).unwrap();

    let t = Instant::now();
    rt.format_document_once(&full_key, CiteRuntimeEngine::CiteprocRs, &items, &cl, &[], true).unwrap();
    let full = ms(t);

    let t = Instant::now();
    rt.session_open(&key, CiteRuntimeEngine::CiteprocRs, &items, &cl, &[], true).unwrap();
    let open = ms(t);

    // insert one citation at the start
    let new = CiteCluster::from_ids("new_start", &["it5".to_owned()]);
    let post = ctx(&cl);
    let t = Instant::now();
    let out = rt.session_update_citation(&key, &new, &[], &post, &[], true).unwrap();
    let start = ms(t);
    let start_changes = out.changes.len();
    cl.insert(0, new);

    // insert one citation at the end
    let new = CiteCluster::from_ids("new_end", &["it7".to_owned()]);
    let pre = ctx(&cl);
    let t = Instant::now();
    let out = rt.session_update_citation(&key, &new, &pre, &[], &[], true).unwrap();
    let end = ms(t);
    let end_changes = out.changes.len();
    cl.push(new);

    // edit a citation in the middle (add a locator)
    let mid = cl.len() / 2;
    let mut edited = cl[mid].clone();
    edited.items[0].locator = Some("12".into());
    edited.items[0].label = Some("page".into());
    let all = ctx(&cl);
    let t = Instant::now();
    let out = rt.session_update_citation(&key, &edited, &all[..mid], &all[mid + 1..], &[], true).unwrap();
    let edit = ms(t);
    let edit_changes = out.changes.len();

    println!(
        "{name:10} full {full:7.1} ms | open {open:7.1} | insert start {start:7.1} ({start_changes} changed) | insert end {end:7.1} ({end_changes}) | edit middle {edit:7.1} ({edit_changes})"
    );
}

#[test]
#[ignore]
fn rs_session_edit_timings() {
    time_style("vancouver", VANCOUVER);
    time_style("apa", APA);
}
