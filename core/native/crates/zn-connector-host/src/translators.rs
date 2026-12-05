//! Serves Zotero translator metadata and source code from disk (`connector-host/src/translators.ts`
//! and `core/src/translate/translators.ts`).
//!
//! Resolution order:
//! 1. `ZN_TRANSLATORS_DIR` (when it contains at least one `.js` translator)
//! 2. `<library folder>/translators` (when `db_path` is provided and that folder holds `.js` files)
//! 3. `ZN_ZOTERO_VENDOR/translators`
//! 4. `<ZNH_REPO ?? <home>/zotero-next>/core/vendor/zotero/translators`
//! 5. `<exe/cwd ancestors>/core/vendor/zotero/translators` or `<exe_dir>/vendor/zotero/translators`
//!
//! Both listing and reading enforce path-traversal and symlink-escape checks so untrusted
//! `translatorID` values or malicious filesystem entries can never read outside the translators folder.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::{Map, Value};

const HEADER_SCAN_BYTES: u64 = 16 * 1024;
const HEADER_SCAN_CHARS: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirSource {
    Env,
    Data,
    Vendored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatorEntry {
    pub translator_id: String,
    pub file_name: String,
    pub meta: Map<String, Value>,
}

#[derive(Debug, Clone)]
struct CachedDir {
    mtime: SystemTime,
    entries: Vec<TranslatorEntry>,
    metadata_json: String,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedDir>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDir>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_safe_js_filename(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('.')
        || !name.ends_with(".js")
        || name.contains('\0')
        || name.contains('/')
        || name.contains('\\')
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

fn has_translators(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries
        .filter_map(Result::ok)
        .any(|e| is_safe_js_filename(&e.file_name().to_string_lossy()))
}

fn env_non_empty(env_get: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    env_get(key).filter(|s| !s.is_empty())
}

fn vendored_candidates(env_get: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(vendor) = env_non_empty(env_get, "ZN_ZOTERO_VENDOR") {
        out.push(PathBuf::from(vendor).join("translators"));
    }

    let home = env_non_empty(env_get, "USERPROFILE").or_else(|| env_non_empty(env_get, "HOME"));
    let repo = env_non_empty(env_get, "ZNH_REPO")
        .or_else(|| home.map(|h| PathBuf::from(h).join("zotero-next").to_string_lossy().into_owned()));
    if let Some(r) = repo {
        let trimmed = r.trim_end_matches(['/', '\\']);
        out.push(
            PathBuf::from(trimmed)
                .join("core")
                .join("vendor")
                .join("zotero")
                .join("translators"),
        );
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        out.push(exe_dir.join("vendor").join("zotero").join("translators"));
        if let Some(parent) = exe_dir.parent() {
            out.push(parent.join("vendor").join("zotero").join("translators"));
        }
        for anc in exe_dir.ancestors() {
            out.push(
                anc.join("core")
                    .join("vendor")
                    .join("zotero")
                    .join("translators"),
            );
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            out.push(
                anc.join("core")
                    .join("vendor")
                    .join("zotero")
                    .join("translators"),
            );
        }
    }

    out
}

/// Resolve the active translators folder and its source, or `None` if no translators folder exists.
pub fn dir_for(db_path: Option<&str>) -> Option<(PathBuf, DirSource)> {
    dir_for_with(db_path, &|k| std::env::var(k).ok())
}

pub fn dir_for_with(
    db_path: Option<&str>,
    env_get: &dyn Fn(&str) -> Option<String>,
) -> Option<(PathBuf, DirSource)> {
    if let Some(env_dir) = env_non_empty(env_get, "ZN_TRANSLATORS_DIR") {
        let p = PathBuf::from(env_dir);
        if has_translators(&p) {
            return Some((p, DirSource::Env));
        }
    }

    if let Some(dbp) = db_path
        && !dbp.is_empty()
        && dbp != ":memory:"
        && let Some(parent) = Path::new(dbp).parent()
        && !parent.as_os_str().is_empty()
    {
        let data_translators = parent.join("translators");
        if has_translators(&data_translators) {
            return Some((data_translators, DirSource::Data));
        }
    }

    for cand in vendored_candidates(env_get) {
        if has_translators(&cand) {
            return Some((cand, DirSource::Vendored));
        }
    }

    None
}

/// Extract the leading `{ ... }` JSON metadata block followed by whitespace and a newline
/// (matching `/^\s*{[\S\s]*?}\s*?[\r\n]/` safely without regex and with string-aware braces).
fn extract_header_json(head: &str) -> Option<&str> {
    let without_bom = head.strip_prefix('\u{FEFF}').unwrap_or(head);
    let trimmed = without_bom.trim_start();
    if !trimmed.starts_with('{') {
        return None;
    }

    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escape = false;
    let mut end_idx = None;

    for (idx, ch) in trimmed.char_indices() {
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end_idx = Some(idx + ch.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }

    let end = end_idx?;
    let after = &trimmed[end..];
    // Match optional non-newline whitespace followed by \r or \n
    let mut saw_newline = false;
    for ch in after.chars() {
        if ch == '\r' || ch == '\n' {
            saw_newline = true;
            break;
        }
        if !ch.is_whitespace() {
            return None;
        }
    }
    if !saw_newline {
        return None;
    }
    Some(&trimmed[..end])
}

fn parse_translator_file(canonical_dir: &Path, path: &Path, file_name: &str) -> Option<TranslatorEntry> {
    let canonical_file = fs::canonicalize(path).ok()?;
    if !canonical_file.starts_with(canonical_dir) || !canonical_file.is_file() {
        return None;
    }

    let file = File::open(&canonical_file).ok()?;
    let mut buf = Vec::new();
    file.take(HEADER_SCAN_BYTES).read_to_end(&mut buf).ok()?;
    let lossy = String::from_utf8_lossy(&buf);
    let head = match lossy.char_indices().nth(HEADER_SCAN_CHARS) {
        Some((byte_idx, _)) => &lossy[..byte_idx],
        None => lossy.as_ref(),
    };

    let json_slice = extract_header_json(head)?;
    let mut map: Map<String, Value> = serde_json::from_str(json_slice).ok()?;
    let translator_id = map
        .get("translatorID")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let label_ok = map
        .get("label")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let type_ok = map
        .get("translatorType")
        .is_some_and(Value::is_number);
    if !label_ok || !type_ok {
        return None;
    }

    map.remove("fileName");
    Some(TranslatorEntry {
        translator_id,
        file_name: file_name.to_owned(),
        meta: map,
    })
}

fn load_dir_cached(dir: &Path) -> Option<CachedDir> {
    let canonical_dir = fs::canonicalize(dir).ok()?;
    // A directory mtime does not change when a file is edited in place, so use
    // the newest mtime of the dir and its safe `.js` files as the cache key.
    let mut mtime = fs::metadata(&canonical_dir).ok()?.modified().ok();
    if let Ok(rd) = fs::read_dir(&canonical_dir) {
        for entry in rd.flatten() {
            if !is_safe_js_filename(&entry.file_name().to_string_lossy()) {
                continue;
            }
            if let Some(m) = entry.metadata().ok().and_then(|md| md.modified().ok())
                && mtime.is_none_or(|cur| m > cur)
            {
                mtime = Some(m);
            }
        }
    }

    if let Some(mt) = mtime
        && let Some(hit) = cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&canonical_dir)
        && hit.mtime == mt
    {
        return Some(hit.clone());
    }

    let rd = fs::read_dir(&canonical_dir).ok()?;
    let mut entries = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_safe_js_filename(&name) {
            continue;
        }
        if let Some(parsed) = parse_translator_file(&canonical_dir, &entry.path(), &name) {
            entries.push(parsed);
        }
    }

    let metas: Vec<Value> = entries
        .iter()
        .map(|e| Value::Object(e.meta.clone()))
        .collect();
    let metadata_json = serde_json::to_string(&metas).ok()?;

    let cached = CachedDir {
        mtime: mtime.unwrap_or(SystemTime::UNIX_EPOCH),
        entries,
        metadata_json,
    };

    if mtime.is_some() {
        cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(canonical_dir, cached.clone());
    }

    Some(cached)
}

/// List parsed translator entries in `dir`.
pub fn list_translators(dir: &Path) -> Vec<TranslatorEntry> {
    load_dir_cached(dir).map(|c| c.entries).unwrap_or_default()
}

/// The JSON array `getTranslators` answers: each translator's metadata header (no `fileName`, no code).
pub fn translator_metadata(db_path: Option<&str>) -> Option<String> {
    let (dir, _) = dir_for(db_path)?;
    translator_metadata_in_dir(&dir)
}

pub fn translator_metadata_in_dir(dir: &Path) -> Option<String> {
    load_dir_cached(dir).map(|c| c.metadata_json)
}

/// The full source of one translator, or `None` when there is none with that ID.
///
/// Enforces path-traversal and symlink-escape protection: `translator_id` is never joined
/// onto a filesystem path, and the indexed `file_name` is canonicalized and verified to stay
/// inside `dir`.
pub fn translator_code(db_path: Option<&str>, translator_id: &str) -> Option<String> {
    let (dir, _) = dir_for(db_path)?;
    translator_code_in_dir(&dir, translator_id)
}

pub fn translator_code_in_dir(dir: &Path, translator_id: &str) -> Option<String> {
    if translator_id.is_empty()
        || translator_id.contains('\0')
        || translator_id.contains('/')
        || translator_id.contains('\\')
    {
        return None;
    }

    let cached = load_dir_cached(dir)?;
    let hit = cached
        .entries
        .iter()
        .find(|e| e.translator_id == translator_id)?;
    if !is_safe_js_filename(&hit.file_name) {
        return None;
    }

    let canonical_dir = fs::canonicalize(dir).ok()?;
    let target = fs::canonicalize(canonical_dir.join(&hit.file_name)).ok()?;
    if !target.starts_with(&canonical_dir) || !target.is_file() {
        return None;
    }

    let bytes = fs::read(&target).ok()?;
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zn-host-translators-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_translator(id: &str, label: &str, extra: &str) -> String {
        format!(
            "{{\n\t\"translatorID\": \"{id}\",\n\t\"label\": \"{label}\",\n\t\"target\": \"^https?://example\\\\.org/[0-9]{{4}}\",\n\t\"translatorType\": 4,\n\t\"priority\": 100{extra}\n}}\n\nfunction detectWeb() {{ return \"journalArticle\"; }}\n"
        )
    }

    #[test]
    fn metadata_and_code_from_custom_dir_including_bom_and_braces_in_strings() {
        let tmp = TempDir::new("basic");
        let dir = &tmp.0;

        // With UTF-8 BOM + brace inside target regex + multi-byte UTF-8 label
        let content_a = format!(
            "\u{FEFF}{}",
            sample_translator("11111111-1111-1111-1111-111111111111", "Café Journal", "")
        );
        fs::write(dir.join("Cafe.js"), content_a).unwrap();

        // Hidden file and non-translator JS must be ignored
        fs::write(dir.join(".hidden.js"), sample_translator("2222", "Hidden", "")).unwrap();
        fs::write(dir.join("bad.js"), "/* not json */\nfunction x() {}").unwrap();
        fs::write(dir.join("notes.txt"), "{}").unwrap();
        fs::create_dir_all(dir.join("subdir.js")).unwrap();

        let meta_json = translator_metadata_in_dir(dir).unwrap();
        let parsed: Vec<Value> = serde_json::from_str(&meta_json).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0]["translatorID"],
            "11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(parsed[0]["label"], "Café Journal");
        assert!(parsed[0].get("fileName").is_none());

        let code = translator_code_in_dir(dir, "11111111-1111-1111-1111-111111111111").unwrap();
        assert!(code.contains("function detectWeb()"));
        assert_eq!(translator_code_in_dir(dir, "nope"), None);
    }

    #[test]
    fn path_traversal_attempts_are_rejected() {
        let tmp = TempDir::new("traversal");
        let dir = &tmp.0;
        fs::write(
            dir.join("Safe.js"),
            sample_translator("safe-id", "Safe", ""),
        )
        .unwrap();
        fs::write(tmp.0.parent().unwrap().join("secret.js"), "SECRET").ok();

        for bad_id in [
            "",
            "../secret",
            "..\\secret",
            "a/b",
            "a\\b",
            "safe-id\0",
            "..",
            ".",
        ] {
            assert_eq!(translator_code_in_dir(dir, bad_id), None);
        }
    }

    #[test]
    fn dir_resolution_prefers_env_then_db_data_dir_then_vendored() {
        let tmp = TempDir::new("resolve");
        let env_dir = tmp.0.join("env_t");
        let data_dir = tmp.0.join("lib").join("translators");
        let db_path = tmp.0.join("lib").join("library.sqlite");
        fs::create_dir_all(&env_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(env_dir.join("A.js"), sample_translator("id-env", "Env", "")).unwrap();
        fs::write(
            data_dir.join("B.js"),
            sample_translator("id-data", "Data", ""),
        )
        .unwrap();

        let db_str = db_path.to_string_lossy().into_owned();
        let env_str = env_dir.to_string_lossy().into_owned();

        // 1. ZN_TRANSLATORS_DIR wins over db data dir
        let (chosen, src) = dir_for_with(Some(&db_str), &|k| {
            if k == "ZN_TRANSLATORS_DIR" {
                Some(env_str.clone())
            } else {
                None
            }
        })
        .unwrap();
        assert_eq!(chosen, env_dir);
        assert_eq!(src, DirSource::Env);

        // 2. Without ZN_TRANSLATORS_DIR, <db_dir>/translators wins
        let (chosen2, src2) = dir_for_with(Some(&db_str), &|_| None).unwrap();
        assert_eq!(chosen2, data_dir);
        assert_eq!(src2, DirSource::Data);
    }

    #[test]
    fn vendored_translators_load_from_repo_if_present() {
        // When run inside the zotero-next repo, dir_for(None) finds core/vendor/zotero/translators
        if let Some((dir, _)) = dir_for(None) {
            let meta = translator_metadata_in_dir(&dir).unwrap();
            let arr: Vec<Value> = serde_json::from_str(&meta).unwrap();
            assert!(arr.len() > 100);
            let embedded = arr
                .iter()
                .find(|v| v["label"] == "Embedded Metadata")
                .expect("Embedded Metadata translator present");
            let id = embedded["translatorID"].as_str().unwrap();
            let code = translator_code_in_dir(&dir, id).unwrap();
            assert!(code.contains(id));
            assert!(code.contains("function detectWeb"));
        }
    }
}

#[cfg(test)]
#[path = "translators_parity_tests.rs"]
mod parity_tests;
