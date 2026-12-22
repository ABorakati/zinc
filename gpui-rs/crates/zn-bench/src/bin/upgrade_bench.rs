//! `zinc-upgrade-bench` — Benchmarks first-start backup + v8->v9 migration vs warm second start
//! on a realistic 30,000-item SQLite library with English + CJK titles, notes, and multi-paragraph
//! full text.
//!
//! Usage:
//!   zinc-upgrade-bench [--items 30000] [--keep-db <path>] [--only-generate]
//!
//! Never touches `data/library.sqlite`. All scratch files live in a unique temp directory that is
//! removed on exit. When `--keep-db <path>` is passed, a pristine unmigrated v8 copy is written to
//! `<path>` so the real `zinc-gpui --db <path>` binary can also be launched against it.

#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::migrations::{
    MigrationProgress, SCHEMA_HEAD, needs_upgrade, read_schema_version, rebuild_quick_all,
    rebuild_quick_index, rebuild_tag_trigram, search_text,
};
use zn_ui_state::AppState;
use zn_ui_state::backend::library_backup;

const DEFAULT_ITEMS: usize = 30_000;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating temp dir {}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Cli {
    items: usize,
    keep_db: Option<PathBuf>,
    only_generate: bool,
    help: bool,
}

fn parse_args() -> Result<Cli> {
    let mut cli = Cli {
        items: DEFAULT_ITEMS,
        keep_db: None,
        only_generate: false,
        help: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => cli.help = true,
            "--items" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow!("--items requires a positive integer"))?;
                let n: usize = raw
                    .parse()
                    .with_context(|| format!("invalid --items value: {raw}"))?;
                if n == 0 {
                    bail!("--items must be greater than 0");
                }
                cli.items = n;
            }
            "--keep-db" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow!("--keep-db requires a destination file path"))?;
                if raw.trim().is_empty() {
                    bail!("--keep-db path must not be empty");
                }
                cli.keep_db = Some(PathBuf::from(raw));
            }
            "--only-generate" => cli.only_generate = true,
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(cli)
}

fn validate_safe_output_path(path: &Path) -> Result<()> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        bail!("--keep-db must be a real file path");
    }
    let norm = trimmed.replace('\\', "/").to_ascii_lowercase();
    let is_repo_data_library = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("library.sqlite"))
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("data"));
    if norm == "data/library.sqlite" || norm.ends_with("/data/library.sqlite") || is_repo_data_library {
        bail!("refusing to touch data/library.sqlite");
    }
    Ok(())
}

fn build_english_fulltext(idx: usize) -> String {
    format!(
        "Introduction (Study #{idx}): Prospective multi-center clinical cohorts increasingly combine \
         high-resolution cross-sectional imaging with structured electronic health records to evaluate \
         longitudinal treatment outcomes across diverse patient populations. Standardized reporting \
         frameworks reduce inter-observer variability and support reproducible meta-analysis.\n\n\
         Methods: Patients enrolled between 2018 and 2025 underwent baseline laboratory phenotyping, \
         automated volumetric segmentation, and blinded central adjudication. Primary endpoints were \
         modeled with competing-risks regression adjusted for center, baseline severity, and \
         comorbidity burden, with bootstrap calibration across ten stratified folds.\n\n\
         Results: Across 1,428 evaluable participants in cohort {idx}, median follow-up reached 42 \
         months with complete ascertainment in 96.4% of cases. Early risk stratification improved \
         discrimination (C-index 0.84 vs 0.76) while reducing unnecessary invasive procedures by \
         19.2% without compromising sensitivity for clinically significant progression.\n\n\
         Discussion: Integrating fast full-text indexing and citation verification into desktop \
         reference workflows enables clinical teams to audit primary literature reliably offline \
         and synchronize structured annotations across collaborative systematic reviews."
    )
}

fn build_cjk_fulltext(idx: usize, variant: usize) -> String {
    match variant {
        0 => format!(
            "序論（研究番号 {idx}）：近年の医療画像解析および臨床疫学研究では、深層学習モデルと\
             多施設共同コホートの長期追跡データを統合することで、早期診断精度と予後予測の再現性を\
             大幅に向上させる取り組みが進んでいる。\n\n\
             方法：2019年から2025年に登録された対象症例に対し、標準化された撮影プロトコルと\
             盲検化された中央判定を実施した。特徴量抽出には畳み込みニューラルネットワークおよび\
             自己注意機構を併用し、交差検証により較正性能と外部妥当性を評価した。\n\n\
             結果：解析対象となった症例群において、提案手法は従来基準と比較して曲線下面積を有意に\
             改善し、施設間変動を抑制しつつ重要な所見の検出感度を維持した。さらに検索索引の高速化は\
             文献レビュー作業の負担軽減に寄与した。\n\n\
             考察：多言語文献と日本語フルテキストを横断的に検索可能な参照管理基盤は、系統的レビュー\
             および診療ガイドライン策定の透明性を高める上で不可欠である。"
        ),
        1 => format!(
            "引言（编号 {idx}）：近年来，基于大语言模型与多模态深度学习的临床决策支持系统在医学影像识别、\
             病理分型和循证文献检索方面取得了显著进展。多中心真实世界研究为验证模型泛化能力提供了关键依据。\n\n\
             方法：本研究纳入连续随访病例，统一采集基线人口学信息、影像组学特征与实验室指标。\
             通过分层交叉验证评估判别力与校准曲线，并结合可解释性方法分析关键预测因子。\n\n\
             结果：在外部验证队列中，联合模型的敏感度与特异度均优于传统评分体系，且在不同设备厂商与\
             亚组人群中保持稳定表现。全文检索索引的优化显著缩短了文献定位时间。\n\n\
             讨论：离线可用的学术文献管理系统配合精确的中文分词检索，能够有效支持大规模综述撰写与\
             跨学科团队协作。"
        ),
        _ => format!(
            "서론(연구 {idx}): 다기관 임상 코호트와 고해상도 의료 영상 데이터를 결합한 딥러닝 기반 예측 모델은\
             조기 진단과 치료 반응 평가에서 높은 재현성을 보이고 있다.\n\n\
             방법: 2020년부터 2025년까지 수집된 추적 자료를 바탕으로 표준화된 전처리와 교차 검증을 수행하였다.\
             주요 평가 지표는 판별력, 보정 곡선, 그리고 임상적 순편익으로 설정하였다.\n\n\
             결과: 제안된 분석 파이프라인은 기존 위험 점수 대비 일관된 성능 향상을 보였으며,\
             다국어 문헌 검색과 주석 관리 효율성 또한 크게 개선되었다.\n\n\
             결론: 대규모 참고문헌 데이터베이스에서 신속하고 정확한 전문 검색은 근거 중심 연구의 핵심 기반이다."
        ),
    }
}

fn generate_v8_library(db_path: &Path, item_count: usize) -> Result<f64> {
    let t0 = Instant::now();
    let db_str = db_path.to_string_lossy().into_owned();
    let db = RusqliteBackend::open_library(&db_str)
        .map_err(|e| anyhow!("failed to initialize schema at {db_str}: {e}"))?;

    // Save existing trigger definitions so bulk seeding stays fast, then restore them verbatim.
    let trigger_defs: Vec<(String, String)> = db
        .query_rows(
            "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND sql IS NOT NULL",
            &[],
        )
        .map_err(|e| anyhow!("reading triggers failed: {e}"))?
        .into_iter()
        .filter_map(|r| Some((r.get_str("name")?.to_owned(), r.get_str("sql")?.to_owned())))
        .collect();

    db.execute_batch("PRAGMA synchronous = OFF;")
        .map_err(|e| anyhow!("setting synchronous=OFF failed: {e}"))?;
    db.begin_transaction()
        .map_err(|e| anyhow!("begin_transaction failed: {e}"))?;

    let seed_result: Result<()> = (|| {
        for (name, _) in &trigger_defs {
            db.execute(&format!("DROP TRIGGER IF EXISTS \"{name}\""), &[])
                .map_err(|e| anyhow!("dropping trigger {name}: {e}"))?;
        }

        let en_venues = [
            "New England Journal of Medicine",
            "The Lancet",
            "Nature Medicine",
            "BMJ",
            "Annals of Surgery",
            "JAMA",
            "Radiology",
            "Journal of Hepatology",
        ];
        let cjk_venues = [
            "日本外科学会雑誌",
            "中华医学杂志",
            "대한의학회지",
            "情報処理学会論文誌",
        ];
        let en_tags = [
            "clinical-trial",
            "systematic-review",
            "imaging",
            "outcomes",
            "meta-analysis",
            "guidelines",
            "machine-learning",
            "epidemiology",
            "oncology",
            "hepatobiliary",
        ];
        let cjk_tags = ["深層学習", "医療画像", "临床研究", "自然语言处理", "다기관연구"];
        let mut next_child_rowid = item_count as i64;

        for i in 1..=item_count {
            let item_key = format!("IT{i:06X}");
            let year = 2000 + (i % 26) as i64;
            let is_cjk = i % 5 == 0;
            let cjk_variant = (i / 5).saturating_sub(1) % 3;

            let (title, creators_summary, first_name, last_name, publication, abstract_note, tag_a, tag_b) =
                if is_cjk {
                    let t = match cjk_variant {
                        0 => format!("深層学習を用いた医療画像解析と多施設臨床評価 #{i}"),
                        1 => format!("基于大语言模型的临床决策支持与循证检索研究 #{i}"),
                        _ => format!("딥러닝 기반 의료 영상 분석 및 다기관 코호트 연구 #{i}"),
                    };
                    let (fn_str, ln_str, summary) = match cjk_variant {
                        0 => ("健太", "佐藤", "佐藤 健太 et al."),
                        1 => ("伟", "张", "张伟 等"),
                        _ => ("민수", "김", "김민수 외"),
                    };
                    let pub_name = cjk_venues[i % cjk_venues.len()];
                    let abs = match cjk_variant {
                        0 => format!(
                            "本研究（#{i}）では深層学習と医療画像解析を統合し、術後合併症の早期予測モデルを検証した。"
                        ),
                        1 => format!(
                            "本研究（#{i}）探讨大语言模型在临床文献检索与循证医学决策中的准确度与可重复性。"
                        ),
                        _ => format!(
                            "본 연구(#{i})는 의료 영상 분할과 다기관 임상 자료를 결합한 예측 모델의 유효성을 평가하였다."
                        ),
                    };
                    (
                        t,
                        summary,
                        fn_str,
                        ln_str,
                        pub_name,
                        abs,
                        cjk_tags[i % cjk_tags.len()],
                        en_tags[i % en_tags.len()],
                    )
                } else {
                    let t = format!(
                        "Longitudinal outcomes of structured clinical protocols in cohort {i}"
                    );
                    let pub_name = en_venues[i % en_venues.len()];
                    let abs = format!(
                        "Prospective evaluation #{i} examining diagnostic accuracy, workflow latency, \
                         and citation reproducibility across multi-center clinical registries."
                    );
                    (
                        t,
                        "Patel et al.",
                        "Dev",
                        "Patel",
                        pub_name,
                        abs,
                        en_tags[i % en_tags.len()],
                        en_tags[(i + 3) % en_tags.len()],
                    )
                };

            let date_iso = format!("{year}-{:02}-{:02}T10:00:00Z", (i % 12) + 1, (i % 28) + 1);
            let data_json = json!({
                "key": item_key,
                "itemType": "journalArticle",
                "title": title,
                "creators": [
                    { "creatorType": "author", "firstName": first_name, "lastName": last_name }
                ],
                "abstractNote": abstract_note,
                "publicationTitle": publication,
                "date": year.to_string(),
                "DOI": format!("10.1000/zinc.bench.{i:06}"),
                "tags": [
                    { "tag": tag_a },
                    { "tag": tag_b }
                ]
            })
            .to_string();

            db.execute(
                "INSERT INTO items(rowid, key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, version, deleted, library_id) \
                 VALUES(?, ?, 'journalArticle', NULL, ?, ?, ?, ?, ?, ?, ?, 0, 0, 1)",
                &[
                    SqlValue::Integer(i as i64),
                    SqlValue::Text(item_key.clone()),
                    SqlValue::Text(title.clone()),
                    SqlValue::Text(creators_summary.to_owned()),
                    SqlValue::Integer(year),
                    SqlValue::Text(publication.to_owned()),
                    SqlValue::Text(data_json),
                    SqlValue::Text(date_iso.clone()),
                    SqlValue::Text(date_iso.clone()),
                ],
            )
            .map_err(|e| anyhow!("inserting item {i}: {e}"))?;

            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0), (?, ?, 0)",
                &[
                    SqlValue::Text(item_key.clone()),
                    SqlValue::Text(tag_a.to_owned()),
                    SqlValue::Text(item_key.clone()),
                    SqlValue::Text(tag_b.to_owned()),
                ],
            )
            .map_err(|e| anyhow!("inserting tags for item {i}: {e}"))?;

            let note_text = if i % 3 == 0 {
                let note_key = format!("NT{i:06X}");
                let body = if is_cjk {
                    format!("重要な所見（#{i}）：深層学習モデルの外部妥当性と临床研究の再現性を確認した。")
                } else {
                    format!(
                        "Reviewer note #{i}: verified primary endpoints, hazard ratios, and supplementary tables."
                    )
                };
                let note_data = json!({
                    "key": note_key,
                    "itemType": "note",
                    "parentItem": item_key,
                    "note": format!("<p>{body}</p>")
                })
                .to_string();
                next_child_rowid += 1;
                db.execute(
                    "INSERT INTO items(rowid, key, item_type, parent_key, title, data, date_added, date_modified, version, deleted, library_id) \
                     VALUES(?, ?, 'note', ?, 'Reading note', ?, ?, ?, 0, 0, 1)",
                    &[
                        SqlValue::Integer(next_child_rowid),
                        SqlValue::Text(note_key),
                        SqlValue::Text(item_key.clone()),
                        SqlValue::Text(note_data),
                        SqlValue::Text(date_iso.clone()),
                        SqlValue::Text(date_iso.clone()),
                    ],
                )
                .map_err(|e| anyhow!("inserting note for item {i}: {e}"))?;
                body
            } else {
                String::new()
            };

            let fulltext_body = if i % 4 == 0 || is_cjk {
                let att_key = format!("AT{i:06X}");
                let att_data = json!({
                    "key": att_key,
                    "itemType": "attachment",
                    "parentItem": item_key,
                    "title": format!("paper-{i:06}.pdf"),
                    "linkMode": "imported_file",
                    "contentType": "application/pdf"
                })
                .to_string();
                next_child_rowid += 1;
                db.execute(
                    "INSERT INTO items(rowid, key, item_type, parent_key, title, data, date_added, date_modified, version, deleted, library_id) \
                     VALUES(?, ?, 'attachment', ?, ?, ?, ?, ?, 0, 0, 1)",
                    &[
                        SqlValue::Integer(next_child_rowid),
                        SqlValue::Text(att_key.clone()),
                        SqlValue::Text(item_key.clone()),
                        SqlValue::Text(format!("paper-{i:06}.pdf")),
                        SqlValue::Text(att_data),
                        SqlValue::Text(date_iso.clone()),
                        SqlValue::Text(date_iso.clone()),
                    ],
                )
                .map_err(|e| anyhow!("inserting attachment item {i}: {e}"))?;
                db.execute(
                    "INSERT INTO attachments(item_key, link_mode, content_type, path, url) \
                     VALUES(?, 'imported_file', 'application/pdf', NULL, NULL)",
                    &[SqlValue::Text(att_key.clone())],
                )
                .map_err(|e| anyhow!("inserting attachment row {i}: {e}"))?;
                let ft = if is_cjk {
                    build_cjk_fulltext(i, cjk_variant)
                } else {
                    build_english_fulltext(i)
                };
                db.execute(
                    "INSERT INTO fulltext(attachment_key, content, source, indexed_at) \
                     VALUES(?, ?, 'document-worker', ?)",
                    &[
                        SqlValue::Text(att_key),
                        SqlValue::Text(ft.clone()),
                        SqlValue::Text(date_iso.clone()),
                    ],
                )
                .map_err(|e| anyhow!("inserting fulltext for item {i}: {e}"))?;
                ft
            } else {
                String::new()
            };

            // Intentionally insert unsegmented v8 text into `search` so migration 9 genuinely
            // scans all rows and rewrites CJK rows.
            db.execute(
                "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext) \
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    SqlValue::Integer(i as i64),
                    SqlValue::Text(title),
                    SqlValue::Text(creators_summary.to_owned()),
                    SqlValue::Text(abstract_note),
                    SqlValue::Text(publication.to_owned()),
                    SqlValue::Text(format!("{tag_a} {tag_b}")),
                    SqlValue::Text(note_text),
                    SqlValue::Text(fulltext_body),
                ],
            )
            .map_err(|e| anyhow!("inserting search row {i}: {e}"))?;
        }

        rebuild_quick_index(&db).map_err(|e| anyhow!("rebuild_quick_index: {e}"))?;
        rebuild_quick_all(&db).map_err(|e| anyhow!("rebuild_quick_all: {e}"))?;
        rebuild_tag_trigram(&db).map_err(|e| anyhow!("rebuild_tag_trigram: {e}"))?;

        for (name, sql) in &trigger_defs {
            db.execute_batch(sql)
                .map_err(|e| anyhow!("restoring trigger {name}: {e}"))?;
        }

        db.execute(
            "INSERT INTO meta(name, value) VALUES('schema_version', '8') \
             ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            &[],
        )
        .map_err(|e| anyhow!("setting schema_version=8: {e}"))?;
        Ok(())
    })();

    if let Err(err) = seed_result {
        let _ = db.rollback();
        return Err(err);
    }

    db.commit().map_err(|e| anyhow!("commit failed: {e}"))?;
    db.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|e| anyhow!("checkpoint failed: {e}"))?;
    drop(db);

    let pending = needs_upgrade(&db_str).map_err(|e| anyhow!("needs_upgrade check: {e}"))?;
    if pending != Some((8, SCHEMA_HEAD)) {
        bail!("generated DB expected schema upgrade (8, {SCHEMA_HEAD}), got {pending:?}");
    }
    Ok(t0.elapsed().as_secs_f64() * 1000.0)
}

fn main() -> Result<()> {
    let cli = parse_args()?;
    if cli.help {
        println!(
            "zinc-upgrade-bench [--items 30000] [--keep-db <path>] [--only-generate]\n\
             Generates a throwaway v8 SQLite library with N items (default {DEFAULT_ITEMS}) including\n\
             notes and multi-paragraph English + CJK fulltext, then benchmarks first-start backup +\n\
             v8->v9 migration and warm second-start open."
        );
        return Ok(());
    }

    if let Some(ref dest) = cli.keep_db {
        validate_safe_output_path(dest)?;
    }

    let tmp = TempDirGuard::new("zn-upgrade-bench")?;
    let db_path = tmp.0.join("library-30k-v8.sqlite");
    let db_str = db_path.to_string_lossy().into_owned();

    let generate_ms = generate_v8_library(&db_path, cli.items)?;
    let db_bytes = std::fs::metadata(&db_path)
        .with_context(|| format!("stat {}", db_path.display()))?
        .len();
    let db_mib = db_bytes as f64 / (1024.0 * 1024.0);

    println!("generated_db_path={db_str}");
    println!("generated_db_bytes={db_bytes} ({db_mib:.2} MiB)");
    println!("generated_items={}", cli.items);
    println!("generate_ms={generate_ms:.1}");

    if let Some(ref dest) = cli.keep_db {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating parent dir {}", parent.display()))?;
        }
        std::fs::copy(&db_path, dest).with_context(|| {
            format!(
                "copying pristine v8 DB from {} to {}",
                db_path.display(),
                dest.display()
            )
        })?;
        println!(
            "kept_v8_db_path={} (schema_version=8, ready for zinc-gpui --db)",
            dest.display()
        );
    }

    if cli.only_generate {
        return Ok(());
    }

    let needs_before = AppState::needs_startup_upgrade(&db_str);
    println!("first_start_needs_startup_upgrade={needs_before}");

    // First start: first-write backup + v8 -> v9 migration with progress callbacks.
    let t_first_total = Instant::now();
    let t_backup = Instant::now();
    let backup_file = library_backup::backup_once(&db_str)
        .map_err(|e| anyhow!("backup_once failed: {e}"))?;
    let first_start_backup_ms = t_backup.elapsed().as_secs_f64() * 1000.0;

    let mut backing_up_events = 0usize;
    let mut migrating_events = 0usize;
    let mut checking_integrity_events = 0usize;
    let mut done_events = 0usize;
    let mut last_rows_done = 0usize;
    let mut last_rows_total = 0usize;

    let t_migrate = Instant::now();
    let db_v9 = RusqliteBackend::open_library_with_progress(&db_str, &mut |ev| match ev {
        MigrationProgress::BackingUp { .. } => backing_up_events += 1,
        MigrationProgress::Migrating {
            rows_done,
            rows_total,
            ..
        } => {
            migrating_events += 1;
            last_rows_done = rows_done;
            last_rows_total = rows_total;
        }
        MigrationProgress::CheckingIntegrity => checking_integrity_events += 1,
        MigrationProgress::Done => done_events += 1,
    })
    .map_err(|e| anyhow!("open_library_with_progress failed: {e}"))?;
    let first_start_migrate_ms = t_migrate.elapsed().as_secs_f64() * 1000.0;
    let first_start_total_ms = t_first_total.elapsed().as_secs_f64() * 1000.0;

    let ver_after = read_schema_version(&db_v9)
        .map_err(|e| anyhow!("read_schema_version after migration: {e}"))?;
    if ver_after != SCHEMA_HEAD {
        bail!("expected schema_version {SCHEMA_HEAD} after upgrade, got {ver_after}");
    }

    let cjk_hits = db_v9
        .query_rows(
            "SELECT count(*) AS n FROM search WHERE search MATCH ?",
            &[SqlValue::Text(format!(
                "\"{}\"",
                search_text::segment_cjk("深層学習")
            ))],
        )
        .map_err(|e| anyhow!("CJK verification search failed: {e}"))?[0]
        .get_i64("n")
        .unwrap_or(0);
    let english_hits = db_v9
        .query_rows(
            "SELECT count(*) AS n FROM search WHERE search MATCH '\"reproducibility\"'",
            &[],
        )
        .map_err(|e| anyhow!("English verification search failed: {e}"))?[0]
        .get_i64("n")
        .unwrap_or(0);
    drop(db_v9);

    let total_progress_events =
        backing_up_events + migrating_events + checking_integrity_events + done_events;

    // Second start: already v9 with existing backup.
    let needs_after = AppState::needs_startup_upgrade(&db_str);
    let t_second = Instant::now();
    let _ = library_backup::backup_once(&db_str)
        .map_err(|e| anyhow!("second backup_once failed: {e}"))?;
    let db_warm = RusqliteBackend::open_library_with_progress(&db_str, &mut |_| {})
        .map_err(|e| anyhow!("second open_library_with_progress failed: {e}"))?;
    let second_start_open_ms = t_second.elapsed().as_secs_f64() * 1000.0;
    drop(db_warm);

    println!("first_start_backup_ms={first_start_backup_ms:.1}");
    println!("first_start_migrate_ms={first_start_migrate_ms:.1}");
    println!("first_start_total_ms={first_start_total_ms:.1}");
    println!(
        "progress_events_total={total_progress_events} (backing_up={backing_up_events}, migrating={migrating_events}, checking_integrity={checking_integrity_events}, done={done_events}, rows={last_rows_done}/{last_rows_total})"
    );
    if let Some(bp) = backup_file {
        println!("first_start_backup_file={}", bp.display());
    }
    println!("second_start_needs_startup_upgrade={needs_after}");
    println!("second_start_open_ms={second_start_open_ms:.1}");
    println!("verify_cjk_hits={cjk_hits}");
    println!("verify_english_hits={english_hits}");
    Ok(())
}
