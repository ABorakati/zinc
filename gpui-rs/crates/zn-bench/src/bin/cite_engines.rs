//! `zinc-cite-bench` - citeproc-js vs citeproc-rs (and optionally Hayagriva) timings.
//!
//! Workloads, per style and engine (median and p95 over the iterations):
//!
//! * cold start: a fresh `CiteRuntime` plus the first one-item citation (engine start + style load)
//! * citations: open a document session with 1 / 100 / 1000 clusters (what Word does on load)
//! * bibliography: `format_items` of 100 / 1000 items (one combined citation + the bibliography)
//! * Word refresh: with a document of `--doc-clusters` clusters open, change one item and
//!   re-render (`session_update_items`), and a from-scratch `format_document_once`
//!
//! Run (release only; the numbers are meaningless in debug):
//!   cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench \
//!     --bin zinc-cite-bench -- [--engines js,rs,hayagriva] [--styles apa,vancouver,chicago-note-bibliography] \
//!     [--doc-clusters 200] [--quick] [--json out.json]
//!
//! Cold start is measured once per engine and style before anything else warms the process, so
//! the first engine pays for process-wide one-time costs (the citeproc-rs style cache is shared by
//! the process).

// Match the desktop app's global allocator when benchmarking citation engines.
#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;

use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::{CiteRuntime, CiteSessionKey};

struct Config {
    engines: Vec<CiteRuntimeEngine>,
    styles: Vec<String>,
    doc_clusters: usize,
    quick: bool,
    json_out: Option<String>,
}

fn engine_name(e: CiteRuntimeEngine) -> &'static str {
    match e {
        CiteRuntimeEngine::CiteprocJs => "citeproc-js",
        CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
        CiteRuntimeEngine::Hayagriva => "hayagriva",
    }
}

fn parse_args() -> Result<Config> {
    let mut cfg = Config {
        engines: vec![CiteRuntimeEngine::CiteprocJs, CiteRuntimeEngine::CiteprocRs],
        styles: vec!["apa".into(), "vancouver".into(), "chicago-note-bibliography".into()],
        doc_clusters: 200,
        quick: false,
        json_out: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--engines" => {
                let v = args.next().ok_or_else(|| anyhow!("--engines needs a list"))?;
                cfg.engines = v
                    .split(',')
                    .map(|s| match s.trim() {
                        "js" | "citeproc-js" => Ok(CiteRuntimeEngine::CiteprocJs),
                        "rs" | "citeproc-rs" => Ok(CiteRuntimeEngine::CiteprocRs),
                        "hayagriva" | "hg" => Ok(CiteRuntimeEngine::Hayagriva),
                        other => Err(anyhow!("unknown engine '{other}' (js, rs, hayagriva)")),
                    })
                    .collect::<Result<_>>()?;
            }
            "--styles" => {
                let v = args.next().ok_or_else(|| anyhow!("--styles needs a list"))?;
                cfg.styles = v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
            }
            "--doc-clusters" => {
                cfg.doc_clusters = args
                    .next()
                    .ok_or_else(|| anyhow!("--doc-clusters needs a number"))?
                    .parse()?;
            }
            "--quick" => cfg.quick = true,
            "--json" => cfg.json_out = Some(args.next().ok_or_else(|| anyhow!("--json needs a path"))?),
            "-h" | "--help" => {
                println!("zinc-cite-bench [--engines js,rs,hayagriva] [--styles a,b] [--doc-clusters N] [--quick] [--json path]");
                std::process::exit(0);
            }
            other => bail!("unknown argument '{other}'"),
        }
    }
    if cfg.engines.is_empty() || cfg.styles.is_empty() || cfg.doc_clusters == 0 {
        bail!("need at least one engine, one style and --doc-clusters >= 1");
    }
    Ok(cfg)
}

/// Synthetic CSL-JSON items with enough name/year overlap to exercise disambiguation.
fn synth_items(n: usize) -> Vec<Value> {
    let fam = ["Smith", "Jones", "Garcia", "Brown", "Lee", "Patel", "Kim", "Nguyen", "Okafor", "Rossi"];
    let giv = ["Jane", "Alan", "Maria", "Chris", "Soo", "Ravi"];
    (0..n)
        .map(|i| {
            let mut authors = vec![json!({ "family": fam[i % fam.len()], "given": giv[i % giv.len()] })];
            if i % 3 == 0 {
                authors.push(json!({ "family": fam[(i * 7 + 3) % fam.len()], "given": giv[(i + 2) % giv.len()] }));
            }
            json!({
                "id": format!("B{i}"),
                "type": if i % 5 == 4 { "book" } else { "article-journal" },
                "title": format!("Study number {i} of recovery after surgery"),
                "author": authors,
                "container-title": "Journal of Tests",
                "publisher": "Test Press",
                "volume": (1 + i % 9).to_string(),
                "issue": (1 + i % 4).to_string(),
                "page": format!("{}-{}", 10 + i, 20 + i),
                "DOI": format!("10.1000/test.{i}"),
                "issued": { "date-parts": [[2005 + (i % 15) as i64]] },
            })
        })
        .collect()
}

fn doc_clusters(n: usize, pool: usize, note: bool) -> Vec<CiteCluster> {
    (0..n)
        .map(|j| {
            let mut items = vec![CiteClusterItem { id: format!("B{}", j % pool), ..Default::default() }];
            if j % 4 == 3 {
                items.push(CiteClusterItem {
                    id: format!("B{}", (j * 3 + 1) % pool),
                    locator: Some((j % 40 + 1).to_string()),
                    ..Default::default()
                });
            }
            CiteCluster {
                id: format!("k{j}"),
                items,
                note_index: note.then_some(j as u32 + 1),
                unsorted: false,
            }
        })
        .collect()
}

#[derive(Default)]
struct Results {
    /// (workload, style, engine) -> sample times in ms; `None` when the engine could not run it.
    rows: Vec<(String, String, CiteRuntimeEngine, Result<Vec<f64>, String>)>,
}

impl Results {
    fn add(&mut self, workload: &str, style: &str, engine: CiteRuntimeEngine, r: Result<Vec<f64>, String>) {
        self.rows.push((workload.to_owned(), style.to_owned(), engine, r));
    }
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n % 2 == 1 { s[n / 2] } else { (s[n / 2 - 1] + s[n / 2]) / 2.0 }
}

/// Nearest-rank 95th percentile (equals the maximum below 20 samples).
fn p95(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let rank = ((0.95 * s.len() as f64).ceil() as usize).clamp(1, s.len());
    s[rank - 1]
}

fn collect(iters: usize, mut f: impl FnMut() -> Result<f64>) -> Result<Vec<f64>, String> {
    (0..iters).map(|_| f()).collect::<Result<Vec<_>>>().map_err(|e| format!("{e:#}"))
}

fn main() -> Result<()> {
    let cfg = parse_args()?;
    let (it_small, it_mid, it_big) = if cfg.quick { (5, 3, 1) } else { (20, 7, 3) };
    let mut res = Results::default();

    // 1. Cold start, before anything else warms the process.
    for style in &cfg.styles {
        for &engine in &cfg.engines {
            let items = synth_items(1);
            let r = (|| -> Result<Vec<f64>> {
                let t = Instant::now();
                let rt = CiteRuntime::new();
                let out = rt.format_items(engine, style, &items, CiteOutputFormat::Html)?;
                if out.engine_used != engine {
                    bail!("ran on {:?} instead", out.engine_used);
                }
                Ok(vec![ms_since(t)])
            })()
            .map_err(|e| format!("{e:#}"));
            res.add("cold start (new runtime + first citation)", style, engine, r);
        }
    }

    // 2. Warm workloads on one runtime per engine.
    let pool = synth_items(1000);
    for &engine in &cfg.engines {
        let rt = CiteRuntime::new();
        let catalog = rt.style_catalog();
        for style in &cfg.styles {
            let note = catalog.iter().any(|e| e.id == *style && e.category == "note");
            // Prime: style parse/load and engine caches.
            if let Err(e) = rt.format_items(engine, style, &pool[..3], CiteOutputFormat::Html) {
                let msg = format!("{e:#}");
                for w in ["citations", "bibliography", "word refresh"] {
                    res.add(w, style, engine, Err(msg.clone()));
                }
                continue;
            }

            // Document of N clusters (Word loading a document).
            for (n, iters) in [(1usize, it_small), (100, it_mid), (1000, it_big)] {
                let clusters = doc_clusters(n, 100.min(pool.len()), note);
                let doc = format!("bench-open-{n}-{}", engine_name(engine));
                let key = CiteSessionKey::new(&doc, style, None, CiteOutputFormat::Html);
                let r = collect(iters, || {
                    let t = Instant::now();
                    let out = rt.session_open(&key, engine, &pool[..100], &clusters, &[], true)?;
                    let dt = ms_since(t);
                    if out.engine_used != engine {
                        bail!("ran on {:?} instead", out.engine_used);
                    }
                    Ok(dt)
                });
                rt.session_close(&key);
                res.add(&format!("format {n} cluster(s) + bibliography"), style, engine, r);
            }

            // Bibliography of N items (one combined citation + bibliography).
            for (n, iters) in [(100usize, it_mid), (1000, it_big)] {
                let r = collect(iters, || {
                    let t = Instant::now();
                    let out = rt.format_items(engine, style, &pool[..n], CiteOutputFormat::Html)?;
                    let dt = ms_since(t);
                    if out.engine_used != engine {
                        bail!("ran on {:?} instead", out.engine_used);
                    }
                    Ok(dt)
                });
                res.add(&format!("bibliography of {n} items"), style, engine, r);
            }

            // Word refresh: one item changes, re-render the whole document with positions.
            let n = cfg.doc_clusters;
            let clusters = doc_clusters(n, 100.min(pool.len()), note);
            let doc = format!("bench-refresh-{}", engine_name(engine));
            let key = CiteSessionKey::new(&doc, style, None, CiteOutputFormat::Html);
            let setup = rt.session_open(&key, engine, &pool[..100], &clusters, &[], true);
            match setup {
                Err(e) => {
                    let msg = format!("{e:#}");
                    res.add(&format!("word refresh: edit 1 item, {n} clusters"), style, engine, Err(msg.clone()));
                    res.add(&format!("word refresh: from scratch, {n} clusters"), style, engine, Err(msg));
                }
                Ok(_) => {
                    let mut flip = 0u32;
                    let r = collect(it_mid.max(5), || {
                        flip += 1;
                        let mut item = pool[0].clone();
                        item["title"] = Value::String(format!("Study 0 revised, edit {flip}"));
                        item["issued"] = json!({ "date-parts": [[2000 + (flip % 20) as i64]] });
                        let t = Instant::now();
                        rt.session_update_items(&key, std::slice::from_ref(&item), true)?;
                        Ok(ms_since(t))
                    });
                    res.add(&format!("word refresh: edit 1 item, {n} clusters"), style, engine, r);
                    let r = collect(it_mid, || {
                        let t = Instant::now();
                        rt.format_document_once(&key, engine, &pool[..100], &clusters, &[], true)?;
                        Ok(ms_since(t))
                    });
                    res.add(&format!("word refresh: from scratch, {n} clusters"), style, engine, r);
                }
            }
            rt.session_close(&key);
        }
    }

    // Report: one row per (workload, style), one column pair per engine.
    let mut keys: Vec<(String, String)> = Vec::new();
    for (w, s, _, _) in &res.rows {
        if !keys.iter().any(|(kw, ks)| kw == w && ks == s) {
            keys.push((w.clone(), s.clone()));
        }
    }
    let mut out = String::new();
    out.push_str("| workload | style |");
    for e in &cfg.engines {
        out.push_str(&format!(" {} median ms | {} p95 ms |", engine_name(*e), engine_name(*e)));
    }
    if cfg.engines.contains(&CiteRuntimeEngine::CiteprocJs) && cfg.engines.contains(&CiteRuntimeEngine::CiteprocRs) {
        out.push_str(" rs/js (median) |");
    }
    out.push('\n');
    out.push_str("|---|---|");
    for _ in &cfg.engines {
        out.push_str("--:|--:|");
    }
    if cfg.engines.contains(&CiteRuntimeEngine::CiteprocJs) && cfg.engines.contains(&CiteRuntimeEngine::CiteprocRs) {
        out.push_str("--:|");
    }
    out.push('\n');
    let mut json_rows: Vec<Value> = Vec::new();
    for (w, s) in &keys {
        out.push_str(&format!("| {w} | {s} |"));
        let mut med: Vec<(CiteRuntimeEngine, Option<f64>)> = Vec::new();
        for e in &cfg.engines {
            let hit = res.rows.iter().find(|(rw, rs, re, _)| rw == w && rs == s && re == e);
            match hit {
                Some((_, _, _, Ok(v))) if !v.is_empty() => {
                    let (m, p) = (median(v), p95(v));
                    out.push_str(&format!(" {m:.2} | {p:.2} |"));
                    med.push((*e, Some(m)));
                    json_rows.push(json!({
                        "workload": w, "style": s, "engine": engine_name(*e),
                        "samples": v.len(), "median_ms": m, "p95_ms": p,
                    }));
                }
                Some((_, _, _, Err(msg))) => {
                    let short: String = msg.chars().take(40).collect();
                    out.push_str(&format!(" ERR: {short} | |"));
                    med.push((*e, None));
                    json_rows.push(json!({ "workload": w, "style": s, "engine": engine_name(*e), "error": msg }));
                }
                _ => {
                    out.push_str(" - | - |");
                    med.push((*e, None));
                }
            }
        }
        if cfg.engines.contains(&CiteRuntimeEngine::CiteprocJs) && cfg.engines.contains(&CiteRuntimeEngine::CiteprocRs) {
            let get = |e| med.iter().find(|(x, _)| *x == e).and_then(|(_, m)| *m);
            match (get(CiteRuntimeEngine::CiteprocRs), get(CiteRuntimeEngine::CiteprocJs)) {
                (Some(rs), Some(js)) if js > 0.0 => out.push_str(&format!(" {:.2}x |", rs / js)),
                _ => out.push_str(" - |"),
            }
        }
        out.push('\n');
    }
    println!("{out}");
    println!("(rs/js below 1.00x means citeproc-rs is faster; cold start is a single sample)");

    if let Some(path) = &cfg.json_out {
        std::fs::write(path, serde_json::to_string_pretty(&json!({ "rows": json_rows }))?)?;
        println!("Wrote {path}");
    }
    Ok(())
}
