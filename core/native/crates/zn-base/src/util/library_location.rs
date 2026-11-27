//! Where the zotero-next library database is (`core/src/library-location.ts`).
//!
//! Resolution order (`resolve_library`):
//! 1. `ZN_DB`, then `ZN_LIBRARY` (environment overrides)
//! 2. Saved setting: `<config>/zotero-next-gpui/library.json` (`{"path": "<library.sqlite>"}`)
//! 3. Legacy location `<home>/zotero-next/data/library.sqlite` (and `also_legacy`) when it exists;
//!    adopted into the setting unless `adopt == false`
//! 4. Default `<data>/zotero-next/library.sqlite` when it exists
//! 5. Nothing: `path: None`, caller starts first-run flow.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{CoreError, CoreResult};
use crate::traits::FsBackend;
use crate::util::platform_dirs::{config_dir, data_dir, env_get, home_dir, join_path, DirInput};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibrarySource {
    Env,
    Setting,
    Legacy,
    Default,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLibrary {
    /// The library database to open; `None` when nothing is configured or found (first run).
    pub path: Option<String>,
    pub source: LibrarySource,
    /// True when the file at `path` exists.
    pub exists: bool,
    /// True when the legacy location was just written to the setting.
    pub adopted: bool,
    /// Where a new library goes by default.
    pub default_path: String,
}

#[derive(Debug, Clone)]
pub struct ResolveOptions {
    pub dir: DirInput,
    /// Write the legacy location to the setting when found (default `true`).
    pub adopt: bool,
    /// Further places an older install may have kept the library, checked after `legacy_library_path`.
    pub also_legacy: Vec<String>,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            dir: DirInput::default(),
            adopt: true,
            also_legacy: Vec::new(),
        }
    }
}

/// The folder the GPUI app keeps its small state files in (`ui-state.json`, `startup.json`, `library.json`).
pub fn settings_dir(o: &DirInput) -> String {
    join_path(&config_dir(o), &["zotero-next-gpui"])
}

/// The shared "library path" setting; the Word add-in reads the same file.
pub fn settings_file(o: &DirInput) -> String {
    join_path(&settings_dir(o), &["library.json"])
}

/// Where a new library is created when the user has not chosen a place.
pub fn default_library_path(o: &DirInput) -> String {
    join_path(&data_dir(o), &["zotero-next", "library.sqlite"])
}

/// Where the library lived while zotero-next was a checkout in the home folder.
pub fn legacy_library_path(o: &DirInput) -> String {
    join_path(&home_dir(o), &["zotero-next", "data", "library.sqlite"])
}

/// Where a NEW library goes: the default path, or `library-2.sqlite`, `library-3.sqlite`, ...
/// beside it when that name is taken (portable version using an injected `exists` predicate).
pub fn fresh_library_path_with(o: &DirInput, mut exists: impl FnMut(&str) -> bool) -> String {
    let base = default_library_path(o);
    if !exists(&base) {
        return base;
    }
    let parent = Path::new(&base)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    for i in 2u64.. {
        let candidate = join_path(&parent, &[&format!("library-{i}.sqlite")]);
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Parse the `path` field from a `library.json` string, or `None` if invalid/blank.
pub fn parse_library_setting(json_text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json_text).ok()?;
    let obj = v.as_object()?;
    let path = obj.get("path")?.as_str()?;
    if path.trim().is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// Format an updated `library.json` preserving existing keys, with 1-space JSON indentation.
pub fn format_library_setting(existing_json: Option<&str>, path: &str) -> CoreResult<String> {
    let mut map = existing_json
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_else(Map::new);
    map.insert("path".to_string(), Value::String(path.to_string()));

    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    serde::Serialize::serialize(&Value::Object(map), &mut ser)?;
    String::from_utf8(buf).map_err(|e| CoreError::Json(e.to_string()))
}

pub fn read_library_setting_with(o: &DirInput, fs: &dyn FsBackend) -> Option<String> {
    let text = fs.read_to_string(&settings_file(o)).ok()?;
    parse_library_setting(&text)
}

pub fn save_library_setting_with(
    path: &str,
    o: &DirInput,
    fs: &dyn FsBackend,
    rename: impl FnOnce(&str, &str) -> CoreResult<()>,
    pid: u32,
) -> CoreResult<()> {
    let file = settings_file(o);
    let existing = fs.read_to_string(&file).ok();
    let formatted = format_library_setting(existing.as_deref(), path)?;
    if let Some(parent) = Path::new(&file).parent() {
        let p_str = parent.to_string_lossy();
        if !p_str.is_empty() {
            fs.create_dir_all(&p_str)?;
        }
    }
    let tmp = format!("{file}.{pid}.tmp");
    fs.write_bytes(&tmp, formatted.as_bytes())?;
    if let Err(e) = rename(&tmp, &file) {
        let _ = fs.remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Portable library resolver with injectable `exists`, `read_setting`, and `save_setting`.
pub fn resolve_library_with(
    opts: &ResolveOptions,
    exists: &dyn Fn(&str) -> bool,
    read_setting: &dyn Fn(&DirInput) -> Option<String>,
    save_setting: &dyn Fn(&str, &DirInput) -> CoreResult<()>,
) -> ResolvedLibrary {
    let default_path = default_library_path(&opts.dir);
    let found = |path: Option<String>, source: LibrarySource, adopted: bool| -> ResolvedLibrary {
        let ex = path.as_deref().is_some_and(exists);
        ResolvedLibrary {
            path,
            source,
            exists: ex,
            adopted,
            default_path: default_path.clone(),
        }
    };

    if let Some(from_env) = env_get(&opts.dir, "ZN_DB").or_else(|| env_get(&opts.dir, "ZN_LIBRARY")) {
        return found(Some(from_env), LibrarySource::Env, false);
    }

    if let Some(saved) = read_setting(&opts.dir) {
        return found(Some(saved), LibrarySource::Setting, false);
    }

    let legacy_main = legacy_library_path(&opts.dir);
    for legacy in std::iter::once(&legacy_main).chain(opts.also_legacy.iter()) {
        if !exists(legacy) {
            continue;
        }
        let mut adopted = false;
        if opts.adopt && save_setting(legacy, &opts.dir).is_ok() {
            adopted = true;
        }
        return found(Some(legacy.clone()), LibrarySource::Legacy, adopted);
    }

    if exists(&default_path) {
        return found(Some(default_path.clone()), LibrarySource::Default, false);
    }

    found(None, LibrarySource::None, false)
}

fn norm_path(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

pub fn is_real_library_with(
    path: &str,
    o: &DirInput,
    read_setting: impl FnOnce(&DirInput) -> Option<String>,
) -> bool {
    let target = norm_path(path);
    let candidates = [
        read_setting(o),
        Some(legacy_library_path(o)),
        Some(default_library_path(o)),
    ];
    candidates
        .into_iter()
        .flatten()
        .any(|r| !r.is_empty() && norm_path(&r) == target)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fresh_library_path(o: &DirInput) -> String {
    fresh_library_path_with(o, |p| Path::new(p).exists())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_library_setting(o: &DirInput) -> Option<String> {
    let text = std::fs::read_to_string(settings_file(o)).ok()?;
    parse_library_setting(&text)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_library_setting(path: &str, o: &DirInput) -> CoreResult<()> {
    let file = settings_file(o);
    let existing = std::fs::read_to_string(&file).ok();
    let formatted = format_library_setting(existing.as_deref(), path)?;
    if let Some(parent) = Path::new(&file).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    let tmp = format!("{file}.{}.tmp", std::process::id());
    std::fs::write(&tmp, formatted.as_bytes()).map_err(|e| CoreError::Io(e.to_string()))?;
    if let Err(e) = std::fs::rename(&tmp, &file) {
        let _ = std::fs::remove_file(&tmp);
        return Err(CoreError::Io(e.to_string()));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_library(opts: &ResolveOptions) -> ResolvedLibrary {
    resolve_library_with(
        opts,
        &|p| Path::new(p).exists(),
        &read_library_setting,
        &save_library_setting,
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_real_library(path: &str, o: &DirInput) -> bool {
    is_real_library_with(path, o, read_library_setting)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn dir_with_env(
        platform: Option<&str>,
        env: &[(&str, &str)],
        home: Option<&str>,
        app_data: Option<&str>,
    ) -> DirInput {
        let mut map = BTreeMap::new();
        for (k, v) in env {
            map.insert((*k).to_string(), (*v).to_string());
        }
        DirInput {
            platform: platform.map(str::to_string),
            env: Some(map),
            home: home.map(str::to_string),
            app_data: app_data.map(str::to_string),
        }
    }

    #[test]
    fn library_paths_follow_platform() {
        let lin = dir_with_env(Some("linux"), &[], Some("H"), None);
        let mac = dir_with_env(Some("darwin"), &[], Some("H"), None);
        let win = dir_with_env(Some("win32"), &[], Some("H"), None);

        assert_eq!(
            settings_file(&lin),
            join_path("H", &[".config", "zotero-next-gpui", "library.json"])
        );
        assert_eq!(
            default_library_path(&lin),
            join_path("H", &[".local", "share", "zotero-next", "library.sqlite"])
        );
        assert_eq!(
            settings_file(&mac),
            join_path("H", &["Library", "Application Support", "zotero-next-gpui", "library.json"])
        );
        assert_eq!(
            default_library_path(&mac),
            join_path("H", &["Library", "Application Support", "zotero-next", "library.sqlite"])
        );
        assert_eq!(
            settings_file(&win),
            join_path("H", &["AppData", "Roaming", "zotero-next-gpui", "library.json"])
        );
        assert_eq!(
            default_library_path(&win),
            join_path("H", &["AppData", "Roaming", "zotero-next", "library.sqlite"])
        );

        let isolated = dir_with_env(Some("linux"), &[("APPDATA", "S")], Some("H"), None);
        assert_eq!(
            settings_file(&isolated),
            join_path("S", &["zotero-next-gpui", "library.json"])
        );
        assert_eq!(
            default_library_path(&isolated),
            join_path("S", &["zotero-next", "library.sqlite"])
        );
        assert_eq!(
            default_library_path(&dir_with_env(None, &[("APPDATA", "A")], Some("H"), None)),
            join_path("A", &["zotero-next", "library.sqlite"])
        );
    }

    #[test]
    fn portable_fs_backend_helpers_work() {
        use std::cell::RefCell;

        struct MemFs(RefCell<BTreeMap<String, Vec<u8>>>);
        impl FsBackend for MemFs {
            fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
                self.0
                    .borrow()
                    .get(path)
                    .cloned()
                    .ok_or_else(|| CoreError::Io("not found".into()))
            }
            fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
                self.0.borrow_mut().insert(path.to_string(), data.to_vec());
                Ok(())
            }
            fn exists(&self, path: &str) -> bool {
                self.0.borrow().contains_key(path)
            }
            fn remove_file(&self, path: &str) -> CoreResult<()> {
                self.0.borrow_mut().remove(path);
                Ok(())
            }
            fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
                Ok(())
            }
            fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
                Ok(Vec::new())
            }
            fn file_size(&self, path: &str) -> CoreResult<u64> {
                self.read_bytes(path).map(|b| b.len() as u64)
            }
        }

        let fs = MemFs(RefCell::new(BTreeMap::new()));
        let loc = dir_with_env(Some("linux"), &[], Some("H"), Some("A"));
        assert_eq!(read_library_setting_with(&loc, &fs), None);

        save_library_setting_with(
            "/db/lib.sqlite",
            &loc,
            &fs,
            |from, to| {
                let data = fs.read_bytes(from)?;
                fs.write_bytes(to, &data)?;
                fs.remove_file(from)
            },
            42,
        )
        .unwrap();
        assert_eq!(read_library_setting_with(&loc, &fs).as_deref(), Some("/db/lib.sqlite"));
        assert!(is_real_library_with("/DB/LIB.SQLITE", &loc, |d| read_library_setting_with(d, &fs)));
        assert_eq!(fresh_library_path_with(&loc, |p| fs.exists(p)), default_library_path(&loc));
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod native_fs_tests {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new() -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let p = std::env::temp_dir().join(format!("zn-libloc-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn touch(p: &str) {
            let path = Path::new(p);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, b"").unwrap();
        }

        fn make_loc(root: &Path) -> DirInput {
            dir_with_env(
                None,
                &[],
                Some(&root.join("home").to_string_lossy()),
                Some(&root.join("appdata").to_string_lossy()),
            )
        }

        #[test]
        fn resolve_library_fresh_default_env_and_setting() {
            let tmp = TempDir::new();
            let loc = make_loc(&tmp.0);

            let r = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert_eq!(r.path, None);
            assert_eq!(r.source, LibrarySource::None);
            assert_eq!(r.default_path, default_library_path(&loc));
            assert!(!Path::new(&settings_file(&loc)).exists());

            touch(&default_library_path(&loc));
            let r = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert_eq!(
                r,
                ResolvedLibrary {
                    path: Some(default_library_path(&loc)),
                    source: LibrarySource::Default,
                    exists: true,
                    adopted: false,
                    default_path: default_library_path(&loc),
                }
            );

            // ZN_DB and ZN_LIBRARY override saved setting
            let saved = tmp.0.join("saved.sqlite").to_string_lossy().into_owned();
            save_library_setting(&saved, &loc).unwrap();
            touch(&legacy_library_path(&loc));

            let mut env_lib = loc.clone();
            env_lib.env.as_mut().unwrap().insert("ZN_LIBRARY".into(), "L.sqlite".into());
            let r_lib = resolve_library(&ResolveOptions {
                dir: env_lib,
                ..Default::default()
            });
            assert_eq!(r_lib.path.as_deref(), Some("L.sqlite"));
            assert_eq!(r_lib.source, LibrarySource::Env);

            let mut env_db = loc.clone();
            env_db.env.as_mut().unwrap().insert("ZN_LIBRARY".into(), "L.sqlite".into());
            env_db.env.as_mut().unwrap().insert("ZN_DB".into(), "D.sqlite".into());
            let r_db = resolve_library(&ResolveOptions {
                dir: env_db,
                ..Default::default()
            });
            assert_eq!(r_db.path.as_deref(), Some("D.sqlite"));
            assert_eq!(r_db.source, LibrarySource::Env);
            assert_eq!(read_library_setting(&loc).as_deref(), Some(saved.as_str()));

            // Saved setting wins over legacy/default and persists when file missing
            let mine = tmp.0.join("elsewhere").join("my.sqlite").to_string_lossy().into_owned();
            save_library_setting(&mine, &loc).unwrap();
            let r_missing = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert_eq!(r_missing.path.as_deref(), Some(mine.as_str()));
            assert_eq!(r_missing.source, LibrarySource::Setting);
            assert!(!r_missing.exists);
            assert!(!r_missing.adopted);

            touch(&mine);
            let r_present = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert!(r_present.exists);
        }

        #[test]
        fn damaged_setting_is_ignored() {
            let tmp = TempDir::new();
            let loc = make_loc(&tmp.0);
            let sf = settings_file(&loc);
            std::fs::create_dir_all(Path::new(&sf).parent().unwrap()).unwrap();
            std::fs::write(&sf, "{ not json").unwrap();
            assert_eq!(read_library_setting(&loc), None);
            std::fs::write(&sf, r#"{"path":5}"#).unwrap();
            assert_eq!(read_library_setting(&loc), None);
            assert_eq!(
                resolve_library(&ResolveOptions {
                    dir: loc,
                    ..Default::default()
                })
                .source,
                LibrarySource::None
            );
        }

        #[test]
        fn legacy_adoption_and_also_legacy() {
            let tmp = TempDir::new();
            let loc = make_loc(&tmp.0);
            let legacy = legacy_library_path(&loc);
            touch(&legacy);
            touch(&default_library_path(&loc));

            let first = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert_eq!(first.path.as_deref(), Some(legacy.as_str()));
            assert_eq!(first.source, LibrarySource::Legacy);
            assert!(first.exists);
            assert!(first.adopted);
            assert_eq!(read_library_setting(&loc).as_deref(), Some(legacy.as_str()));

            let second = resolve_library(&ResolveOptions {
                dir: loc.clone(),
                ..Default::default()
            });
            assert_eq!(second.path.as_deref(), Some(legacy.as_str()));
            assert_eq!(second.source, LibrarySource::Setting);
            assert!(!second.adopted);

            // adopt: false only looks
            let tmp2 = TempDir::new();
            let loc2 = make_loc(&tmp2.0);
            touch(&legacy_library_path(&loc2));
            let r2 = resolve_library(&ResolveOptions {
                dir: loc2.clone(),
                adopt: false,
                also_legacy: Vec::new(),
            });
            assert_eq!(r2.source, LibrarySource::Legacy);
            assert!(!r2.adopted);
            assert!(!Path::new(&settings_file(&loc2)).exists());

            // also_legacy
            let tmp3 = TempDir::new();
            let loc3 = make_loc(&tmp3.0);
            let own = tmp3.0.join("electrobun").join("library.sqlite").to_string_lossy().into_owned();
            touch(&own);
            let r3 = resolve_library(&ResolveOptions {
                dir: loc3,
                adopt: true,
                also_legacy: vec![own.clone()],
            });
            assert_eq!(r3.path.as_deref(), Some(own.as_str()));
            assert_eq!(r3.source, LibrarySource::Legacy);
        }

        #[test]
        fn fresh_saving_and_is_real_library() {
            let tmp = TempDir::new();
            let loc = make_loc(&tmp.0);
            let def = default_library_path(&loc);
            assert_eq!(fresh_library_path(&loc), def);
            touch(&def);
            let p2 = join_path(&Path::new(&def).parent().unwrap().to_string_lossy(), &["library-2.sqlite"]);
            assert_eq!(fresh_library_path(&loc), p2);
            touch(&p2);
            let p3 = join_path(&Path::new(&def).parent().unwrap().to_string_lossy(), &["library-3.sqlite"]);
            assert_eq!(fresh_library_path(&loc), p3);

            // Saving preserves other keys and leaves no temp file
            let sf = settings_file(&loc);
            std::fs::create_dir_all(Path::new(&sf).parent().unwrap()).unwrap();
            std::fs::write(&sf, r#"{"other":1}"#).unwrap();
            save_library_setting("X:\\lib.sqlite", &loc).unwrap();
            let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&sf).unwrap()).unwrap();
            assert_eq!(parsed["other"], 1);
            assert_eq!(parsed["path"], "X:\\lib.sqlite");
            assert!(!Path::new(&format!("{sf}.{}.tmp", std::process::id())).exists());

            // is_real_library
            let mine = tmp.0.join("mine.sqlite").to_string_lossy().into_owned();
            save_library_setting(&mine, &loc).unwrap();
            assert!(is_real_library(&mine.replace('\\', "/").to_uppercase(), &loc));
            assert!(is_real_library(&legacy_library_path(&loc), &loc));
            assert!(is_real_library(&default_library_path(&loc), &loc));
            assert!(!is_real_library(&tmp.0.join("copy.sqlite").to_string_lossy(), &loc));
        }
    }
}
