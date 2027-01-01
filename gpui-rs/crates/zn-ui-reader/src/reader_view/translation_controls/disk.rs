//! Device-local, disposable cache for bilingual reading only. No paths, paper
//! identifiers, selected text or original paragraphs are stored in the table.
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use zn_base::util::platform_dirs;

fn directory() -> PathBuf {
    #[cfg(test)]
    if std::env::var_os("ZN_TRANSLATION_UI_TEST").is_none()
        || platform_dirs::data_dir_override().is_none()
    {
        // Test threads must never read the real user's Auto preference.
        return std::env::temp_dir().join(format!(
            "zn-reader-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    }
    platform_dirs::data_dir_override()
        .map(|root| root.join("zinc-cache"))
        .unwrap_or_else(platform_dirs::zinc_cache_dir)
        .join("reading-translations-v1")
}

fn ensure_folder(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

pub(super) fn auto_enabled() -> bool {
    fs::read(directory().join("auto-selection")).is_ok_and(|s| s == b"on")
}
pub(super) fn remember_auto(on: bool) {
    let path = directory().join("auto-selection");
    if on {
        if ensure_folder(&directory()).is_ok() {
            let _ = fs::write(path, b"on");
        }
    } else {
        let _ = fs::remove_file(path);
    }
}

pub(super) fn preferred() -> Option<String> {
    fs::read_to_string(directory().join("language")).ok()
}
pub(super) fn remember(code: &str) {
    let dir = directory();
    if ensure_folder(&dir).is_ok() {
        let _ = fs::write(dir.join("language"), code);
    }
}

fn key(paper: &str, lang: &str, text: &str) -> [u8; 32] {
    let mut sha = Sha256::new();
    for part in ["google-auto-v1", paper, lang] {
        sha.update(part.as_bytes());
        sha.update([0]);
    }
    // Mirror the whitespace and soft-hyphen handling of the translation request.
    let normalized = text.replace('\u{ad}', "");
    for word in normalized.split_whitespace() {
        sha.update(word.as_bytes());
        sha.update(b" ");
    }
    sha.finalize().into()
}

fn open(dir: &Path) -> anyhow::Result<Connection> {
    ensure_folder(dir)?;
    let db = Connection::open(dir.join("paragraphs.sqlite3"))?;
    db.busy_timeout(Duration::from_millis(750))?;
    db.execute_batch(
        "PRAGMA max_page_count=32768;
     CREATE TABLE IF NOT EXISTS translations (
        digest BLOB PRIMARY KEY NOT NULL, translation TEXT NOT NULL CHECK(length(translation)>0)
    );",
    )?;
    Ok(db)
}

fn fetch(
    db: &Connection,
    paper: &str,
    lang: &str,
    texts: &[String],
) -> anyhow::Result<Vec<(String, String)>> {
    let mut stmt = db.prepare_cached("SELECT translation FROM translations WHERE digest=?1")?;
    let mut hits = Vec::new();
    for text in texts {
        let id = key(paper, lang, text);
        let hit: Option<String> = stmt
            .query_row([id.as_slice()], |row| row.get(0))
            .optional()?;
        if let Some(translated) = hit.filter(|s| !s.trim().is_empty()) {
            hits.push((text.clone(), translated));
        }
    }
    Ok(hits)
}

fn store(
    db: &Connection,
    paper: &str,
    lang: &str,
    text: &str,
    translation: &str,
) -> anyhow::Result<()> {
    if translation.trim().is_empty() || text.trim().is_empty() {
        return Ok(());
    }
    let id = key(paper, lang, text);
    db.prepare_cached("INSERT OR REPLACE INTO translations(digest,translation) VALUES(?1,?2)")?
        .execute(params![id.as_slice(), translation])?;
    Ok(())
}

// Reuse one lazy connection per reader. Only background jobs take this lock.
#[derive(Default, Clone)]
pub(super) struct Store(std::sync::Arc<std::sync::Mutex<Option<Connection>>>);
impl Store {
    fn with_db<T>(&self, f: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut slot = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("cache unavailable"))?;
        if slot.is_none() {
            *slot = Some(open(&directory())?);
        }
        let db = slot
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("cache unavailable"))?;
        f(db)
    }
    pub(super) fn lookup(
        &self,
        paper: &str,
        lang: &str,
        texts: &[String],
    ) -> Vec<(String, String)> {
        self.with_db(|db| fetch(db, paper, lang, texts))
            .unwrap_or_else(|_| {
                log::warn!("Could not read the bilingual paragraph cache");
                Vec::new()
            })
    }
    pub(super) fn save(&self, paper: &str, lang: &str, text: &str, translation: &str) {
        if self
            .with_db(|db| store(db, paper, lang, text, translation))
            .is_err()
        {
            log::warn!("Could not write the bilingual paragraph cache");
        }
    }
}

#[test]
fn bilingual_disk_isolated_and_reusable() {
    let dir = std::env::temp_dir().join(format!("zinc-translation-test-{}", std::process::id()));
    let get =
        |doc, lang, s: &str| fetch(&open(&dir).unwrap(), doc, lang, &[s.to_string()]).unwrap();
    store(&open(&dir).unwrap(), "a", "fr", "A word", "Un mot").unwrap();
    store(&open(&dir).unwrap(), "a", "fr", "A word", "  ").unwrap();
    assert_eq!(get("a", "fr", " A  \n word ")[0].1, "Un mot");
    assert!(get("a", "fr", "A sentence").is_empty());
    assert!(get("b", "fr", "A word").is_empty());
    assert!(get("a", "en", "A word").is_empty());
    assert!(
        !fs::read(dir.join("paragraphs.sqlite3"))
            .unwrap()
            .windows(6)
            .any(|s| s == b"A word")
    );
    fs::remove_file(dir.join("paragraphs.sqlite3")).unwrap();
    fs::remove_dir(dir).unwrap();
}
