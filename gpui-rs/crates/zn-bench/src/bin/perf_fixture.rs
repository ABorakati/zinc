//! `zinc-perf-fixture` — deterministic seeded synthetic library generator for Zinc
//! interactive UI and search performance benchmarks.
//!
//! Usage:
//!   zinc-perf-fixture --out <new.sqlite> [OPTIONS]
//!
//! Options:
//!   --out <path>          Output SQLite database path (required). Refuses to overwrite
//!                         existing files or any filename matching `library.sqlite`
//!                         (case-insensitive).
//!   --items <N>           Number of top-level bibliographic items (default: 12000).
//!   --collections <N>     Number of collections in a 2-level hierarchy (default: 40).
//!   --seed <u64>          Deterministic PRNG seed (default: 42).
//!   --with-pdf <path>     Attach an `imported_file` PDF copy of `<path>` to every item
//!                         under `<out_dir>/storage/<att_key>/<filename>`.
//!   --without-fts         Skip rebuilding the FTS5 search index.
//!   -h, --help            Print this help text.
//!
//! Distribution notes:
//! - ~28% of items include `"dopamine"` in title and abstract (narrow/medium search).
//! - ~90% of items include the letter `'d'`/`'D'` in title/creators/abstract; ~10%
//!   deliberately omit `'d'`/`'D'` so broad single-letter search matches ~90%.
//! - ~2% of items are intentional DOI/title duplicates of the previous item.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::fts::rebuild_search_index;

const DEFAULT_ITEMS: usize = 12_000;
const DEFAULT_COLLECTIONS: usize = 40;
const DEFAULT_SEED: u64 = 42;
const MAX_KEY_INDEX: usize = 0x00FF_FFFF; // 6 hex digits -> 8-char keys (SY/AT/CL + 6 hex).

/// Deterministic SplitMix64 PRNG (zero external dependencies).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() % (upper as u64)) as usize
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.next_usize(items.len())]
    }
}

struct Config {
    out_path: PathBuf,
    items: usize,
    collections: usize,
    seed: u64,
    with_pdf: Option<PathBuf>,
    without_fts: bool,
}

fn print_help() {
    println!(
        "\
zinc-perf-fixture — deterministic synthetic library generator for Zinc benchmarks

USAGE:
  zinc-perf-fixture --out <new.sqlite> [OPTIONS]

OPTIONS:
  --out <path>          Output SQLite path (refuses existing files and library.sqlite)
  --items <N>           Number of top-level items (default: {DEFAULT_ITEMS})
  --collections <N>     Number of collections (default: {DEFAULT_COLLECTIONS})
  --seed <u64>          Deterministic PRNG seed (default: {DEFAULT_SEED})
  --with-pdf <path>     Attach a copy of <path> to every item in storage/<att_key>/
  --without-fts         Skip building the FTS5 search index
  -h, --help            Show this help message"
    );
}

fn parse_args() -> Result<Option<Config>> {
    let mut out_path: Option<PathBuf> = None;
    let mut items = DEFAULT_ITEMS;
    let mut collections = DEFAULT_COLLECTIONS;
    let mut seed = DEFAULT_SEED;
    let mut with_pdf: Option<PathBuf> = None;
    let mut without_fts = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--out" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--out requires a file path"))?;
                if val.trim().is_empty() {
                    bail!("--out path must not be empty");
                }
                out_path = Some(PathBuf::from(val));
            }
            "--items" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow!("--items requires an integer count"))?;
                items = raw
                    .parse()
                    .with_context(|| format!("invalid --items value '{raw}'"))?;
            }
            "--collections" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow!("--collections requires an integer count"))?;
                collections = raw
                    .parse()
                    .with_context(|| format!("invalid --collections value '{raw}'"))?;
            }
            "--seed" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow!("--seed requires a u64 value"))?;
                seed = raw
                    .parse()
                    .with_context(|| format!("invalid --seed value '{raw}'"))?;
            }
            "--with-pdf" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow!("--with-pdf requires a PDF file path"))?;
                if val.trim().is_empty() {
                    bail!("--with-pdf path must not be empty");
                }
                with_pdf = Some(PathBuf::from(val));
            }
            "--without-fts" => {
                without_fts = true;
            }
            other => {
                bail!("unknown argument '{other}' (run with --help for usage)");
            }
        }
    }

    let out_path =
        out_path.ok_or_else(|| anyhow!("--out <path> is required (run with --help for usage)"))?;

    if items > MAX_KEY_INDEX {
        bail!("--items must be <= {MAX_KEY_INDEX}");
    }
    if collections > MAX_KEY_INDEX {
        bail!("--collections must be <= {MAX_KEY_INDEX}");
    }

    Ok(Some(Config {
        out_path,
        items,
        collections,
        seed,
        with_pdf,
        without_fts,
    }))
}

fn validate_output_path(path: &Path) -> Result<()> {
    if path.file_name().is_none_or(|n| n.is_empty()) {
        bail!("--out must name a file: {}", path.display());
    }
    if path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("library.sqlite"))
    {
        bail!("refusing to write a file named library.sqlite");
    }
    if path.exists() || path.symlink_metadata().is_ok() {
        bail!(
            "{} already exists: pick a new file name",
            path.display()
        );
    }
    Ok(())
}

fn validate_pdf_path(path: &Path) -> Result<String> {
    let meta = fs::metadata(path)
        .with_context(|| format!("cannot read --with-pdf file {}", path.display()))?;
    if !meta.is_file() {
        bail!("--with-pdf path is not a regular file: {}", path.display());
    }
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("--with-pdf filename must be valid UTF-8: {}", path.display()))?
        .to_owned();
    Ok(filename)
}

fn parent_dir_for(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn contains_d(s: &str) -> bool {
    s.bytes().any(|b| b == b'd' || b == b'D')
}

fn contains_dopamine(s: &str) -> bool {
    s.to_ascii_lowercase().contains("dopamine")
}

// Vocabulary pools:
// - `DOPAMINE_TITLES`: all contain "dopamine" (and therefore also 'd').
// - `OTHER_D_TITLES`: all contain 'd', none contain "dopamine".
// - `NO_D_*`: strictly zero 'd'/'D' characters so ~10% of items never match broad "d" search.

const ITEM_TYPES: &[&str] = &[
    "journalArticle",
    "journalArticle",
    "journalArticle",
    "journalArticle",
    "preprint",
    "book",
    "report",
];

const DOPAMINE_TITLES: &[&str] = &[
    "Dopamine signaling in prefrontal reinforcement learning",
    "Striatal dopamine release during reward prediction error",
    "Mesolimbic dopamine pathways in motivational control",
    "Phasic dopamine bursts and goal-directed action selection",
    "Dopamine transporter dynamics in Parkinson disease progression",
    "Optogenetic modulation of midbrain dopamine neurons",
    "Tonic versus phasic dopamine encoding of environmental uncertainty",
    "Dopamine receptor subtypes across cortical microcircuits",
    "Computational models of dopamine-gated working memory",
    "Dopamine neuron firing patterns in adaptive decision making",
];

const OTHER_D_TITLES: &[&str] = &[
    "Deep representation learning for clinical risk stratification",
    "Dynamic functional connectivity in resting-state neuroimaging",
    "Molecular docking pipelines for targeted drug discovery",
    "Diagnostic biomarker panels in acute inflammatory disease",
    "Adaptive trial designs for multicenter longitudinal studies",
    "Enhanced recovery protocols after major abdominal surgery",
    "Federated learning across distributed hospital databases",
    "High-density electrophysiology recordings of hippocampal coding",
    "Structural disorder prediction from cryo-electron microscopy",
    "Automated grading of histopathological slides using transformers",
    "Multi-modal data integration for precision oncology",
    "Gradient-based optimization under delayed feedback signals",
];

const NO_D_TITLES: &[&str] = &[
    "Neural pathways in visual cortex processing",
    "Synaptic plasticity across cortical layers",
    "Optogenetic control of hippocampal circuits",
    "Bayesian inference for neural spike trains",
    "Thalamocortical gating mechanisms in sleep",
    "Calcium imaging of motor cortex ensembles",
    "Serotonin receptor activation in prefrontal circuits",
    "Astrocyte regulation of synaptic transmission",
    "Retinal ganglion cell responses to motion",
    "Cerebellar learning via climbing fiber signals",
];

const D_FIRST_NAMES: &[&str] = &[
    "David", "Daniel", "Diana", "Derek", "Daria", "Dominic", "Deborah", "Diego",
];

const NO_D_FIRST_NAMES: &[&str] = &[
    "Alan", "Maria", "Priya", "Lukas", "Hana", "Omar", "Elena", "Kenji", "Sofia", "Marcus",
    "Noor", "Tariq",
];

const D_LAST_NAMES: &[&str] = &[
    "Davidson", "Delgado", "Diaz", "Douglas", "Dubois", "Dunn", "Dahl", "Das",
];

const NO_D_LAST_NAMES: &[&str] = &[
    "Smith", "Jones", "Patel", "Chen", "Muller", "Tanaka", "Alvarez", "Hassan", "Kowalski",
    "Okafor", "Rossi", "Nakamura", "Silva", "Novak", "Ramos", "Khoury",
];

const D_JOURNALS: &[&str] = &[
    "Journal of Neuroscience Methods",
    "Nature Medicine",
    "Annual Review of Medicine",
    "Trends in Cognitive Sciences",
    "Journal of Clinical Investigation",
    "Annals of Surgery",
    "BMC Medical Informatics",
    "Progress in Neurobiology",
];

const NO_D_JOURNALS: &[&str] = &[
    "Nature",
    "Science",
    "Neuron",
    "eLife",
    "Cell",
    "Brain",
    "PLOS Biology",
    "Cortex",
    "PNAS",
    "Lancet",
];

const D_TAGS: &[&str] = &[
    "decision-making",
    "clinical-trial",
    "deep-learning",
    "biomarker",
    "randomized",
    "diagnostic",
    "drug-discovery",
    "longitudinal",
    "neurodegeneration",
    "modeling",
];

const NO_D_TAGS: &[&str] = &[
    "neural",
    "cortex",
    "synapse",
    "plasticity",
    "imaging",
    "vision",
    "motor",
    "sleep",
    "serotonin",
    "review",
];

const COLLECTION_TOPICS: &[&str] = &[
    "Dopamine & Reward",
    "Clinical Machine Learning",
    "Systems Neuroscience",
    "Neuroimaging Methods",
    "Molecular Biology",
    "Translational Medicine",
    "Computational Modeling",
    "Systematic Reviews",
    "Reading Queue",
    "Reference Protocols",
];

fn main() -> Result<()> {
    let Some(cfg) = parse_args()? else {
        return Ok(());
    };
    validate_output_path(&cfg.out_path)?;

    let pdf_filename = match &cfg.with_pdf {
        Some(p) => Some(validate_pdf_path(p)?),
        None => None,
    };

    let t0 = Instant::now();
    let out_dir = parent_dir_for(&cfg.out_path);
    if !out_dir.as_os_str().is_empty() && !out_dir.exists() {
        fs::create_dir_all(out_dir)
            .with_context(|| format!("cannot create output directory {}", out_dir.display()))?;
    }

    let out_str = cfg.out_path.to_string_lossy().into_owned();
    let db = RusqliteBackend::open_library(&out_str)
        .map_err(|e| anyhow!("cannot create library {}: {e}", cfg.out_path.display()))?;

    let mut rng = SplitMix64::new(cfg.seed);

    // Prepare storage directory if attaching PDFs.
    let storage_root = pdf_filename.as_ref().map(|_| out_dir.join("storage"));
    if let Some(root) = &storage_root {
        fs::create_dir_all(root)
            .with_context(|| format!("cannot create storage directory {}", root.display()))?;
    }

    db.begin_transaction()
        .map_err(|e| anyhow!("begin transaction failed: {e}"))?;

    // Build 2-level collection hierarchy: ~25% roots, ~75% children.
    let mut collection_keys: Vec<String> = Vec::with_capacity(cfg.collections);
    let root_count = if cfg.collections == 0 {
        0
    } else {
        (cfg.collections / 4).max(1)
    };
    for i in 0..cfg.collections {
        let key = format!("CL{:06X}", i + 1);
        let base_name = COLLECTION_TOPICS[i % COLLECTION_TOPICS.len()];
        let (name, parent_key) = if i < root_count {
            (format!("{base_name} {}", (i / COLLECTION_TOPICS.len()) + 1), None)
        } else {
            let parent_idx = (i - root_count) % root_count;
            (
                format!("{base_name} Subtopic {i}"),
                Some(collection_keys[parent_idx].clone()),
            )
        };
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES(?, ?, ?, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(name),
                parent_key.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            ],
        )
        .map_err(|e| anyhow!("insert collection {key} failed: {e}"))?;
        collection_keys.push(key);
    }

    // Track actual distributions and previous item values for ~2% intentional duplicates.
    let mut dopamine_items = 0usize;
    let mut d_items = 0usize;
    let mut attachment_count = 0usize;
    let mut prev_doi: Option<String> = None;
    let mut prev_title: Option<String> = None;
    let mut prev_year: Option<i64> = None;

    for i in 0..cfg.items {
        let key = format!("SY{:06X}", i + 1);
        let roll = rng.next_usize(100);
        let is_dup = i > 0 && i % 50 == 0 && prev_doi.is_some();

        let (item_type, title, a1_f, a1_l, a2_f, a2_l, journal, year, doi, abstract_note, tag1, tag2) =
            if roll < 28 {
                let topic = rng.pick(DOPAMINE_TITLES);
                let title = if is_dup {
                    prev_title.clone().unwrap()
                } else {
                    format!("{topic}: study #{i}")
                };
                let journal = rng.pick(D_JOURNALS);
                let year = if is_dup {
                    prev_year.unwrap()
                } else {
                    1998 + (rng.next_usize(29) as i64)
                };
                let doi = if is_dup {
                    prev_doi.clone().unwrap()
                } else {
                    format!("10.1000/zinc.perf.{year}.{i:06}")
                };
                let abs = format!(
                    "Cohort study #{i} evaluating dopamine dynamics and {topic} in {journal} with longitudinal follow-up."
                );
                let a1_f = if rng.next_usize(2) == 0 {
                    rng.pick(D_FIRST_NAMES)
                } else {
                    rng.pick(NO_D_FIRST_NAMES)
                };
                let a1_l = rng.pick(NO_D_LAST_NAMES);
                let a2_f = rng.pick(NO_D_FIRST_NAMES);
                let a2_l = if rng.next_usize(2) == 0 {
                    rng.pick(D_LAST_NAMES)
                } else {
                    rng.pick(NO_D_LAST_NAMES)
                };
                let tag1 = "dopamine";
                let tag2 = rng.pick(D_TAGS);
                (
                    rng.pick(ITEM_TYPES),
                    title,
                    a1_f,
                    a1_l,
                    a2_f,
                    a2_l,
                    journal,
                    year,
                    doi,
                    abs,
                    tag1,
                    tag2,
                )
            } else if roll < 90 {
                let topic = rng.pick(OTHER_D_TITLES);
                let title = if is_dup {
                    prev_title.clone().unwrap()
                } else {
                    format!("{topic}: cohort #{i}")
                };
                let journal = rng.pick(D_JOURNALS);
                let year = if is_dup {
                    prev_year.unwrap()
                } else {
                    1998 + (rng.next_usize(29) as i64)
                };
                let doi = if is_dup {
                    prev_doi.clone().unwrap()
                } else {
                    format!("10.1000/zinc.perf.{year}.{i:06}")
                };
                let abs = format!(
                    "Investigation #{i} examining {topic} across {journal} cohorts with blinded outcome adjudication."
                );
                let a1_f = rng.pick(D_FIRST_NAMES);
                let a1_l = rng.pick(NO_D_LAST_NAMES);
                let a2_f = rng.pick(NO_D_FIRST_NAMES);
                let a2_l = rng.pick(D_LAST_NAMES);
                let tag1 = rng.pick(D_TAGS);
                let tag2 = rng.pick(NO_D_TAGS);
                (
                    rng.pick(ITEM_TYPES),
                    title,
                    a1_f,
                    a1_l,
                    a2_f,
                    a2_l,
                    journal,
                    year,
                    doi,
                    abs,
                    tag1,
                    tag2,
                )
            } else {
                // Strictly zero 'd'/'D' in title, creators, journal, tags, and abstract.
                let topic = rng.pick(NO_D_TITLES);
                let title = format!("{topic}: analysis #{i}");
                let journal = rng.pick(NO_D_JOURNALS);
                let year = 1998 + (rng.next_usize(29) as i64);
                let doi = format!("10.1000/zinc.perf.{year}.{i:06}");
                let abs = format!(
                    "Cohort analysis #{i} examining {topic} using optical imaging, calcium trace evaluation, plus statistical verification in {journal}."
                );
                let a1_f = rng.pick(NO_D_FIRST_NAMES);
                let a1_l = rng.pick(NO_D_LAST_NAMES);
                let a2_f = rng.pick(NO_D_FIRST_NAMES);
                let a2_l = rng.pick(NO_D_LAST_NAMES);
                let tag1 = rng.pick(NO_D_TAGS);
                let tag2 = NO_D_TAGS[(rng.next_usize(NO_D_TAGS.len()) + 1) % NO_D_TAGS.len()];
                (
                    rng.pick(ITEM_TYPES),
                    title,
                    a1_f,
                    a1_l,
                    a2_f,
                    a2_l,
                    journal,
                    year,
                    doi,
                    abs,
                    tag1,
                    tag2,
                )
            };

        let creators_summary = if i % 3 == 0 {
            format!("{a1_l} et al.")
        } else if roll < 90 {
            format!("{a1_l} and {a2_l}")
        } else {
            format!("{a1_l}, {a2_l}")
        };

        if contains_dopamine(&title) || contains_dopamine(&abstract_note) {
            dopamine_items += 1;
        }
        if contains_d(&title) || contains_d(&creators_summary) || contains_d(&abstract_note) {
            d_items += 1;
        }

        prev_title = Some(title.clone());
        prev_doi = Some(doi.clone());
        prev_year = Some(year);

        let month = 1 + (i % 12);
        let day = 1 + (i % 28);
        let date_str = format!("{year}-{month:02}-{day:02}");
        let date_added = format!(
            "2025-{:02}-{:02}T{:02}:{:02}:00Z",
            1 + (i % 12),
            1 + (i % 28),
            i % 24,
            i % 60
        );

        let col_key = if collection_keys.is_empty() {
            None
        } else {
            Some(collection_keys[rng.next_usize(collection_keys.len())].as_str())
        };
        let col_vec: Vec<&str> = col_key.into_iter().collect();

        let data = json!({
            "key": key,
            "itemType": item_type,
            "title": title,
            "creators": [
                { "creatorType": "author", "firstName": a1_f, "lastName": a1_l },
                { "creatorType": "author", "firstName": a2_f, "lastName": a2_l }
            ],
            "publicationTitle": journal,
            "volume": format!("{}", 10 + (i % 90)),
            "issue": format!("{}", 1 + (i % 12)),
            "pages": format!("{}-{}", 100 + (i % 400), 112 + (i % 400)),
            "date": date_str,
            "DOI": doi,
            "abstractNote": abstract_note,
            "collections": col_vec,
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
                SqlValue::Text(date_added.clone()),
            ],
        )
        .map_err(|e| anyhow!("insert item {key} failed: {e}"))?;

        if let Some(ck) = col_key {
            db.execute(
                "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(ck.to_owned()), SqlValue::Text(key.clone())],
            )
            .map_err(|e| anyhow!("insert collection_items for {key} failed: {e}"))?;
        }

        db.execute(
            "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
            &[SqlValue::Text(key.clone()), SqlValue::Text(tag1.to_owned())],
        )
        .map_err(|e| anyhow!("insert item_tags for {key} failed: {e}"))?;
        if tag2 != tag1 {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[SqlValue::Text(key.clone()), SqlValue::Text(tag2.to_owned())],
            )
            .map_err(|e| anyhow!("insert item_tags for {key} failed: {e}"))?;
        }

        if let (Some(pdf_src), Some(filename), Some(root)) =
            (&cfg.with_pdf, &pdf_filename, &storage_root)
        {
            let att_key = format!("AT{:06X}", i + 1);
            let att_dir = root.join(&att_key);
            let dest = att_dir.join(filename);
            if dest.exists() {
                bail!(
                    "refusing to overwrite existing attachment file {}; put each --with-pdf fixture in its own directory",
                    dest.display()
                );
            }
            fs::create_dir_all(&att_dir)
                .with_context(|| format!("cannot create {}", att_dir.display()))?;
            fs::copy(pdf_src, &dest).with_context(|| {
                format!("cannot copy {} to {}", pdf_src.display(), dest.display())
            })?;

            let att_data = json!({
                "key": att_key,
                "itemType": "attachment",
                "parentItem": key,
                "title": filename,
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "dateAdded": date_added,
                "dateModified": date_added
            });
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id) \
                 VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, 1)",
                &[
                    SqlValue::Text(att_key.clone()),
                    SqlValue::Text(key),
                    SqlValue::Text(filename.clone()),
                    SqlValue::Text(att_data.to_string()),
                    SqlValue::Text(date_added.clone()),
                    SqlValue::Text(date_added),
                ],
            )
            .map_err(|e| anyhow!("insert attachment item {att_key} failed: {e}"))?;

            let storage_rel = format!("storage:{filename}");
            insert_attachment_row(
                &db,
                &att_key,
                "imported_file",
                Some("application/pdf"),
                Some(&storage_rel),
                None,
            )
            .map_err(|e| anyhow!("insert attachment row {att_key} failed: {e}"))?;
            attachment_count += 1;
        }
    }

    db.commit()
        .map_err(|e| anyhow!("commit transaction failed: {e}"))?;

    let fts_status = if cfg.without_fts {
        "skipped"
    } else {
        rebuild_search_index(&db).map_err(|e| anyhow!("rebuild_search_index failed: {e}"))?;
        "built"
    };

    drop(db);

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let denom = cfg.items.max(1) as f64;
    let dopa_pct = (dopamine_items as f64 / denom) * 100.0;
    let d_pct = (d_items as f64 / denom) * 100.0;

    println!(
        "created {} | seed={} | items={} | attachments={} | collections={} | dopamine={:.1}% ({}) | contains_d={:.1}% ({}) | fts={} | elapsed={:.1}ms",
        cfg.out_path.display(),
        cfg.seed,
        cfg.items,
        attachment_count,
        cfg.collections,
        dopa_pct,
        dopamine_items,
        d_pct,
        d_items,
        fts_status,
        elapsed_ms
    );

    Ok(())
}
