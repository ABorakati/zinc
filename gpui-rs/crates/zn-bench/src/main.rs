//! `zinc-bench` — Automated Rust benchmark suite for Zinc (`gpui-rs`).
//!
//! Measures core library DB operations, quick/FTS5 search, duplicate detection,
//! citation engine throughput (`citeproc-js` via QuickJS-NG vs pure-Rust Hayagriva),
//! native PDF reader pipeline (open, 2x rasterization, search, intelligence analysis,
//! figure cropping, continuous Reading View reflow), web translator discovery & QuickJS
//! execution, and optional end-to-end GPUI startup + RAM profiling (`--exe`). `--memory` measures
//! the memory of one or two versions while they are used ([`memory`]).

// Pure-Rust mimalloc-style global allocator on desktop; matches `zinc-gpui`.
#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;

mod memory;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::CiteRuntime;
use zn_db::db::collections::list_collections;
use zn_db::db::items::{ListOptions, list_item_groups, list_items};
use zn_db::db::libraries::{USER_LIBRARY, list_libraries};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::db::tags::list_tags;
use zn_ops::duplicates::{DetectOptions, detect_duplicates};
use zn_search::search::fts::{SearchOpts, rebuild_search_index, search_items};
use zn_ui_reader::pdf_engine::{
    NormalizedRect, PageAppearance, PdfDocumentData, crop_figure_from_bgra, rasterize_page,
    rasterize_page_bgra, recolor_rgba_to_bgra,
};
use zn_ui_reader::reading_view::build_structured_blocks;
use zn_ui_reader::references_engine::{extract_figures_from_pdf, extract_references_from_pdf};
use zn_ui_reader::DocumentIntelligence;
use zn_wasm_runtime::{TranslatorCatalog, run_web_translator_source};

const DEFAULT_SYNTHETIC_ITEMS: usize = 5_000;
const DEFAULT_EXE_RUNS: usize = 3;
const DEFAULT_MEMORY_RUNS: usize = 5;
const DEFAULT_EXE_WAIT_SECS: u64 = 5;
const DEFAULT_ITERS: usize = 5;
const WARM_CITE_CALLS: usize = 10;
const DEMO_PDF_TITLE: &str = "Enhanced recovery after surgery protocols in hepatobiliary and liver transplantation: updated consensus guidelines";
const EMBEDDED_METADATA_TRANSLATOR_ID: &str = "951c027d-74ac-47d4-a107-9c3069ab7b48";

// -----------------------------------------------------------------------------
// CLI Parsing & Safety Guard
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliConfig {
    db_path: Option<PathBuf>,
    allow_readonly: bool,
    synthetic: usize,
    exe_path: Option<PathBuf>,
    /// The old and the new version, or one.
    memory: Vec<PathBuf>,
    pdfs: memory::Pdfs,
    /// `None`: the default of `--exe` or `--memory`.
    runs: Option<usize>,
    wait_secs: u64,
    iters: usize,
    json_out: Option<PathBuf>,
    show_help: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            db_path: None,
            allow_readonly: false,
            synthetic: DEFAULT_SYNTHETIC_ITEMS,
            exe_path: None,
            memory: Vec::new(),
            pdfs: memory::Pdfs::default(),
            runs: None,
            wait_secs: DEFAULT_EXE_WAIT_SECS,
            iters: DEFAULT_ITERS,
            json_out: None,
            show_help: false,
        }
    }
}

fn parse_cli_args<I, S>(args: I) -> Result<CliConfig>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut cfg = CliConfig::default();
    let mut iter = args.into_iter().map(Into::into).peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                cfg.show_help = true;
            }
            "--db" => {
                let val = iter
                    .next()
                    .ok_or_else(|| anyhow!("--db requires a file path argument"))?;
                if val.trim().is_empty() {
                    bail!("--db path must not be empty");
                }
                cfg.db_path = Some(PathBuf::from(val));
            }
            "--allow-readonly" => {
                cfg.allow_readonly = true;
            }
            "--synthetic" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--synthetic requires an integer item count"))?;
                let n: usize = raw
                    .parse()
                    .with_context(|| format!("invalid --synthetic value '{raw}'"))?;
                if n == 0 {
                    bail!("--synthetic must be >= 1");
                }
                cfg.synthetic = n;
            }
            "--exe" => {
                let val = iter
                    .next()
                    .ok_or_else(|| anyhow!("--exe requires an executable path argument"))?;
                if val.trim().is_empty() {
                    bail!("--exe path must not be empty");
                }
                cfg.exe_path = Some(PathBuf::from(val));
            }
            "--memory" => {
                while let Some(path) = iter.next_if(|arg| !arg.starts_with('-')) {
                    cfg.memory.push(PathBuf::from(path));
                }
                if !matches!(cfg.memory.len(), 1 | 2) {
                    bail!("--memory requires one zinc-gpui, or the old one and the new one");
                }
            }
            "--pdfs" => {
                let val = iter.next().ok_or_else(|| anyhow!("--pdfs requires mixed, text or scanned"))?;
                cfg.pdfs = memory::Pdfs::parse(&val)?;
            }
            "--runs" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--runs requires a positive integer"))?;
                let r: usize = raw
                    .parse()
                    .with_context(|| format!("invalid --runs value '{raw}'"))?;
                if r == 0 {
                    bail!("--runs must be >= 1");
                }
                cfg.runs = Some(r);
            }
            "--wait" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--wait requires seconds as an integer"))?;
                let w: u64 = raw
                    .parse()
                    .with_context(|| format!("invalid --wait value '{raw}'"))?;
                if w == 0 {
                    bail!("--wait must be >= 1");
                }
                cfg.wait_secs = w;
            }
            "--iters" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| anyhow!("--iters requires a positive integer"))?;
                let k: usize = raw
                    .parse()
                    .with_context(|| format!("invalid --iters value '{raw}'"))?;
                if k == 0 {
                    bail!("--iters must be >= 1");
                }
                cfg.iters = k;
            }
            "--json" => {
                let val = iter
                    .next()
                    .ok_or_else(|| anyhow!("--json requires an output file path"))?;
                if val.trim().is_empty() {
                    bail!("--json path must not be empty");
                }
                cfg.json_out = Some(PathBuf::from(val));
            }
            other => {
                bail!("unknown argument '{other}' (run with --help for usage)");
            }
        }
    }
    Ok(cfg)
}

fn print_help() {
    println!(
        "\
zinc-bench — Automated Rust benchmark suite for Zinc

USAGE:
  zinc-bench [OPTIONS]

OPTIONS:
  --db <path>          Benchmark against a throwaway copy of a real SQLite library
                       (opened strictly read-only). Refuses paths that look like a
                       live library.sqlite unless --allow-readonly is passed.
  --allow-readonly     Override the live library.sqlite path guard for read-only
                       in-process SQL benchmarks (never allowed with --exe).
  --synthetic <N>      Build an in-memory synthetic library with N items (default: {DEFAULT_SYNTHETIC_ITEMS})
                       when --db is not passed.
  --exe <path>         Launch zinc-gpui(.exe) across --runs to measure end-to-end
                       cold/warm window startup and private/working-set RAM.
  --memory <old> [new] Measure only the memory of one or two zinc-gpui(.exe) while they are used:
                       at the start, after 100 papers, with a PDF open, and after 10 PDFs,
                       two rounds. Takes 2 to 3 minutes per run and version. Prints a
                       table for a pull request.
  --pdfs <kind>        PDFs in the made-up library of --memory: mixed (default), text or scanned.
  --runs <R>           Number of launch runs (default: {DEFAULT_EXE_RUNS} for --exe, {DEFAULT_MEMORY_RUNS} for --memory).
  --wait <S>           Seconds to let --exe settle before sampling RAM (default: {DEFAULT_EXE_WAIT_SECS}).
  --iters <K>          Timed iterations per sub-benchmark for p50/mean (default: {DEFAULT_ITERS}).
  --json <path>        Also write the results as JSON to <path>.
  -h, --help           Show this help message."
    );
}

/// Returns `true` if `path` looks like a live `library.sqlite` rather than a throwaway
/// copy whose path contains `temp`, `scratch`, or `copy` (matching `gpui-ui/scripts/memory.ts`).
fn looks_like_live_library_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let ends_with_library = normalized == "library.sqlite" || normalized.ends_with("/library.sqlite");
    let has_safe_marker = normalized.contains("temp")
        || normalized.contains("scratch")
        || normalized.contains("copy");
    ends_with_library && !has_safe_marker
}

/// Enforce the safety guard matching `gpui-ui/scripts/memory.ts`.
fn validate_db_safety_guard(
    db_path: &Path,
    allow_readonly: bool,
    used_with_exe: bool,
) -> Result<()> {
    if looks_like_live_library_path(db_path) {
        if used_with_exe {
            bail!(
                "refusing --db {} with --exe: looks like a live library.sqlite and zinc-gpui opens its DB read-write; pass a VACUUM INTO copy (path containing temp/scratch/copy)",
                db_path.display()
            );
        }
        if !allow_readonly {
            bail!(
                "refusing --db {}: looks like a live library.sqlite; pass a throwaway copy (path containing temp/scratch/copy) or explicitly pass --allow-readonly",
                db_path.display()
            );
        }
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Read-Only SqlBackend Adapter (Guarantees Zero Mutations on Real DBs)
// -----------------------------------------------------------------------------

/// Thin wrapper around `RusqliteBackend` that blocks all data mutations while
/// letting read-only calls like `detect_duplicates` (which calls `CREATE TABLE IF NOT EXISTS
/// duplicate_exclusions`) run safely against an `SQLITE_OPEN_READ_ONLY` handle.
struct ReadOnlySqlAdapter<'a>(&'a RusqliteBackend);

impl SqlBackend for ReadOnlySqlAdapter<'_> {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        match self.0.query_rows(sql, params) {
            Ok(rows) => Ok(rows),
            Err(CoreError::Sql(msg))
                if msg.contains("no such table: duplicate_exclusions")
                    && sql.contains("duplicate_exclusions") =>
            {
                Ok(Vec::new())
            }
            Err(e) => Err(e),
        }
    }

    fn execute(&self, _sql: &str, _params: &[SqlValue]) -> CoreResult<usize> {
        Err(CoreError::Sql(
            "zinc-bench read-only guard: write queries are forbidden".into(),
        ))
    }

    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        let trimmed = sql.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("create table if not exists duplicate_exclusions") {
            return Ok(());
        }
        Err(CoreError::Sql(
            "zinc-bench read-only guard: batch writes are forbidden".into(),
        ))
    }

    fn last_insert_rowid(&self) -> CoreResult<i64> {
        self.0.last_insert_rowid()
    }
}

// -----------------------------------------------------------------------------
// Report & Timing Types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TimingStats {
    iterations: usize,
    p50_ms: f64,
    mean_ms: f64,
    min_ms: f64,
    max_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BenchmarkMetric {
    category: String,
    name: String,
    timing: TimingStats,
    details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExeRunSample {
    run: usize,
    cold: bool,
    window_ms: Option<f64>,
    private_mb: Option<f64>,
    ws_mb: Option<f64>,
    exited_early: bool,
    graceful_close: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExeBenchmarkReport {
    exe_path: String,
    mode: String,
    runs: Vec<ExeRunSample>,
    cold_window_ms: Option<f64>,
    warm_window_p50_ms: Option<f64>,
    warm_window_mean_ms: Option<f64>,
    private_mb_p50: Option<f64>,
    ws_mb_p50: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LibraryMeta {
    source: String,
    item_count: i64,
    collection_count: usize,
    tag_count: usize,
    library_count: usize,
    setup_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BenchmarkReport {
    schema_version: u32,
    timestamp_unix_s: u64,
    platform: String,
    library: LibraryMeta,
    metrics: Vec<BenchmarkMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exe_benchmark: Option<ExeBenchmarkReport>,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn compute_stats(samples_ms: &[f64]) -> TimingStats {
    if samples_ms.is_empty() {
        return TimingStats {
            iterations: 0,
            p50_ms: 0.0,
            mean_ms: 0.0,
            min_ms: 0.0,
            max_ms: 0.0,
        };
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let p50 = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) * 0.5
    };
    let mean = sorted.iter().sum::<f64>() / (n as f64);
    TimingStats {
        iterations: n,
        p50_ms: round3(p50),
        mean_ms: round3(mean),
        min_ms: round3(sorted[0]),
        max_ms: round3(sorted[n - 1]),
    }
}

fn measure_iterations<T, F>(iters: usize, mut f: F) -> Result<(TimingStats, T)>
where
    F: FnMut() -> Result<T>,
{
    let count = iters.max(1);
    let mut samples = Vec::with_capacity(count);
    let mut last_out = None;
    for _ in 0..count {
        let t0 = Instant::now();
        let out = f()?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        samples.push(elapsed_ms);
        last_out = Some(out);
    }
    Ok((
        compute_stats(&samples),
        last_out.expect("at least one iteration executed"),
    ))
}

// -----------------------------------------------------------------------------
// Synthetic Library Generator
// -----------------------------------------------------------------------------

fn build_synthetic_library(item_count: usize) -> Result<(RusqliteBackend, f64)> {
    let t0 = Instant::now();
    let db = RusqliteBackend::open_library(":memory:")
        .map_err(|e| anyhow!("failed to initialize synthetic in-memory DB: {e}"))?;

    const ITEM_TYPES: &[&str] = &[
        "journalArticle",
        "journalArticle",
        "journalArticle",
        "journalArticle",
        "conferencePaper",
        "preprint",
        "book",
        "report",
    ];
    const TOPICS: &[&str] = &[
        "Enhanced recovery after surgery in liver transplantation",
        "Neural architectures for perioperative clinical risk prediction",
        "Hepatobiliary resection outcomes and liver regeneration pathways",
        "Multicenter transplant immunology and graft survival analysis",
        "Self-supervised neural representations for medical imaging",
        "Machine perfusion protocols in extended-criteria donor organs",
        "Biomarker stratification in acute hepatic decompensation",
        "Graph neural networks for molecular docking and drug discovery",
        "Long-term biliary complications following orthotopic liver transplant",
        "Federated clinical trials across hepatology reference centers",
        "Contrastive vision transformers for histopathological grading",
        "Goal-directed fluid therapy in major abdominal surgery",
    ];
    const JOURNALS: &[&str] = &[
        "New England Journal of Medicine",
        "The Lancet",
        "Journal of Hepatology",
        "Liver Transplantation",
        "Nature Medicine",
        "Annals of Surgery",
        "NeurIPS Proceedings",
        "JAMA Surgery",
        "Hepatology",
        "BMJ",
    ];
    const FIRST_NAMES: &[&str] = &[
        "Jane", "Alan", "Maria", "David", "Priya", "Lukas", "Hana", "Omar", "Elena", "Kenji",
        "Sofia", "Marcus",
    ];
    const LAST_NAMES: &[&str] = &[
        "Smith", "Jones", "Patel", "Chen", "Muller", "Tanaka", "Alvarez", "Hassan", "Kowalski",
        "Okafor", "Lindqvist", "Rossi", "Bhattacharya", "Nakamura", "Dubois", "Silva",
    ];
    const TAGS: &[&str] = &[
        "liver",
        "transplant",
        "neural",
        "eras",
        "surgery",
        "clinical-trial",
        "imaging",
        "guideline",
        "biomarker",
        "perfusion",
        "outcomes",
        "deep-learning",
        "meta-analysis",
        "immunology",
        "hepatology",
        "review",
        "cohort",
        "randomized",
        "pediatric",
        "protocol",
    ];
    const COLLECTIONS: &[(&str, &str, Option<&str>)] = &[
        ("COLL0001", "Hepatobiliary Surgery", None),
        ("COLL0002", "Liver Transplantation", Some("COLL0001")),
        ("COLL0003", "Enhanced Recovery Protocols", Some("COLL0001")),
        ("COLL0004", "Clinical Machine Learning", None),
        ("COLL0005", "Neural Imaging Models", Some("COLL0004")),
        ("COLL0006", "Federated Cohorts", Some("COLL0004")),
        ("COLL0007", "Systematic Reviews", None),
        ("COLL0008", "Guidelines & Consensus", None),
        ("COLL0009", "Translational Immunology", None),
        ("COLL0010", "To Read", None),
    ];

    db.begin_transaction()
        .map_err(|e| anyhow!("synthetic tx begin failed: {e}"))?;

    for &(ckey, cname, parent) in COLLECTIONS {
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, 1)",
            &[
                SqlValue::Text(ckey.to_owned()),
                SqlValue::Text(cname.to_owned()),
                parent
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
            ],
        )
        .map_err(|e| anyhow!("insert synthetic collection failed: {e}"))?;
    }

    // Reserve ~2% of items as intentional DOI/title duplicates so duplicate detection finds real sets.
    let dup_stride = 50usize;

    for i in 0..item_count {
        let key = format!("SY{:06}", i + 1);
        let is_dup = i >= dup_stride && i % dup_stride == 0;
        let base_idx = if is_dup { i - 1 } else { i };

        let item_type = ITEM_TYPES[base_idx % ITEM_TYPES.len()];
        let topic = TOPICS[base_idx % TOPICS.len()];
        let variant = base_idx / TOPICS.len();
        let title = format!("{topic}: cohort study #{variant}");

        let a1_f = FIRST_NAMES[base_idx % FIRST_NAMES.len()];
        let a1_l = LAST_NAMES[(base_idx * 3 + 1) % LAST_NAMES.len()];
        let a2_f = FIRST_NAMES[(base_idx * 5 + 2) % FIRST_NAMES.len()];
        let a2_l = LAST_NAMES[(base_idx * 7 + 3) % LAST_NAMES.len()];
        let creators_summary = if base_idx % 3 == 0 {
            format!("{a1_l} et al.")
        } else {
            format!("{a1_l} and {a2_l}")
        };

        let year = 2005 + ((base_idx % 22) as i64);
        let month = 1 + (base_idx % 12);
        let day = 1 + (base_idx % 28);
        let date_str = format!("{year}-{month:02}-{day:02}");
        let journal = JOURNALS[base_idx % JOURNALS.len()];
        let doi = format!("10.1000/zinc.{year}.{base_idx:05}");
        let date_added = format!(
            "2025-{:02}-{:02}T{:02}:{:02}:00Z",
            1 + (i % 12),
            1 + (i % 28),
            i % 24,
            i % 60
        );

        let tag1 = TAGS[base_idx % TAGS.len()];
        let tag2 = TAGS[(base_idx * 3 + 5) % TAGS.len()];
        let col_key = COLLECTIONS[base_idx % COLLECTIONS.len()].0;

        let abstract_note = format!(
            "Prospective study #{base_idx} evaluating {topic} across {journal} cohorts with neural risk scoring and liver transplant follow-up."
        );

        let data = json!({
            "key": key,
            "itemType": item_type,
            "title": title,
            "creators": [
                { "creatorType": "author", "firstName": a1_f, "lastName": a1_l },
                { "creatorType": "author", "firstName": a2_f, "lastName": a2_l }
            ],
            "publicationTitle": journal,
            "volume": format!("{}", 10 + (base_idx % 90)),
            "issue": format!("{}", 1 + (base_idx % 12)),
            "pages": format!("{}-{}", 100 + (base_idx % 400), 112 + (base_idx % 400)),
            "date": date_str,
            "DOI": doi,
            "abstractNote": abstract_note,
            "collections": [col_key],
            "tags": [{ "tag": tag1 }, { "tag": tag2 }],
            "dateAdded": date_added,
            "dateModified": date_added
        });

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id) \
             VALUES(?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, 0, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type.to_owned()),
                SqlValue::Text(title),
                SqlValue::Text(creators_summary),
                SqlValue::Integer(year),
                SqlValue::Text(journal.to_owned()),
                SqlValue::Text(data.to_string()),
                SqlValue::Text(date_added.clone()),
                SqlValue::Text(date_added),
            ],
        )
        .map_err(|e| anyhow!("insert synthetic item failed: {e}"))?;

        db.execute(
            "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(col_key.to_owned()), SqlValue::Text(key.clone())],
        )
        .map_err(|e| anyhow!("insert collection_items failed: {e}"))?;

        db.execute(
            "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
            &[SqlValue::Text(key.clone()), SqlValue::Text(tag1.to_owned())],
        )
        .map_err(|e| anyhow!("insert item_tags failed: {e}"))?;
        if tag2 != tag1 {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[SqlValue::Text(key), SqlValue::Text(tag2.to_owned())],
            )
            .map_err(|e| anyhow!("insert item_tags failed: {e}"))?;
        }
    }

    db.commit()
        .map_err(|e| anyhow!("synthetic tx commit failed: {e}"))?;

    // Build FTS5 `search` and `quick_search` trigram indexes so search benchmarks hit real indexes.
    rebuild_search_index(&db).map_err(|e| anyhow!("rebuild_search_index failed: {e}"))?;

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok((db, round3(elapsed_ms)))
}

// -----------------------------------------------------------------------------
// Sub-Benchmark 1..4: Database, List/Group, Search, Duplicates
// -----------------------------------------------------------------------------

fn bench_db_and_queries(
    db: &dyn SqlBackend,
    db_file_path: Option<&Path>,
    iters: usize,
    metrics: &mut Vec<BenchmarkMetric>,
) -> Result<(i64, usize, usize, usize)> {
    // 1. DB Open & Sidebar Load
    if let Some(path) = db_file_path {
        let path_str = path.to_string_lossy().into_owned();
        let (open_stats, _) = measure_iterations(iters, || {
            let opened = RusqliteBackend::open_readonly(&path_str)
                .map_err(|e| anyhow!("open_readonly failed: {e}"))?;
            // Touch sqlite_master so open includes schema parse.
            let _ = opened
                .query_rows("SELECT count(*) AS n FROM sqlite_master", &[])
                .map_err(|e| anyhow!("schema touch failed: {e}"))?;
            Ok(())
        })?;
        metrics.push(BenchmarkMetric {
            category: "DB & Sidebar".into(),
            name: "open_readonly".into(),
            timing: open_stats,
            details: format!("path={}", path.file_name().unwrap_or_default().to_string_lossy()),
        });
    }

    let (sidebar_stats, (colls_n, tags_n, libs_n)) = measure_iterations(iters, || {
        let colls =
            list_collections(db, USER_LIBRARY).map_err(|e| anyhow!("list_collections: {e}"))?;
        let tags = list_tags(db, USER_LIBRARY).map_err(|e| anyhow!("list_tags: {e}"))?;
        let libs = list_libraries(db, false).map_err(|e| anyhow!("list_libraries: {e}"))?;
        Ok((colls.len(), tags.len(), libs.len()))
    })?;
    metrics.push(BenchmarkMetric {
        category: "DB & Sidebar".into(),
        name: "sidebar load (colls+tags+libs)".into(),
        timing: sidebar_stats,
        details: format!("{colls_n} colls, {tags_n} tags, {libs_n} libs"),
    });

    // 2. List & Group Queries
    let page_opts = ListOptions {
        limit: Some(200),
        offset: Some(0),
        sort: Some("dateAdded".into()),
        dir: Some("desc".into()),
        ..Default::default()
    };
    let (page_stats, (page_len, total_items)) = measure_iterations(iters, || {
        let res = list_items(db, &page_opts).map_err(|e| anyhow!("list_items(200): {e}"))?;
        Ok((res.items.len(), res.total))
    })?;
    metrics.push(BenchmarkMetric {
        category: "List & Group".into(),
        name: "list_items (page of 200)".into(),
        timing: page_stats,
        details: format!("{page_len} / {total_items} items"),
    });

    let (scan_stats, scanned) = measure_iterations(iters.min(3), || {
        let mut offset = 0i64;
        let mut fetched = 0usize;
        loop {
            let opts = ListOptions {
                limit: Some(1000),
                offset: Some(offset),
                sort: Some("dateAdded".into()),
                dir: Some("desc".into()),
                ..Default::default()
            };
            let res = list_items(db, &opts).map_err(|e| anyhow!("list_items(scan): {e}"))?;
            let got = res.items.len();
            fetched += got;
            if got < 1000 || (fetched as i64) >= res.total {
                break;
            }
            offset += 1000;
        }
        Ok(fetched)
    })?;
    metrics.push(BenchmarkMetric {
        category: "List & Group".into(),
        name: "list_items (full scan)".into(),
        timing: scan_stats,
        details: format!("{scanned} items fetched"),
    });

    let base_opts = ListOptions::default();
    let (year_grp_stats, year_groups) = measure_iterations(iters, || {
        let g = list_item_groups(db, "year", Some("desc"), &base_opts)
            .map_err(|e| anyhow!("list_item_groups(year): {e}"))?;
        Ok(g.groups.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "List & Group".into(),
        name: "list_item_groups (year)".into(),
        timing: year_grp_stats,
        details: format!("{year_groups} year buckets"),
    });

    let (type_grp_stats, type_groups) = measure_iterations(iters, || {
        let g = list_item_groups(db, "itemType", Some("asc"), &base_opts)
            .map_err(|e| anyhow!("list_item_groups(itemType): {e}"))?;
        Ok(g.groups.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "List & Group".into(),
        name: "list_item_groups (itemType)".into(),
        timing: type_grp_stats,
        details: format!("{type_groups} item types"),
    });

    // 3. Search Latency: Quick Search (`titleCreatorYear`) + FTS5 Full-Text Search
    for query in ["liver", "transplant", "neural"] {
        let q_opts = ListOptions {
            q: Some(query.to_owned()),
            qmode: Some("titleCreatorYear".into()),
            limit: Some(200),
            offset: Some(0),
            ..Default::default()
        };
        let (quick_stats, quick_total) = measure_iterations(iters, || {
            let res = list_items(db, &q_opts)
                .map_err(|e| anyhow!("quick search '{query}' failed: {e}"))?;
            Ok(res.total)
        })?;
        metrics.push(BenchmarkMetric {
            category: "Search".into(),
            name: format!("quick search \"{query}\""),
            timing: quick_stats,
            details: format!("{quick_total} matches (titleCreatorYear)"),
        });
    }

    for qmode in ["fields", "everything"] {
        for query in ["liver", "transplant", "neural"] {
            let q_opts = ListOptions {
                q: Some(query.to_owned()),
                qmode: Some(qmode.to_owned()),
                limit: Some(200),
                offset: Some(0),
                ..Default::default()
            };
            let (stats, total) = measure_iterations(iters, || {
                let res = list_items(db, &q_opts)
                    .map_err(|e| anyhow!("quick search '{query}' ({qmode}) failed: {e}"))?;
                Ok(res.total)
            })?;
            metrics.push(BenchmarkMetric {
                category: "Search".into(),
                name: format!("quick search \"{query}\" ({qmode})"),
                timing: stats,
                details: format!("{total} matches ({qmode})"),
            });
        }
    }

    for query in ["liver", "transplant", "neural"] {
        let fts_opts = SearchOpts {
            limit: Some(50),
            offset: Some(0),
            library: Some(USER_LIBRARY),
        };
        let (fts_stats, fts_total) = measure_iterations(iters, || {
            let res = search_items(db, query, fts_opts)
                .map_err(|e| anyhow!("FTS5 search '{query}' failed: {e}"))?;
            Ok(res.total)
        })?;
        metrics.push(BenchmarkMetric {
            category: "Search".into(),
            name: format!("FTS5 search \"{query}\""),
            timing: fts_stats,
            details: format!("{fts_total} hits"),
        });
    }

    // 4. Duplicate Detection
    let dup_opts = DetectOptions {
        include_summary: true,
        library: Some(USER_LIBRARY),
    };
    let (dup_stats, dup_groups) = measure_iterations(iters.min(3), || {
        let list =
            detect_duplicates(db, dup_opts).map_err(|e| anyhow!("detect_duplicates failed: {e}"))?;
        Ok(list.total)
    })?;
    metrics.push(BenchmarkMetric {
        category: "Duplicates".into(),
        name: "detect_duplicates".into(),
        timing: dup_stats,
        details: format!("{dup_groups} duplicate groups"),
    });

    Ok((total_items, colls_n, tags_n, libs_n))
}

// -----------------------------------------------------------------------------
// Sub-Benchmark 5: Citation Engine Throughput
// -----------------------------------------------------------------------------

fn sample_citation_items() -> Vec<Value> {
    vec![
        json!({
            "key": "BENCH001",
            "itemType": "journalArticle",
            "title": "Enhanced recovery after surgery in liver transplantation: multicenter consensus",
            "creators": [
                { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" },
                { "creatorType": "author", "firstName": "Priya", "lastName": "Patel" }
            ],
            "publicationTitle": "New England Journal of Medicine",
            "journalAbbreviation": "N Engl J Med",
            "volume": "388",
            "issue": "5",
            "pages": "412-424",
            "date": "2023-02-02",
            "DOI": "10.1056/NEJMoa2300001"
        }),
        json!({
            "key": "BENCH002",
            "itemType": "book",
            "title": "Principles of Hepatobiliary Surgery",
            "creators": [
                { "creatorType": "author", "firstName": "Seymour", "lastName": "Schwartz" }
            ],
            "publisher": "McGraw-Hill",
            "place": "New York",
            "date": "2021",
            "edition": "11",
            "ISBN": "978-1-259-83535-3"
        }),
    ]
}

fn bench_citations(metrics: &mut Vec<BenchmarkMetric>) -> Result<()> {
    let items = sample_citation_items();

    // Cold init + first APA format with citeproc-js (QuickJS-NG)
    let cold_t0 = Instant::now();
    let runtime = CiteRuntime::new();
    let cold_res = runtime.format_items(
        CiteRuntimeEngine::CiteprocJs,
        "apa",
        &items,
        CiteOutputFormat::Text,
    )?;
    let cold_ms = cold_t0.elapsed().as_secs_f64() * 1000.0;
    let engine_label = match cold_res.engine_used {
        CiteRuntimeEngine::CiteprocJs => "QuickJS-NG",
        CiteRuntimeEngine::Hayagriva => "Hayagriva fallback (citeproc_commonjs.js missing)",
        CiteRuntimeEngine::CiteprocRs => "citeproc-rs (pure Rust)",
    };
    metrics.push(BenchmarkMetric {
        category: "Citations".into(),
        name: "citeproc-js cold init + APA".into(),
        timing: compute_stats(&[cold_ms]),
        details: format!("{engine_label}, {} chars", cold_res.bibliography.len()),
    });

    // Warm APA (10 calls)
    let (apa_stats, apa_len) = measure_iterations(WARM_CITE_CALLS, || {
        let out = runtime.format_items(
            CiteRuntimeEngine::CiteprocJs,
            "apa",
            &items,
            CiteOutputFormat::Text,
        )?;
        Ok(out.bibliography.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "Citations".into(),
        name: "citeproc-js warm APA".into(),
        timing: apa_stats,
        details: format!("{WARM_CITE_CALLS} calls ({engine_label}), {apa_len} chars"),
    });

    // Prime Vancouver once, then measure warm Vancouver (10 calls)
    let _ = runtime.format_items(
        CiteRuntimeEngine::CiteprocJs,
        "vancouver",
        &items,
        CiteOutputFormat::Text,
    )?;
    let (van_stats, van_len) = measure_iterations(WARM_CITE_CALLS, || {
        let out = runtime.format_items(
            CiteRuntimeEngine::CiteprocJs,
            "vancouver",
            &items,
            CiteOutputFormat::Text,
        )?;
        Ok(out.bibliography.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "Citations".into(),
        name: "citeproc-js warm Vancouver".into(),
        timing: van_stats,
        details: format!("{WARM_CITE_CALLS} calls ({engine_label}), {van_len} chars"),
    });

    // Pure-Rust Hayagriva warm APA (prime once, then 10 calls)
    let _ = runtime.format_items(
        CiteRuntimeEngine::Hayagriva,
        "apa",
        &items,
        CiteOutputFormat::Text,
    )?;
    let (haya_stats, haya_len) = measure_iterations(WARM_CITE_CALLS, || {
        let out = runtime.format_items(
            CiteRuntimeEngine::Hayagriva,
            "apa",
            &items,
            CiteOutputFormat::Text,
        )?;
        Ok(out.bibliography.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "Citations".into(),
        name: "Hayagriva warm APA (Rust)".into(),
        timing: haya_stats,
        details: format!("{WARM_CITE_CALLS} calls (pure Rust), {haya_len} chars"),
    });

    Ok(())
}

// -----------------------------------------------------------------------------
// Sub-Benchmark 6: PDF Reader Pipeline (Built-in 3-Page Demo PDF)
// -----------------------------------------------------------------------------

fn bench_pdf_reader(iters: usize, metrics: &mut Vec<BenchmarkMetric>) -> Result<()> {
    // 1. Document open + word extraction
    let (open_stats, doc) = measure_iterations(iters.min(3), || {
        Ok(PdfDocumentData::load(None, DEMO_PDF_TITLE))
    })?;
    let total_words: usize = doc.page_words.iter().map(Vec::len).sum();
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "demo PDF open + word extract".into(),
        timing: open_stats,
        details: format!("{} pages, {total_words} words", doc.page_count()),
    });

    // 2. Page 1 rasterization at 2x HiDPI
    let (rast_stats, rast_ok) = measure_iterations(iters.min(3), || {
        let img = rasterize_page(&doc.bytes, 0, 2.0, 0, PageAppearance::Normal)
            .ok_or_else(|| anyhow!("page 1 2x rasterization returned None"))?;
        Ok(img.size(0))
    })?;
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "page 1 rasterize (2x HiDPI)".into(),
        timing: rast_stats,
        details: format!("{}x{} px BGRA", rast_ok.width.0, rast_ok.height.0),
    });

    // 3. Full-document text search
    let (search_stats, hit_count) = measure_iterations(iters, || {
        let hits = doc.search_document("enhanced recovery");
        Ok(hits.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "full-document text search".into(),
        timing: search_stats,
        details: format!("{hit_count} matches"),
    });

    // 4. Reference / Figure / Citation intelligence analysis
    let (intel_stats, (refs_n, figs, cites_n, mentions_n)) = measure_iterations(iters, || {
        let refs = extract_references_from_pdf(&doc);
        let figures = extract_figures_from_pdf(&doc);
        let author_year_idx: Vec<(usize, String, Option<String>)> = refs
            .iter()
            .filter_map(|r| {
                let surname = r
                    .authors
                    .first()?
                    .split([',', ' '])
                    .next()?
                    .trim()
                    .to_lowercase();
                if surname.len() >= 2 {
                    Some((r.index, surname, r.year.clone()))
                } else {
                    None
                }
            })
            .collect();
        let intel = DocumentIntelligence::analyze(&doc, &author_year_idx);
        let cites: usize = intel.citations_by_page.iter().map(Vec::len).sum();
        let mentions: usize = intel.mentions_by_page.iter().map(Vec::len).sum();
        Ok((refs.len(), figures, cites, mentions))
    })?;
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "refs/figures/citations analysis".into(),
        timing: intel_stats,
        details: format!(
            "{refs_n} refs, {} figs, {cites_n} cites, {mentions_n} fig mentions",
            figs.len()
        ),
    });

    // 5. Figure 1 bitmap crop
    let (fig_page, fig_rect, fig_label) = figs
        .first()
        .map(|f| (f.page_index, f.rect, f.id.clone()))
        .unwrap_or((
            1.min(doc.page_count().saturating_sub(1)),
            NormalizedRect {
                x: 0.1,
                y: 0.25,
                w: 0.8,
                h: 0.22,
            },
            "Figure 1 (fallback)".into(),
        ));
    let (crop_stats, crop_size) = measure_iterations(iters.min(3), || {
        let img = doc
            .crop_region_image(fig_page, fig_rect, 2.0)
            .ok_or_else(|| anyhow!("Figure 1 bitmap crop returned None"))?;
        Ok(img.size(0))
    })?;
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "Figure 1 bitmap crop (2x)".into(),
        timing: crop_stats,
        details: format!(
            "{fig_label} p.{}, {}x{} px",
            fig_page + 1,
            crop_size.width.0,
            crop_size.height.0
        ),
    });

    // 5b. Pixel-kernel microbenchmarks: `recolor_rgba_to_bgra` (Normal/Dark/Sepia) and `crop_figure_from_bgra`
    if let Some((pw, ph, page_bgra)) =
        rasterize_page_bgra(&doc.bytes, fig_page, 2.0, 0, PageAppearance::Normal)
    {
        let mpx = (pw as f64) * (ph as f64) / 1_000_000.0;
        for appearance in [
            PageAppearance::Normal,
            PageAppearance::Dark,
            PageAppearance::Sepia,
        ] {
            let mut scratch = page_bgra.clone();
            let (recolor_stats, _) = measure_iterations(iters.max(5), || {
                recolor_rgba_to_bgra(&mut scratch, appearance);
                std::hint::black_box(scratch[0]);
                Ok(())
            })?;
            metrics.push(BenchmarkMetric {
                category: "PDF Reader".into(),
                name: format!("recolor_rgba_to_bgra ({})", appearance.label()),
                timing: recolor_stats,
                details: format!("{pw}x{ph} ({mpx:.2} Mpx)"),
            });
        }

        let (fig_crop_stats, fig_crop_sz) = measure_iterations(iters.max(5), || {
            let img = crop_figure_from_bgra(pw, ph, &page_bgra, fig_rect)
                .ok_or_else(|| anyhow!("crop_figure_from_bgra returned None"))?;
            Ok(img.size(0))
        })?;
        metrics.push(BenchmarkMetric {
            category: "PDF Reader".into(),
            name: "crop_figure_from_bgra (2x, in-memory)".into(),
            timing: fig_crop_stats,
            details: format!(
                "{pw}x{ph} -> {}x{} px",
                fig_crop_sz.width.0, fig_crop_sz.height.0
            ),
        });
    }

    // 6. Continuous Reading View structured reflow
    let (reflow_stats, block_count) = measure_iterations(iters, || {
        let blocks = build_structured_blocks(&doc);
        Ok(blocks.len())
    })?;
    metrics.push(BenchmarkMetric {
        category: "PDF Reader".into(),
        name: "Reading View structured reflow".into(),
        timing: reflow_stats,
        details: format!("{block_count} reflow blocks"),
    });

    Ok(())
}

// -----------------------------------------------------------------------------
// Sub-Benchmark 7: Web Translator Sandbox (zn-wasm-runtime)
// -----------------------------------------------------------------------------

const SCHOLARLY_TEST_HTML: &str = r#"<!doctype html>
<html>
<head>
    <title>Enhanced Recovery After Liver Transplantation</title>
    <meta name="citation_title" content="Enhanced Recovery After Liver Transplantation">
    <meta name="citation_author" content="Smith, Jane">
    <meta name="citation_author" content="Jones, Alan B.">
    <meta name="citation_journal_title" content="Journal of Hepatology">
    <meta name="citation_publication_date" content="2024/06/15">
    <meta name="citation_volume" content="80">
    <meta name="citation_issue" content="6">
    <meta name="citation_firstpage" content="910">
    <meta name="citation_lastpage" content="922">
    <meta name="citation_doi" content="10.1016/j.jhep.2024.06.001">
    <meta name="citation_keywords" content="liver transplantation; enhanced recovery">
    <meta name="DC.title" content="Enhanced Recovery After Liver Transplantation">
</head>
<body>
    <article>
        <h1>Enhanced Recovery After Liver Transplantation</h1>
        <p>Standardised perioperative pathways improve recovery outcomes.</p>
    </article>
</body>
</html>"#;

const FALLBACK_TRANSLATOR_SRC: &str = r#"{
    "translatorID": "99999999-8888-7777-6666-555555555555",
    "label": "Bench Scholar Translator",
    "target": "^https?://journal\\.example\\.org/",
    "priority": 100,
    "translatorType": 4
}
function detectWeb(doc, url) {
    return doc.querySelector("meta[name='citation_title']") ? "journalArticle" : false;
}
function doWeb(doc, url) {
    var item = new Zotero.Item("journalArticle");
    item.title = ZU.trimInternal(ZU.xpathText(doc, '//meta[@name="citation_title"]/@content'));
    item.publicationTitle = attr(doc, 'meta[name="citation_journal_title"]', 'content');
    item.date = ZU.strToISO(ZU.xpathText(doc, '//meta[@name="citation_publication_date"]/@content'));
    item.DOI = attr(doc, 'meta[name="citation_doi"]', 'content');
    item.url = url;
    item.complete();
}
"#;

fn bench_web_translators(iters: usize, metrics: &mut Vec<BenchmarkMetric>) -> Result<()> {
    let (disc_stats, catalog) = measure_iterations(iters.min(3), || Ok(TranslatorCatalog::discover()))?;
    let count = catalog.count();
    metrics.push(BenchmarkMetric {
        category: "Translators".into(),
        name: "TranslatorCatalog::discover()".into(),
        timing: disc_stats,
        details: format!("{count} .js translator headers"),
    });

    let use_real_em = catalog.find_by_id(EMBEDDED_METADATA_TRANSLATOR_ID).is_some();
    let (exec_stats, (label, item_count)) = measure_iterations(iters, || {
        if use_real_em {
            let res = catalog.run_web_translator(
                EMBEDDED_METADATA_TRANSLATOR_ID,
                "https://journal.example.org/articles/eras-2024",
                SCHOLARLY_TEST_HTML,
                false,
            )?;
            Ok(("Embedded Metadata.js", res.items.len()))
        } else {
            let res = run_web_translator_source(
                FALLBACK_TRANSLATOR_SRC,
                "99999999-8888-7777-6666-555555555555",
                "Bench Scholar Translator",
                "https://journal.example.org/articles/eras-2024",
                SCHOLARLY_TEST_HTML,
                false,
            )?;
            Ok(("synthetic QuickJS translator", res.items.len()))
        }
    })?;
    metrics.push(BenchmarkMetric {
        category: "Translators".into(),
        name: "QuickJS-NG web translator exec".into(),
        timing: exec_stats,
        details: format!("{label}, {item_count} item(s)"),
    });

    Ok(())
}

// -----------------------------------------------------------------------------
// Optional End-to-End GPUI Process Startup & RAM Profiling (--exe)
// -----------------------------------------------------------------------------

#[cfg(target_os = "windows")]
const WIN_MEASURE_PS1: &str = r#"
param([string]$Exe, [string]$Db, [int]$WaitS, [string]$OutLog, [string]$ErrLog)
$ErrorActionPreference = 'Stop'
Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class ZnBenchWin {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_MEMORY_COUNTERS_EX {
        public uint cb;
        public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize;
        public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPeakPagedPoolUsage;
        public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaPeakNonPagedPoolUsage;
        public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage;
        public UIntPtr PeakPagefileUsage;
        public UIntPtr PrivateUsage;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetWindowText(IntPtr hWnd, System.Text.StringBuilder text, int count);
    [DllImport("psapi.dll", SetLastError = true)]
    static extern bool GetProcessMemoryInfo(IntPtr hProcess, out PROCESS_MEMORY_COUNTERS_EX counters, uint size);
    public static HashSet<uint> VisibleWindowPids() {
        var set = new HashSet<uint>();
        var sb = new System.Text.StringBuilder(256);
        EnumWindows((h, l) => {
            if (IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) {
                sb.Clear();
                int len = GetWindowText(h, sb, sb.Capacity);
                if (len > 0 && sb.ToString().Equals("Zinc", StringComparison.Ordinal)) {
                    uint pid;
                    GetWindowThreadProcessId(h, out pid);
                    set.Add(pid);
                }
            }
            return true;
        }, IntPtr.Zero);
        return set;
    }
    public static double[] SampleMemoryMB(IntPtr hProcess) {
        PROCESS_MEMORY_COUNTERS_EX c = new PROCESS_MEMORY_COUNTERS_EX();
        c.cb = (uint)Marshal.SizeOf(typeof(PROCESS_MEMORY_COUNTERS_EX));
        if (!GetProcessMemoryInfo(hProcess, out c, c.cb)) { return null; }
        double priv = ((double)c.PrivateUsage.ToUInt64()) / (1024.0 * 1024.0);
        double ws = ((double)c.WorkingSetSize.ToUInt64()) / (1024.0 * 1024.0);
        return new double[] { Math.Round(priv, 2), Math.Round(ws, 2) };
    }
}
"@
$argList = if ($Db) { @('--db', $Db) } else { @('--demo') }
$env:ZN_AUTOMATION = '1'
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$proc = Start-Process -FilePath $Exe -ArgumentList $argList -PassThru -RedirectStandardOutput $OutLog -RedirectStandardError $ErrLog
$windowMs = $null
$exitedEarly = $false
while ($sw.Elapsed.TotalSeconds -lt $WaitS) {
    if ($proc.HasExited) { $exitedEarly = $true; break }
    if ($null -eq $windowMs) {
        $vis = [ZnBenchWin]::VisibleWindowPids()
        if ($vis.Contains([uint32]$proc.Id)) {
            $windowMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
        }
        Start-Sleep -Milliseconds 10
    } else {
        Start-Sleep -Milliseconds 150
    }
}
$privMb = $null
$wsMb = $null
if (-not $proc.HasExited) {
    $mem = [ZnBenchWin]::SampleMemoryMB($proc.Handle)
    if ($mem) {
        $privMb = $mem[0]
        $wsMb = $mem[1]
    } else {
        $gp = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
        if ($gp) {
            $privMb = [math]::Round($gp.PrivateMemorySize64 / 1MB, 2)
            $wsMb = [math]::Round($gp.WorkingSet64 / 1MB, 2)
        }
    }
}
$graceful = $false
if (-not $proc.HasExited) {
    [void]$proc.CloseMainWindow()
    $null = $proc.WaitForExit(3500)
    $graceful = $proc.HasExited
    if (-not $proc.HasExited) {
        & taskkill /PID $proc.Id /T /F | Out-Null
    }
}
[pscustomobject]@{
    windowMs = $windowMs
    privateMb = $privMb
    wsMb = $wsMb
    exitedEarly = $exitedEarly
    gracefulClose = $graceful
} | ConvertTo-Json -Compress
"#;

#[cfg(target_os = "windows")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WinMeasureOutput {
    window_ms: Option<f64>,
    private_mb: Option<f64>,
    ws_mb: Option<f64>,
    exited_early: bool,
    graceful_close: bool,
}

#[cfg(target_os = "windows")]
fn measure_exe_single_run(
    exe: &Path,
    db: Option<&Path>,
    wait_secs: u64,
    run_idx: usize,
) -> Result<ExeRunSample> {
    let dir = std::env::temp_dir().join("zinc-bench-exe");
    fs::create_dir_all(&dir)?;
    let ps1 = dir.join("measure_win.ps1");
    fs::write(&ps1, WIN_MEASURE_PS1)?;
    let out_log = dir.join(format!("run_{run_idx}.out.log"));
    let err_log = dir.join(format!("run_{run_idx}.err.log"));

    let shell = if Command::new("pwsh").arg("-Version").output().is_ok() {
        "pwsh"
    } else {
        "powershell"
    };

    let output = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&ps1)
        .arg("-Exe")
        .arg(exe)
        .arg("-Db")
        .arg(db.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())
        .arg("-WaitS")
        .arg(wait_secs.to_string())
        .arg("-OutLog")
        .arg(&out_log)
        .arg("-ErrLog")
        .arg(&err_log)
        .output()
        .with_context(|| format!("failed to launch {shell} measurement helper"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("Windows exe measurement failed (exit {:?}): {stderr}", output.status.code());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let last_line = stdout
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| anyhow!("Windows exe measurement produced empty stdout"))?;
    let parsed: WinMeasureOutput = serde_json::from_str(last_line)
        .with_context(|| format!("failed to parse measurement JSON: {last_line}"))?;

    Ok(ExeRunSample {
        run: run_idx,
        cold: run_idx == 1,
        window_ms: parsed.window_ms,
        private_mb: parsed.private_mb,
        ws_mb: parsed.ws_mb,
        exited_early: parsed.exited_early,
        graceful_close: parsed.graceful_close,
    })
}

#[cfg(not(target_os = "windows"))]
fn sample_unix_memory_mb(pid: u32) -> (Option<f64>, Option<f64>) {
    // Prefer /proc/<pid>/status on Linux (RssAnon = private, VmRSS = working set).
    if let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) {
        let mut rss_kb: Option<f64> = None;
        let mut anon_kb: Option<f64> = None;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss_kb = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok());
            } else if let Some(rest) = line.strip_prefix("RssAnon:") {
                anon_kb = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok());
            }
        }
        let ws = rss_kb.map(|k| round3(k / 1024.0));
        let priv_mb = anon_kb.or(rss_kb).map(|k| round3(k / 1024.0));
        return (priv_mb, ws);
    }

    // Fallback to `ps -o rss= -p <pid>` on macOS / BSD for the working set. The resident size of macOS
    // leaves out compressed memory and counts shared files, so private is the physical footprint.
    if let Ok(out) = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            if let Some(kb) = txt.trim().parse::<f64>().ok() {
                let mb = round3(kb / 1024.0);
                let private = memory::usage::of_process(pid).ok().flatten().map(|usage| round3(usage.total));
                return (private, Some(mb));
            }
        }
    }
    (None, None)
}

#[cfg(not(target_os = "windows"))]
fn measure_exe_single_run(
    exe: &Path,
    db: Option<&Path>,
    wait_secs: u64,
    run_idx: usize,
) -> Result<ExeRunSample> {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    let mut cmd = Command::new(exe);
    if let Some(db_path) = db {
        cmd.arg("--db").arg(db_path);
    } else {
        cmd.arg("--demo");
    }
    // Benchmark runs must not reuse or overwrite the user's remembered window position.
    cmd.env("ZN_AUTOMATION", "1");
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let t0 = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", exe.display()))?;
    let pid = child.id();

    let win_ms: Arc<Mutex<Option<f64>>> = Arc::new(Mutex::new(None));
    let win_ms_bg = Arc::clone(&win_ms);
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if line.contains("Window ready") {
                    let mut guard = win_ms_bg.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(round3(t0.elapsed().as_secs_f64() * 1000.0));
                    }
                    break;
                }
            }
        });
    }

    let mut exited_early = false;
    while t0.elapsed() < Duration::from_secs(wait_secs) {
        if child.try_wait()?.is_some() {
            exited_early = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let (private_mb, ws_mb) = if !exited_early {
        sample_unix_memory_mb(pid)
    } else {
        (None, None)
    };

    let mut graceful_close = false;
    if !exited_early {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        for _ in 0..30 {
            if child.try_wait()?.is_some() {
                graceful_close = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !graceful_close {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    let window_ms = *win_ms.lock().unwrap();
    Ok(ExeRunSample {
        run: run_idx,
        cold: run_idx == 1,
        window_ms,
        private_mb,
        ws_mb,
        exited_early,
        graceful_close,
    })
}

fn bench_exe_startup_and_ram(
    exe: &Path,
    db: Option<&Path>,
    runs: usize,
    wait_secs: u64,
) -> Result<ExeBenchmarkReport> {
    if !exe.is_file() {
        bail!("--exe target does not exist or is not a file: {}", exe.display());
    }
    let mut samples = Vec::with_capacity(runs);
    for i in 1..=runs {
        let sample = measure_exe_single_run(exe, db, wait_secs, i)?;
        samples.push(sample);
        if i < runs {
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
    }

    let cold_window_ms = samples.first().and_then(|s| s.window_ms);
    let warm_windows: Vec<f64> = samples
        .iter()
        .skip(1)
        .filter_map(|s| s.window_ms)
        .collect();
    let warm_stats = if warm_windows.is_empty() {
        None
    } else {
        Some(compute_stats(&warm_windows))
    };
    let priv_vals: Vec<f64> = samples.iter().filter_map(|s| s.private_mb).collect();
    let ws_vals: Vec<f64> = samples.iter().filter_map(|s| s.ws_mb).collect();

    Ok(ExeBenchmarkReport {
        exe_path: exe.display().to_string(),
        mode: match db {
            Some(p) => format!("--db {}", p.display()),
            None => "--demo".into(),
        },
        runs: samples,
        cold_window_ms,
        warm_window_p50_ms: warm_stats.as_ref().map(|s| s.p50_ms),
        warm_window_mean_ms: warm_stats.as_ref().map(|s| s.mean_ms),
        private_mb_p50: if priv_vals.is_empty() {
            None
        } else {
            Some(compute_stats(&priv_vals).p50_ms)
        },
        ws_mb_p50: if ws_vals.is_empty() {
            None
        } else {
            Some(compute_stats(&ws_vals).p50_ms)
        },
    })
}

// -----------------------------------------------------------------------------
// Aligned Markdown Rendering
// -----------------------------------------------------------------------------

fn format_markdown_table(headers: &[&str], rows: &[Vec<String>], right_align: &[bool]) -> String {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(cols) {
            widths[c] = widths[c].max(cell.chars().count());
        }
    }

    let mut out = String::new();
    // Header row
    out.push('|');
    for (c, h) in headers.iter().enumerate() {
        let w = widths[c];
        if *right_align.get(c).unwrap_or(&false) {
            let _ = write!(out, " {:>w$} |", h);
        } else {
            let _ = write!(out, " {:<w$} |", h);
        }
    }
    out.push('\n');

    // Separator row
    out.push('|');
    for (c, &w) in widths.iter().enumerate() {
        let dashes = "-".repeat(w.max(3));
        if *right_align.get(c).unwrap_or(&false) {
            let _ = write!(out, " {dashes}:|");
        } else {
            let _ = write!(out, ":{dashes} |");
        }
    }
    out.push('\n');

    // Data rows
    for row in rows {
        out.push('|');
        for (c, cell) in row.iter().enumerate().take(cols) {
            let w = widths[c];
            if *right_align.get(c).unwrap_or(&false) {
                let _ = write!(out, " {:>w$} |", cell);
            } else {
                let _ = write!(out, " {:<w$} |", cell);
            }
        }
        out.push('\n');
    }

    out
}

fn render_report_markdown(report: &BenchmarkReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Zinc Benchmark Report (`zinc-bench`)");
    let _ = writeln!(
        out,
        "- **Platform**: `{}` | **Source**: `{}`",
        report.platform, report.library.source
    );
    let _ = writeln!(
        out,
        "- **Library**: {} items, {} collections, {} tags, {} libraries (setup: {:.2} ms)\n",
        report.library.item_count,
        report.library.collection_count,
        report.library.tag_count,
        report.library.library_count,
        report.library.setup_ms,
    );

    let rows: Vec<Vec<String>> = report
        .metrics
        .iter()
        .map(|m| {
            vec![
                m.category.clone(),
                m.name.clone(),
                format!("{:.2}", m.timing.p50_ms),
                format!("{:.2}", m.timing.mean_ms),
                m.timing.iterations.to_string(),
                m.details.clone(),
            ]
        })
        .collect();

    out.push_str(&format_markdown_table(
        &["Category", "Benchmark", "p50 (ms)", "Mean (ms)", "Iters", "Details"],
        &rows,
        &[false, false, true, true, true, false],
    ));

    if let Some(exe) = &report.exe_benchmark {
        let _ = writeln!(
            out,
            "\n## End-to-End GPUI Startup & RAM (`{}` {})",
            exe.exe_path, exe.mode
        );
        let exe_rows: Vec<Vec<String>> = exe
            .runs
            .iter()
            .map(|r| {
                vec![
                    if r.cold {
                        format!("{} (cold)", r.run)
                    } else {
                        format!("{} (warm)", r.run)
                    },
                    r.window_ms
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "-".into()),
                    r.private_mb
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "-".into()),
                    r.ws_mb
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "-".into()),
                    if r.exited_early {
                        "exited-early".into()
                    } else if r.graceful_close {
                        "graceful".into()
                    } else {
                        "killed".into()
                    },
                ]
            })
            .collect();
        out.push_str(&format_markdown_table(
            &["Run", "Window (ms)", "Private (MB)", "WS (MB)", "Close"],
            &exe_rows,
            &[false, true, true, true, false],
        ));
        let _ = writeln!(
            out,
            "- **Summary**: cold window = {} ms | warm window p50 = {} ms (mean {} ms) | private RAM p50 = {} MB | WS p50 = {} MB",
            exe.cold_window_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
            exe.warm_window_p50_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
            exe.warm_window_mean_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
            exe.private_mb_p50.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
            exe.ws_mb_p50.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
        );
    }

    out
}

// -----------------------------------------------------------------------------
// Main Entry Point
// -----------------------------------------------------------------------------

fn run(cfg: CliConfig) -> Result<()> {
    if cfg.show_help {
        print_help();
        return Ok(());
    }
    if !cfg.memory.is_empty() {
        let runs = cfg.runs.unwrap_or(DEFAULT_MEMORY_RUNS);
        return memory::run(&cfg.memory, runs, cfg.pdfs, cfg.json_out.as_deref());
    }

    if let Some(ref db_path) = cfg.db_path {
        validate_db_safety_guard(db_path, cfg.allow_readonly, cfg.exe_path.is_some())?;
        if !db_path.is_file() {
            bail!("--db file does not exist: {}", db_path.display());
        }
    }

    let mut metrics = Vec::new();
    let (db_backend, source_label, setup_ms) = if let Some(ref db_path) = cfg.db_path {
        let t0 = Instant::now();
        let path_str = db_path.to_string_lossy().into_owned();
        let backend = RusqliteBackend::open_readonly(&path_str)
            .map_err(|e| anyhow!("failed to open {} read-only: {e}", db_path.display()))?;
        let ms = round3(t0.elapsed().as_secs_f64() * 1000.0);
        (backend, format!("readonly:{}", db_path.display()), ms)
    } else {
        let (backend, ms) = build_synthetic_library(cfg.synthetic)?;
        (backend, format!("synthetic:{} items", cfg.synthetic), ms)
    };

    let readonly_adapter = ReadOnlySqlAdapter(&db_backend);
    let (item_count, collection_count, tag_count, library_count) = bench_db_and_queries(
        &readonly_adapter,
        cfg.db_path.as_deref(),
        cfg.iters,
        &mut metrics,
    )?;

    bench_citations(&mut metrics)?;
    bench_pdf_reader(cfg.iters, &mut metrics)?;
    bench_web_translators(cfg.iters, &mut metrics)?;

    let exe_benchmark = if let Some(ref exe_path) = cfg.exe_path {
        Some(bench_exe_startup_and_ram(
            exe_path,
            cfg.db_path.as_deref(),
            cfg.runs.unwrap_or(DEFAULT_EXE_RUNS),
            cfg.wait_secs,
        )?)
    } else {
        None
    };

    let timestamp_unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let report = BenchmarkReport {
        schema_version: 1,
        timestamp_unix_s,
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        library: LibraryMeta {
            source: source_label,
            item_count,
            collection_count,
            tag_count,
            library_count,
            setup_ms,
        },
        metrics,
        exe_benchmark,
    };

    print!("{}", render_report_markdown(&report));

    if let Some(ref json_path) = cfg.json_out {
        if let Some(parent) = json_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(&report)?;
        fs::write(json_path, body)
            .with_context(|| format!("failed to write JSON report to {}", json_path.display()))?;
        println!("\nWrote JSON report to {}", json_path.display());
    }

    Ok(())
}

fn main() {
    let cfg = match parse_cli_args(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cfg) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

// -----------------------------------------------------------------------------
// Unit Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parsing_defaults_and_flags() {
        let def = parse_cli_args(Vec::<String>::new()).expect("empty args should parse");
        assert_eq!(def.db_path, None);
        assert!(!def.allow_readonly);
        assert_eq!(def.synthetic, DEFAULT_SYNTHETIC_ITEMS);
        assert_eq!(def.exe_path, None);
        assert_eq!(def.runs, None);
        assert_eq!(def.wait_secs, DEFAULT_EXE_WAIT_SECS);
        assert_eq!(def.iters, DEFAULT_ITERS);
        assert_eq!(def.json_out, None);

        let parsed = parse_cli_args([
            "--db",
            "C:\\temp\\library_copy.sqlite",
            "--allow-readonly",
            "--synthetic",
            "1200",
            "--exe",
            "target/release/zinc-gpui.exe",
            "--runs",
            "4",
            "--wait",
            "8",
            "--iters",
            "7",
            "--json",
            "bench_report.json",
        ])
        .expect("all flags should parse");
        assert_eq!(
            parsed.db_path,
            Some(PathBuf::from("C:\\temp\\library_copy.sqlite"))
        );
        assert!(parsed.allow_readonly);
        assert_eq!(parsed.synthetic, 1200);
        assert_eq!(
            parsed.exe_path,
            Some(PathBuf::from("target/release/zinc-gpui.exe"))
        );
        assert_eq!(parsed.runs, Some(4));
        assert_eq!(parsed.wait_secs, 8);
        assert_eq!(parsed.iters, 7);
        assert_eq!(parsed.json_out, Some(PathBuf::from("bench_report.json")));

        assert!(parse_cli_args(["--synthetic", "0"]).is_err());
        assert!(parse_cli_args(["--runs", "0"]).is_err());
        assert!(parse_cli_args(["--unknown-flag"]).is_err());
        assert!(parse_cli_args(["--db"]).is_err());

        let memory = parse_cli_args(["--memory", "old/zinc-gpui", "new/zinc-gpui", "--pdfs", "scanned"])
            .expect("two versions should parse");
        assert_eq!(memory.memory, [PathBuf::from("old/zinc-gpui"), PathBuf::from("new/zinc-gpui")]);
        assert_eq!(memory.pdfs, memory::Pdfs::Scanned);
        assert!(parse_cli_args(["--memory", "--runs", "5"]).is_err());
        assert!(parse_cli_args(["--memory", "a", "b", "c"]).is_err());
        assert!(parse_cli_args(["--memory", "a", "--pdfs", "none"]).is_err());
    }

    #[test]
    fn safety_guard_rejects_live_library_and_accepts_temp_copies() {
        // Live paths must be rejected without --allow-readonly
        for live in [
            "data/library.sqlite",
            "C:\\Users\\alice\\AppData\\Roaming\\Zinc\\data\\library.sqlite",
            "/home/alice/.local/share/zinc/library.sqlite",
            "library.sqlite",
            "DATA/LIBRARY.SQLITE",
        ] {
            let p = Path::new(live);
            assert!(
                looks_like_live_library_path(p),
                "expected live detection for {live}"
            );
            assert!(
                validate_db_safety_guard(p, false, false).is_err(),
                "expected rejection without --allow-readonly for {live}"
            );
            // Allowed for read-only in-process SQL benchmarks when --allow-readonly is passed
            assert!(
                validate_db_safety_guard(p, true, false).is_ok(),
                "expected --allow-readonly to permit read-only SQL bench for {live}"
            );
            // NEVER allowed when launching --exe (which opens read-write)
            assert!(
                validate_db_safety_guard(p, true, true).is_err(),
                "expected --exe to refuse live library even with --allow-readonly for {live}"
            );
        }

        // Throwaway copies containing temp/scratch/copy must be accepted
        for safe in [
            "/tmp/temp_library/library.sqlite",
            "C:\\Users\\alice\\scratch\\library.sqlite",
            "C:\\bench\\copy\\library.sqlite",
            "data/library_copy.sqlite",
            "bench_fixture.sqlite",
        ] {
            let p = Path::new(safe);
            assert!(
                !looks_like_live_library_path(p),
                "expected safe copy detection for {safe}"
            );
            assert!(validate_db_safety_guard(p, false, false).is_ok());
            assert!(validate_db_safety_guard(p, false, true).is_ok());
        }
    }

    #[test]
    fn readonly_adapter_blocks_writes_and_allows_reads() {
        let (db, _) = build_synthetic_library(25).expect("synthetic library should build");
        let ro = ReadOnlySqlAdapter(&db);

        // Reads work cleanly
        let items = list_items(&ro, &ListOptions::default()).expect("list_items should succeed");
        assert_eq!(items.total, 25);

        // Duplicate detection succeeds even though it calls ensure_duplicates_schema
        let dups = detect_duplicates(&ro, DetectOptions::default())
            .expect("detect_duplicates should succeed through readonly adapter");
        assert_eq!(dups.total, 0);

        // Mutations are strictly rejected
        assert!(
            ro.execute("DELETE FROM items", &[]).is_err(),
            "DELETE must be blocked"
        );
        assert!(
            ro.execute_batch("DROP TABLE items;").is_err(),
            "arbitrary DDL must be blocked"
        );
    }

    #[test]
    fn json_report_serialization_roundtrip_and_markdown_table() {
        let report = BenchmarkReport {
            schema_version: 1,
            timestamp_unix_s: 1_700_000_000,
            platform: "windows-x86_64".into(),
            library: LibraryMeta {
                source: "synthetic:500 items".into(),
                item_count: 500,
                collection_count: 10,
                tag_count: 20,
                library_count: 1,
                setup_ms: 42.5,
            },
            metrics: vec![
                BenchmarkMetric {
                    category: "Search".into(),
                    name: "FTS5 search \"liver\"".into(),
                    timing: compute_stats(&[1.0, 2.0, 3.0, 4.0]),
                    details: "42 hits".into(),
                },
                BenchmarkMetric {
                    category: "Citations".into(),
                    name: "Hayagriva warm APA (Rust)".into(),
                    timing: compute_stats(&[0.5, 0.7, 0.6]),
                    details: "10 calls".into(),
                },
            ],
            exe_benchmark: Some(ExeBenchmarkReport {
                exe_path: "target/release/zinc-gpui.exe".into(),
                mode: "--demo".into(),
                runs: vec![ExeRunSample {
                    run: 1,
                    cold: true,
                    window_ms: Some(320.0),
                    private_mb: Some(68.4),
                    ws_mb: Some(92.1),
                    exited_early: false,
                    graceful_close: true,
                }],
                cold_window_ms: Some(320.0),
                warm_window_p50_ms: None,
                warm_window_mean_ms: None,
                private_mb_p50: Some(68.4),
                ws_mb_p50: Some(92.1),
            }),
        };

        let serialized = serde_json::to_string_pretty(&report).expect("serialize report");
        let parsed: BenchmarkReport =
            serde_json::from_str(&serialized).expect("deserialize report");
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.library.item_count, 500);
        assert_eq!(parsed.metrics.len(), 2);
        assert_eq!(parsed.metrics[0].timing.p50_ms, 2.5);
        assert_eq!(parsed.metrics[0].timing.mean_ms, 2.5);
        assert_eq!(
            parsed
                .exe_benchmark
                .as_ref()
                .and_then(|e| e.cold_window_ms),
            Some(320.0)
        );

        let md = render_report_markdown(&parsed);
        assert!(md.contains("| Category"));
        assert!(md.contains("FTS5 search \"liver\""));
        assert!(md.contains("End-to-End GPUI Startup & RAM"));
    }
}
