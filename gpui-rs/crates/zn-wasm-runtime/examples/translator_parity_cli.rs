//! JSONL CLI runner for benchmarking & differential parity testing of `zn-wasm-runtime`
//! QuickJS-NG Zotero translator host against upstream Zotero `testCases` and Bun `core/src/translate/`.
//!
//! Reads one JSON object per line on stdin and emits one JSON result per line on stdout.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zn_wasm_runtime::{
    TranslatorCatalog, TranslatorRunOptions, run_export_translator_source,
    run_import_translator_source, run_search_translator_source, run_web_translator_with_options,
};

#[derive(Deserialize)]
struct Job {
    id: String,
    mode: String, // "import" | "export" | "web" | "search" | "smoke"
    translator_id: String,
    #[serde(default)]
    translator_label: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    input: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    html: String,
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    search: Value,
    #[serde(default)]
    display_options: Map<String, Value>,
    #[serde(default)]
    allow_network: bool,
    #[serde(default = "default_true")]
    public_only: bool,
    #[serde(default)]
    selected_keys: Option<Vec<String>>,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
struct JobOut {
    id: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    detected_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    choices: Option<Vec<zn_wasm_runtime::TranslatorChoice>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    logs: Vec<String>,
    ms: u128,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut translators_dir: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        if arg == "--translators-dir" {
            if let Some(p) = args.next() {
                translators_dir = Some(PathBuf::from(p));
            }
        }
    }

    let catalog = match translators_dir {
        Some(dir) => TranslatorCatalog::from_dir(&dir),
        None => TranslatorCatalog::discover(),
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let job: Job = match serde_json::from_str(trimmed) {
            Ok(j) => j,
            Err(err) => {
                let res = JobOut {
                    id: String::new(),
                    ok: false,
                    detected_type: None,
                    items: None,
                    choices: None,
                    output: None,
                    error: Some(format!("invalid job JSON: {err}")),
                    logs: Vec::new(),
                    ms: 0,
                };
                let _ = writeln!(out, "{}", serde_json::to_string(&res).unwrap());
                let _ = out.flush();
                continue;
            }
        };

        let t0 = Instant::now();
        let (source, label) = if !job.source.is_empty() {
            (job.source.clone(), job.translator_label.clone())
        } else if let (Some(meta), Ok(src)) = (
            catalog.find_by_id(&job.translator_id),
            catalog.read_source(&job.translator_id),
        ) {
            (
                src,
                if job.translator_label.is_empty() {
                    meta.label.clone()
                } else {
                    job.translator_label.clone()
                },
            )
        } else {
            let res = JobOut {
                id: job.id,
                ok: false,
                detected_type: None,
                items: None,
                choices: None,
                output: None,
                error: Some(format!("translator not found: {}", job.translator_id)),
                logs: Vec::new(),
                ms: t0.elapsed().as_millis(),
            };
            let _ = writeln!(out, "{}", serde_json::to_string(&res).unwrap());
            let _ = out.flush();
            continue;
        };

        let mut opts = TranslatorRunOptions::default();
        opts.allow_network = job.allow_network;
        opts.public_only = job.public_only;
        opts.selected_keys = job.selected_keys;
        opts.display_options = job.display_options;
        opts.catalog = Some(catalog.clone());

        let result = match job.mode.as_str() {
            "import" => run_import_translator_source(
                &source,
                &job.translator_id,
                &label,
                &job.input,
                opts,
            )
            .map(|r| JobOut {
                id: job.id.clone(),
                ok: true,
                detected_type: r.detected_type,
                items: Some(r.items),
                choices: None,
                output: None,
                error: None,
                logs: r.logs,
                ms: t0.elapsed().as_millis(),
            }),
            "export" => run_export_translator_source(
                &source,
                &job.translator_id,
                &label,
                &job.items,
                opts,
            )
            .map(|r| JobOut {
                id: job.id.clone(),
                ok: true,
                detected_type: None,
                items: None,
                choices: None,
                output: Some(r.output),
                error: None,
                logs: r.logs,
                ms: t0.elapsed().as_millis(),
            }),
            "web" | "smoke" => run_web_translator_with_options(
                &source,
                &job.translator_id,
                &label,
                &job.url,
                &job.html,
                opts,
            )
            .map(|r| JobOut {
                id: job.id.clone(),
                ok: true,
                detected_type: r.detected_type,
                items: Some(r.items),
                choices: if r.choices.is_empty() {
                    None
                } else {
                    Some(r.choices)
                },
                output: None,
                error: None,
                logs: r.logs,
                ms: t0.elapsed().as_millis(),
            }),
            "search" => run_search_translator_source(
                &source,
                &job.translator_id,
                &label,
                &job.search,
                opts,
            )
            .map(|r| JobOut {
                id: job.id.clone(),
                ok: true,
                detected_type: r.detected_type,
                items: Some(r.items),
                choices: None,
                output: None,
                error: None,
                logs: r.logs,
                ms: t0.elapsed().as_millis(),
            }),
            other => Err(anyhow::anyhow!("unknown mode: {other}")),
        };

        let out_rec = match result {
            Ok(r) => r,
            Err(err) => JobOut {
                id: job.id,
                ok: false,
                detected_type: None,
                items: None,
                choices: None,
                output: None,
                error: Some(err.to_string()),
                logs: Vec::new(),
                ms: t0.elapsed().as_millis(),
            },
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&out_rec).unwrap());
        let _ = out.flush();
    }
}
