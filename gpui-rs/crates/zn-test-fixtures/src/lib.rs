//! Throwaway libraries and test harness pieces shared by Zinc's `gpui-rs` tests. Dev-only, no GPUI.
//!
//! All disk-backed fixtures live in isolated temporary directories and isolate `ZN_COLLECTION_STYLE`,
//! `ZN_READ_STATE`, `ZN_CONFIG_DIR`, and `ZN_DATA_DIR` so tests NEVER touch `data/library.sqlite` or
//! the user's real desktop config directory.

pub mod fuzz;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde_json::{json, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::{
    collections::{add_items_to_collection, create_collection, CreateCollectionOptions},
    items::{add_related, create_item, CreateItemOptions},
    rusqlite_backend::RusqliteBackend,
    tags::{add_tags, set_tag_colors},
};
use zn_search::{
    search::fts::rebuild_search_index,
    searches::store::{create_saved_search, SystemClock},
};

static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(1);
static GPUI_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Well-known keys seeded by [`TempLibraryFixture::seeded`].
pub mod seed_keys {
    pub const COL_CLINICAL: &str = "COL00001";
    pub const COL_META: &str = "COL00002";
    pub const COL_SYSTEMS: &str = "COL00003";
    pub const COL_RTL: &str = "COL00004";

    pub const ITEM_LANCET: &str = "ITEM0001";
    pub const ITEM_NEJM: &str = "ITEM0002";
    pub const ITEM_GPU: &str = "ITEM0003";
    pub const ITEM_ARABIC: &str = "ITEM0004";
    pub const ITEM_HEBREW: &str = "ITEM0005";
    pub const ITEM_FUZZY_SPRING: &str = "ITEM0006";
    pub const ITEM_FUZZY_CIRCA: &str = "ITEM0007";
    pub const ITEM_DUP_COPY: &str = "ITEM0008";

    pub const ATT_LANCET_PDF: &str = "ATT00001";
    pub const ATT_ARABIC_PDF: &str = "ATT00004";
    pub const NOTE_RICH_V9: &str = "NOTE0001";
}

/// The text of a note that Zinc may be updating. On Windows such a note has no name for a moment, between moving the
/// old file away and putting the new one there (`zn_doc_cite::note_write`), so a missing one is looked for again.
pub fn read_watched_note(path: &Path) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match std::fs::read_to_string(path) {
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            read => return read.unwrap_or_else(|err| panic!("{}: {err}", path.display())),
        }
    }
}

/// Locate the repository's checked-in sample PDF (`gpui-rs/assets/demo-article.pdf`), if present.
pub fn find_repo_demo_pdf() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let gpui_rs_root = manifest_dir.parent()?.parent()?;
    let mut candidates = vec![gpui_rs_root.join("assets").join("demo-article.pdf")];
    if let Some(repo_root) = gpui_rs_root.parent() {
        candidates.push(
            repo_root
                .join("vendor")
                .join("reader")
                .join("demo")
                .join("pdf")
                .join("demo.pdf"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Isolated temporary directory holding a throwaway SQLite database and sidecar config paths.
///
/// Automatically deletes the temporary directory on `Drop`. Never touches `data/library.sqlite`
/// or the user's real config and data folders.
pub struct TempLibraryFixture {
    pub dir: PathBuf,
    pub db_path: PathBuf,
    pub collection_style_path: PathBuf,
    pub read_state_path: PathBuf,
    pub attachments_dir: PathBuf,
    pub appdata_dir: PathBuf,
}

impl TempLibraryFixture {
    /// A unique temp folder with its sub-folders and no database yet.
    fn allocate(label: &str) -> Result<Self> {
        remove_folders_of_finished_processes();
        let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let safe_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "zn-ui-tests-{safe_label}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let attachments_dir = dir.join("attachments");
        let appdata_dir = dir.join("appdata");
        fs::create_dir_all(&attachments_dir)?;
        fs::create_dir_all(&appdata_dir)?;

        let db_path = dir.join("library.sqlite");
        let collection_style_path = dir.join("collection-style.json");
        let read_state_path = dir.join("read-state.json");

        Ok(Self {
            dir,
            db_path,
            collection_style_path,
            read_state_path,
            attachments_dir,
            appdata_dir,
        })
    }

    /// Allocate an empty, migrated throwaway SQLite library in a unique temp directory.
    pub fn empty(label: &str) -> Result<Self> {
        let fixture = Self::allocate(label)?;
        // Initialize and migrate the empty DB so callers can immediately query or open AppState.
        let db = RusqliteBackend::open_library(fixture.db_path_str()?)
            .map_err(|e| anyhow::anyhow!("failed to open temp library: {e}"))?;
        drop(db);
        Ok(fixture)
    }

    /// Create an isolated temp SQLite library pre-seeded with realistic multilingual items:
    /// English academic items, Arabic & Hebrew RTL titles, fuzzy scholarly dates, PDF attachments,
    /// Zotero v9 rich HTML notes (including RTL blocks, math, table, citation, and PDF annotation
    /// back-links), nested collections, colored tags, related items, saved searches, and a duplicate.
    pub fn seeded(label: &str) -> Result<Self> {
        let fixture = Self::empty(label)?;
        let db = fixture.open_db()?;
        let demo_pdf = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());

        // Collections (including a nested child collection)
        create_collection(
            &db,
            "Clinical AI & Imaging",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_CLINICAL.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Diagnostic Meta-Analyses",
            Some(seed_keys::COL_CLINICAL),
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_META.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Systems & Compilers",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_SYSTEMS.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Multilingual & RTL Corpus",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_RTL.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        let _ = set_tag_colors(
            &db,
            &json!([
                { "name": "Key Paper", "color": "#2B5FA8", "position": 0 },
                { "name": "Methodology", "color": "#1F7A62", "position": 1 },
                { "name": "Review", "color": "#B76A12", "position": 2 },
                { "name": "RTL", "color": "#6A4FC8", "position": 3 }
            ]),
        );

        let items: Vec<(&str, Value, Vec<&str>, Option<&str>, Option<&str>)> = vec![
            (
                seed_keys::ITEM_LANCET,
                json!({
                    "itemType": "journalArticle",
                    "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
                    "creators": [
                        { "creatorType": "author", "firstName": "David", "lastName": "Patel" },
                        { "creatorType": "author", "firstName": "Elena", "lastName": "Vance" }
                    ],
                    "publicationTitle": "The Lancet Digital Health",
                    "volume": "8",
                    "issue": "4",
                    "pages": "e214-e228",
                    "date": "2026-04-12",
                    "DOI": "10.1016/S2589-7500(26)00042-1",
                    "abstractNote": "Prospective multi-centre evaluation of radiology foundation models across 42 hospitals with site-level calibration.",
                    "language": "en",
                    "extra": "Citation Key: patel2026foundation"
                }),
                vec!["Starred", "Key Paper", "Methodology", "Review"],
                Some(seed_keys::COL_CLINICAL),
                Some(seed_keys::ATT_LANCET_PDF),
            ),
            (
                seed_keys::ITEM_NEJM,
                json!({
                    "itemType": "journalArticle",
                    "title": "Enhanced recovery after surgery protocols in hepatobiliary transplantation",
                    "creators": [
                        { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                        { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
                    ],
                    "publicationTitle": "New England Journal of Medicine",
                    "volume": "394",
                    "issue": "9",
                    "pages": "812-826",
                    "date": "2026-02-26",
                    "DOI": "10.1056/NEJMoa2511092",
                    "abstractNote": "Standardised perioperative pathways reduce length of stay following major hepatic resection.",
                    "language": "en",
                    "extra": "Citation Key: smith2026enhanced"
                }),
                vec!["Key Paper", "Review", "LegacyTag"],
                Some(seed_keys::COL_META),
                None,
            ),
            (
                seed_keys::ITEM_GPU,
                json!({
                    "itemType": "conferencePaper",
                    "title": "Sub-millisecond retained-mode GPU layout and text shaping",
                    "creators": [
                        { "creatorType": "author", "firstName": "Nathan", "lastName": "Sobo" },
                        { "creatorType": "author", "firstName": "Antonio", "lastName": "Scandurra" }
                    ],
                    "proceedingsTitle": "Proceedings of ACM UIST",
                    "publicationTitle": "Proceedings of ACM UIST",
                    "pages": "142-156",
                    "date": "2025-10-14",
                    "DOI": "10.1145/3654777.3676388",
                    "abstractNote": "Hybrid immediate- and retained-mode GPU UI architecture delivering deterministic 120 Hz pacing.",
                    "language": "en",
                    "extra": "Citation Key: sobo2025gpu"
                }),
                vec!["Starred", "Methodology"],
                Some(seed_keys::COL_SYSTEMS),
                None,
            ),
            (
                seed_keys::ITEM_ARABIC,
                json!({
                    "itemType": "journalArticle",
                    "title": "دقة النماذج التأسيسية في التصوير الشعاعي السريري",
                    "creators": [
                        { "creatorType": "author", "firstName": "ليلى", "lastName": "المنصور" }
                    ],
                    "publicationTitle": "المجلة العربية للطب السريري",
                    "date": "2025-06-10",
                    "DOI": "10.5555/arabic.radiology.2025",
                    "abstractNote": "دراسة سريرية متعددة المراكز لتقييم دقة التشخيص الشعاعي بالذكاء الاصطناعي.",
                    "language": "ar",
                    "extra": "Citation Key: almansour2025radiology"
                }),
                vec!["RTL", "Key Paper"],
                Some(seed_keys::COL_RTL),
                Some(seed_keys::ATT_ARABIC_PDF),
            ),
            (
                seed_keys::ITEM_HEBREW,
                json!({
                    "itemType": "book",
                    "title": "התאוששות מואצת לאחר ניתוח כבד והשתלה",
                    "creators": [
                        { "creatorType": "author", "firstName": "נועה", "lastName": "לוי" }
                    ],
                    "publisher": "הוצאת האוניברסיטה",
                    "date": "2024-11-01",
                    "ISBN": "978-965-00-1234-5",
                    "abstractNote": "סקירה מקיפה של פרוטוקולי שיקום מהיר לאחר ניתוחי כבד.",
                    "language": "he",
                    "extra": "Citation Key: levi2024liver"
                }),
                vec!["RTL", "Review"],
                Some(seed_keys::COL_RTL),
                None,
            ),
            (
                seed_keys::ITEM_FUZZY_SPRING,
                json!({
                    "itemType": "book",
                    "title": "Bayesian Multilevel Workflows for Empirical Medicine",
                    "creators": [
                        { "creatorType": "author", "firstName": "Richard", "lastName": "McElreath" }
                    ],
                    "publisher": "CRC Press",
                    "date": "Spring 2020",
                    "ISBN": "978-0367139919",
                    "abstractNote": "Causal inference and multilevel modeling with fuzzy seasonal publication metadata.",
                    "language": "en"
                }),
                vec!["Methodology", "LegacyTag"],
                Some(seed_keys::COL_CLINICAL),
                None,
            ),
            (
                seed_keys::ITEM_FUZZY_CIRCA,
                json!({
                    "itemType": "book",
                    "title": "Historical Treatise on Anatomical Atlas Engraving",
                    "creators": [
                        { "creatorType": "author", "firstName": "Henry", "lastName": "Gray" }
                    ],
                    "publisher": "Longmans",
                    "date": "c. 1890",
                    "abstractNote": "Archival anatomical monograph with approximate circa dating.",
                    "language": "en"
                }),
                vec!["Archival"],
                None,
                None,
            ),
            (
                seed_keys::ITEM_DUP_COPY,
                json!({
                    "itemType": "journalArticle",
                    "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
                    "creators": [
                        { "creatorType": "author", "firstName": "David", "lastName": "Patel" }
                    ],
                    "publicationTitle": "The Lancet Digital Health",
                    "date": "2026-04-12",
                    "DOI": "10.1016/S2589-7500(26)00042-1",
                    "language": "en"
                }),
                vec!["Review"],
                Some(seed_keys::COL_CLINICAL),
                None,
            ),
        ];

        for (key, data, tags, col_opt, att_key_opt) in items {
            let map = data.as_object().cloned().unwrap_or_default();
            create_item(
                &db,
                &map,
                Some(1),
                CreateItemOptions {
                    key: Some(key.into()),
                    now_iso: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("seed create_item {key}: {e}"))?;

            let tag_vec: Vec<String> = tags.into_iter().map(str::to_owned).collect();
            add_tags(&db, key, &tag_vec).map_err(|e| anyhow::anyhow!("{e}"))?;

            if let Some(ck) = col_opt {
                add_items_to_collection(&db, ck, &[key.to_owned()])
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }

            if let Some(att_key) = att_key_opt {
                let mut att_map = json!({
                    "itemType": "attachment",
                    "parentItem": key,
                    "title": "Full Text PDF",
                    "linkMode": "imported_file",
                    "contentType": "application/pdf"
                })
                .as_object()
                .cloned()
                .unwrap_or_default();
                if let Some(ref p) = demo_pdf {
                    att_map.insert("path".into(), json!(p));
                }
                create_item(
                    &db,
                    &att_map,
                    Some(1),
                    CreateItemOptions {
                        key: Some(att_key.into()),
                        now_iso: None,
                    },
                )
                .map_err(|e| anyhow::anyhow!("{e}"))?;
                // `create_item` does not store an attachment's file path, so record the demo PDF
                // on the attachment row itself; opening it must find a real file (there is no
                // demo-PDF fallback outside the demo library).
                if let Some(ref p) = demo_pdf {
                    db.execute(
                        "UPDATE attachments SET path = ? WHERE item_key = ?",
                        &[
                            SqlValue::Text(p.clone()),
                            SqlValue::Text(att_key.to_owned()),
                        ],
                    )
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                }
            }
        }

        // Seed a Zotero v9 Rich Note with headings, formatting, colors, table, math, citation,
        // PDF annotation back-link, and RTL Arabic/Hebrew blocks.
        let rich_note_html = r#"<div data-schema-version="9"><h1 dir="rtl">ملخص الدراسة</h1><p>Pooled sensitivity reached <strong>0.93</strong> with <span style="background-color: #ffd400">site calibration</span> and <span style="color: #2b5fa8">key insight</span>.</p><p><span class="highlight" data-annotation="%7B%22attachmentURI%22%3A%22http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Ftest%2Fitems%2FATT00001%22%2C%22pageLabel%22%3A%222%22%2C%22position%22%3A%7B%22pageIndex%22%3A1%7D%2C%22color%22%3A%22%23ffd400%22%7D">&quot;Prospective multi-centre calibration&quot;</span> <span class="citation" data-citation="%7B%22citationItems%22%3A%5B%7B%22locator%22%3A%222%22%7D%5D%7D">(Patel, 2026, p. 2)</span></p><table><thead><tr><th>Metric</th><th>Value</th></tr></thead><tbody><tr><td>Sensitivity</td><td>0.93</td></tr><tr><td>Specificity</td><td>0.89</td></tr></tbody></table><p>Inline <span class="math">$AUC = 0.94$</span> metric.</p><blockquote dir="rtl"><p>ציטוט בעברית מתוך המאמר</p></blockquote></div>"#;
        let note_map = json!({
            "itemType": "note",
            "parentItem": seed_keys::ITEM_LANCET,
            "note": rich_note_html
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        create_item(
            &db,
            &note_map,
            Some(1),
            CreateItemOptions {
                key: Some(seed_keys::NOTE_RICH_V9.into()),
                now_iso: None,
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Related link between ITEM_LANCET and ITEM_NEJM
        add_related(
            &db,
            seed_keys::ITEM_LANCET,
            &[seed_keys::ITEM_NEJM.to_owned()],
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Seed a saved search
        create_saved_search(
            &db,
            &json!({
                "name": "Recent Key Papers",
                "conditions": [
                    { "field": "tag", "operator": "is", "value": "Key Paper" },
                    { "field": "year", "operator": "isAfter", "value": "2024" }
                ],
                "options": { "joinMode": "all" }
            }),
            &SystemClock,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        let _ = rebuild_search_index(&db);
        Ok(fixture)
    }

    pub fn open_db(&self) -> Result<RusqliteBackend> {
        RusqliteBackend::open_library(self.db_path_str()?)
            .map_err(|e| anyhow::anyhow!("open temp library DB: {e}"))
    }

    pub fn db_path_str(&self) -> Result<&str> {
        self.db_path
            .to_str()
            .context("temporary DB path is not valid UTF-8")
    }
}

/// Folders whose database was still open when their fixture was dropped; removed when the process exits.
static PENDING_REMOVAL: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

extern "C" fn remove_pending_folders() {
    let folders = std::mem::take(&mut *PENDING_REMOVAL.lock().unwrap_or_else(|p| p.into_inner()));
    // Best effort: a database that this process still holds open is only released when it ends,
    // and the next test process removes the folder then (`remove_folders_of_finished_processes`).
    for dir in folders {
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(windows)]
fn process_is_running(pid: u32) -> bool {
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    }
    // SAFETY: plain Win32 calls; the handle is closed straight away and never used.
    unsafe {
        let handle = OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, 0, pid);
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

#[cfg(not(windows))]
fn process_is_running(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists() || !Path::new("/proc/self").exists()
}

/// Remove fixture folders that earlier test processes could not (their app still held the
/// database open when they ended). The folder name carries the owner's process id; a folder whose
/// owner has ended is nobody's, so it is removed. Runs once per process, before its first fixture.
fn remove_folders_of_finished_processes() {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("zn-ui-tests-") {
                continue;
            }
            // zn-ui-tests-{label}-{pid}-{seq}-{nanos}
            let mut parts = name.rsplit('-');
            let (Some(nanos), Some(seq), Some(pid)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let (true, true, true) = (all_digits(nanos), all_digits(seq), all_digits(pid)) else {
                continue;
            };
            let Ok(pid) = pid.parse::<u32>() else {
                continue;
            };
            if pid != std::process::id() && !process_is_running(pid) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    });
}

fn remove_when_process_exits(dir: PathBuf) {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        // SAFETY: `atexit` is the C runtime's own function and the callback is a plain
        // `extern "C" fn` that takes no arguments and never unwinds into the runtime.
        unsafe { atexit(remove_pending_folders) };
    });
    PENDING_REMOVAL
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(dir);
}

impl Drop for TempLibraryFixture {
    /// Windows refuses to remove a database file that is still open, and a test's app (which owns
    /// the connection) often outlives its fixture: removing the folder then fails after doing
    /// slow, partial work. Opening for removal the database file alone tells at once whether it is
    /// still open. If it is, the folder is removed when the process exits instead.
    fn drop(&mut self) {
        match fs::remove_file(&self.db_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return remove_when_process_exits(std::mem::take(&mut self.dir)),
        }
        if fs::remove_dir_all(&self.dir).is_err() && self.dir.exists() {
            remove_when_process_exits(std::mem::take(&mut self.dir));
        }
    }
}

/// RAII guard isolating process config environment variables under `GPUI_TEST_LOCK` so tests never
/// touch real desktop user config files, and never see each other's saved preferences (the UI tests
/// run as one program, so a preference one test saves is otherwise read by the next).
///
/// Every place the app looks for its config and data folders points inside a test folder through
/// `ZN_CONFIG_DIR` and `ZN_DATA_DIR`, which the app honours on every platform. The guard never
/// changes `HOME` or any other system variable: changing `HOME` under a running macOS app
/// crashes AppKit / CoreText. With a fixture that folder is the fixture's, and
/// `ZN_COLLECTION_STYLE` / `ZN_READ_STATE` point at its files. Without one, the guard makes an
/// empty scratch folder (a plain folder, removed on drop) and turns those two stores off, so even
/// a reader's saved page or a preference never reaches the real user folders or the next test.
pub struct EnvIsolationGuard {
    _lock: MutexGuard<'static, ()>,
    prev: Vec<(&'static str, Option<String>)>,
    scratch: Option<PathBuf>,
}

impl EnvIsolationGuard {
    pub fn enter(fixture: Option<&TempLibraryFixture>) -> Self {
        static SCRATCH_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let lock = GPUI_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (config_dir, scratch) = match fixture {
            Some(f) => (f.appdata_dir.clone(), None),
            None => {
                let seq = SCRATCH_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("zn-ui-test-env-{}-{seq}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).expect("create scratch config folder");
                (dir.clone(), Some(dir))
            }
        };
        let mut set: Vec<(&'static str, std::ffi::OsString)> = Vec::new();
        for var in ["ZN_CONFIG_DIR", "ZN_DATA_DIR"] {
            set.push((var, config_dir.clone().into_os_string()));
        }
        match fixture {
            Some(f) => {
                set.push((
                    "ZN_COLLECTION_STYLE",
                    f.collection_style_path.clone().into_os_string(),
                ));
                set.push(("ZN_READ_STATE", f.read_state_path.clone().into_os_string()));
            }
            None => {
                set.push(("ZN_COLLECTION_STYLE", "off".into()));
                set.push(("ZN_READ_STATE", "off".into()));
            }
        }
        let prev = set
            .iter()
            .map(|(k, _)| (*k, std::env::var(k).ok()))
            .collect();
        // SAFETY: Protected by `GPUI_TEST_LOCK`; no other test thread mutates these env vars while held.
        unsafe {
            for (k, v) in &set {
                std::env::set_var(k, v);
            }
        }
        Self {
            _lock: lock,
            prev,
            scratch,
        }
    }
}

impl Drop for EnvIsolationGuard {
    fn drop(&mut self) {
        // SAFETY: Protected by `GPUI_TEST_LOCK` until after this drop completes.
        unsafe {
            for (k, v) in &self.prev {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        if let Some(dir) = self.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
