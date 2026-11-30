//! Memory and latency of citeproc-js inside Zinc's citation runtime, one engine per process:
//!
//! `ZN_CITE_JS_ENGINE=v8|quickjs cargo run --release -p zn-cite-runtime --features v8 --example cite_engine_bench`
//!
//! Linux only for memory (reads `/proc/self/status`; resets the peak through `clear_refs`).
//! `ZN_V8_FLAGS` passes V8 flags; `ZN_CITE_V8_WARM_SNAPSHOT=apa` + `ZN_JS_CACHE_DIR` use a
//! snapshot with the APA engine built; a `citeproc_commonjs.v8snap` next to `ZN_CITEPROC_JS`
//! (see `zinc-gpui --precompile-js`) is used when present.

use std::time::Instant;

use serde_json::{Value, json};
use zn_cite_runtime::{
    CiteCluster, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey, ClusterRef,
};

fn status_kb(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

fn rss_mb() -> f64 {
    status_kb("VmRSS:") as f64 / 1024.0
}

fn peak_mb() -> f64 {
    status_kb("VmHWM:") as f64 / 1024.0
}

fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

fn items(n: usize) -> Vec<Value> {
    let fam = ["Smith", "Jones", "Garcia", "Brown", "Lee", "Patel", "Kim", "Nguyen"];
    (0..n)
        .map(|i| {
            json!({
                "id": format!("B{i}"),
                "type": if i % 4 == 3 { "book" } else { "article-journal" },
                "title": format!("Study number {i} of recovery after surgery"),
                "author": [
                    { "family": fam[i % 8], "given": "Jane" },
                    { "family": fam[(i * 3 + 1) % 8], "given": "Alan" }
                ],
                "container-title": "Journal of Tests",
                "publisher": "Test Press",
                "volume": (1 + i % 7).to_string(),
                "page": format!("{}-{}", 10 + i, 20 + i),
                "DOI": format!("10.1000/test.{i}"),
                "issued": { "date-parts": [[2010 + (i % 12) as i64]] },
            })
        })
        .collect()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    // `cite_engine_bench --precompile <citeproc_commonjs.js>`: write the shipped forms and exit.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--precompile") {
        print!("{}", zn_cite_runtime::precompile_citeproc_files(std::path::Path::new(&args[2])).unwrap());
        return;
    }
    let rss_start = rss_mb();
    let t = Instant::now();
    let rt = CiteRuntime::new();
    let backend = rt.js_backend_in_use();
    let init_ms = ms(t);
    let rss_init = rss_mb();
    let three = items(3);
    let fifty = items(50);
    let fmt = |style: &str, its: &[Value]| {
        let out = rt
            .format_items(CiteRuntimeEngine::CiteprocJs, style, its, CiteOutputFormat::Html)
            .unwrap();
        assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocJs);
        out
    };

    let t = Instant::now();
    fmt("apa", &three);
    let first_apa = ms(t);
    let first_total = init_ms + first_apa;
    let rss_apa = rss_mb();
    let warm = median(
        (0..15)
            .map(|_| {
                let t = Instant::now();
                fmt("apa", &three);
                ms(t)
            })
            .collect(),
    );
    let t = Instant::now();
    fmt("vancouver", &three);
    let first_vancouver = ms(t);
    let rss_apa_vanc = rss_mb();

    reset_peak();
    let before_bib = rss_mb();
    let bib50 = median(
        (0..5)
            .map(|_| {
                let t = Instant::now();
                let out = fmt("apa", &fifty);
                assert!(out.bibliography.len() > 5000);
                ms(t)
            })
            .collect(),
    );
    let peak_bib = peak_mb();

    // Document session: 50 citations, then edit the middle one.
    let clusters: Vec<CiteCluster> = (0..50)
        .map(|i| CiteCluster::from_ids(format!("c{i}"), &[format!("B{}", (i * 7) % 50)]))
        .collect();
    let key = CiteSessionKey::new("bench-doc", "apa", None, CiteOutputFormat::Html);
    let t = Instant::now();
    rt.session_open(&key, CiteRuntimeEngine::CiteprocJs, &fifty, &clusters, &[], true)
        .unwrap();
    let open50 = ms(t);
    let refs: Vec<ClusterRef> = clusters.iter().map(|c| (c.id.clone(), 0)).collect();
    let update = median(
        (0..9)
            .map(|k| {
                let mut c = clusters[25].clone();
                c.items[0].locator = Some((k + 1).to_string());
                let t = Instant::now();
                rt.session_update_citation(&key, &c, &refs[..25], &refs[26..], &[], true)
                    .unwrap();
                ms(t)
            })
            .collect(),
    );
    let rss_end = rss_mb();
    std::thread::sleep(std::time::Duration::from_secs(4));
    let rss_idle = rss_mb();
    let peak_all = peak_mb();

    println!(
        "engine={backend:?} flags={:?} warm_snapshot={:?}",
        std::env::var("ZN_V8_FLAGS").unwrap_or_default(),
        std::env::var("ZN_CITE_V8_WARM_SNAPSHOT").unwrap_or_default()
    );
    println!("  citeproc-js: {}", std::env::var("ZN_CITEPROC_JS").unwrap_or_default());
    println!("  RSS start {rss_start:.0} MB | after engine init {rss_init:.0} MB (init {init_ms:.0} ms)");
    println!("  first APA citation {first_apa:.0} ms (cold total incl. init {first_total:.0} ms) | RSS after APA engine {rss_apa:.0} MB");
    println!("  warm 3-item APA {warm:.1} ms | first Vancouver {first_vancouver:.0} ms | RSS after APA+Vancouver {rss_apa_vanc:.0} MB");
    println!("  50-item APA bibliography {bib50:.0} ms | RSS before {before_bib:.0} MB, peak during {peak_bib:.0} MB");
    println!("  session open 50 citations {open50:.0} ms | update middle citation {update:.1} ms | RSS end {rss_end:.0} MB, peak since bib {peak_all:.0} MB, after 4 s idle {rss_idle:.0} MB");
}
