//! The per-user standard folders of the operating system (`core/src/platform-dirs.ts`):
//!
//! - `config` / `data`:
//!   - Windows: `%APPDATA%` (`<home>\AppData\Roaming`) for both
//!   - macOS:   `~/Library/Application Support` for both
//!   - Linux:   `$XDG_CONFIG_HOME` (`~/.config`) for settings, `$XDG_DATA_HOME` (`~/.local/share`) for data
//! - `local data`: Windows `%LOCALAPPDATA%` (`<home>\AppData\Local`); macOS and Linux: same as data.
//!
//! An explicit `APPDATA` (and `LOCALAPPDATA` for local data) wins on every platform.
//!
//! `ZN_CONFIG_DIR` and `ZN_DATA_DIR` win over those (an explicit [`DirInput::app_data`] still
//! wins over `ZN_CONFIG_DIR` / `ZN_DATA_DIR`): a non-blank value replaces the config or data
//! folder outright, so tests and portable installs never depend on `HOME`. `ZN_DATA_DIR` also
//! replaces the local-data folder, and both also move where Zotero and Mendeley are looked for.
//! Like `APPDATA`, the override is a base folder: callers append their own subfolder
//! (`zotero-next-gpui`, `zotero-next`). The GPUI app's own `app_config_dir` uses the same
//! variables but takes the value as-is.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirInput {
    /// Default: host platform (`"win32"`, `"darwin"`, `"linux"`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Default: process environment on native targets, empty on wasm32.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    /// The user's home folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// Replaces the config and data folders outright.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_data: Option<String>,
}

pub fn join_path(base: &str, segs: &[&str]) -> String {
    // A POSIX-style base (`/opfs/zinc`: the browser's file store, always '/'-separated) stays '/'-separated on Windows, where
    // `PathBuf` would join it with '\'.
    if cfg!(windows) && base.starts_with('/') && !base.contains('\\') {
        let mut out = base.to_owned();
        for s in segs {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(s);
        }
        return out;
    }
    let mut p = PathBuf::from(base);
    for s in segs {
        p.push(s);
    }
    p.to_string_lossy().into_owned()
}

pub fn platform_of(o: &DirInput) -> &str {
    if let Some(p) = o.platform.as_deref()
        && !p.is_empty()
    {
        return p;
    }
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

pub fn env_get(o: &DirInput, key: &str) -> Option<String> {
    if let Some(env) = &o.env {
        return env.get(key).filter(|v| !v.is_empty()).cloned();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

fn non_empty(v: Option<&str>) -> Option<String> {
    v.filter(|s| !s.is_empty()).map(str::to_string)
}

/// Environment variable that replaces the config folder (see the module docs).
pub const CONFIG_DIR_ENV: &str = "ZN_CONFIG_DIR";
/// Environment variable that replaces the data and local-data folders (see the module docs).
pub const DATA_DIR_ENV: &str = "ZN_DATA_DIR";

/// A non-blank environment value, trimmed. Reads `o.env` when given, else the process
/// environment (nothing on wasm32).
fn trimmed_env(o: &DirInput, key: &str) -> Option<String> {
    env_get(o, key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The folder `key` names, else the throwaway folder of a test program that did not say where to look.
fn override_dir(o: &DirInput, key: &str) -> Option<String> {
    trimmed_env(o, key).or_else(|| {
        (o.env.is_none() && o.home.is_none())
            .then(|| test_program_dir(key))
            .flatten()
    })
}

/// A folder for this run of a test program, so that a test that sets no folder never reads or changes
/// the settings of the person who runs it. `None` in every other program and in release builds.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
fn test_program_dir(key: &str) -> Option<String> {
    static ROOT: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
        // cargo-nextest sets NEXTEST, also for the programs that a test starts. Miri runs only tests here, under a
        // name without a hash.
        (is_test_program(&stem) || cfg!(miri) || std::env::var_os("NEXTEST").is_some()).then(|| {
            let started = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            std::env::temp_dir().join(format!("zinc-test-{}-{started}", std::process::id()))
        })
    });
    ROOT.as_ref()
        .map(|root| root.join(key).to_string_lossy().into_owned())
}

#[cfg(not(all(debug_assertions, not(target_arch = "wasm32"))))]
fn test_program_dir(_key: &str) -> Option<String> {
    None
}

/// Cargo ends the names of test programs, and of no program it installs or runs, with a hash.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
fn is_test_program(stem: &str) -> bool {
    stem.rsplit_once('-')
        .is_some_and(|(_, hash)| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `ZN_CONFIG_DIR` from the process environment, when set and not blank (tests: a throwaway folder).
pub fn config_dir_override() -> Option<PathBuf> {
    override_dir(&DirInput::default(), CONFIG_DIR_ENV).map(PathBuf::from)
}

/// `ZN_DATA_DIR` from the process environment, when set and not blank (tests: a throwaway folder).
pub fn data_dir_override() -> Option<PathBuf> {
    override_dir(&DirInput::default(), DATA_DIR_ENV).map(PathBuf::from)
}

fn os_homedir() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if cfg!(target_os = "windows") {
            if let Some(up) = std::env::var("USERPROFILE").ok().filter(|v| !v.is_empty()) {
                return up;
            }
            if let (Some(hd), Some(hp)) = (
                std::env::var("HOMEDRIVE").ok().filter(|v| !v.is_empty()),
                std::env::var("HOMEPATH").ok().filter(|v| !v.is_empty()),
            ) {
                return format!("{hd}{hp}");
            }
            std::env::var("HOME").unwrap_or_default()
        } else {
            std::env::var("HOME").unwrap_or_default()
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        String::new()
    }
}

pub fn home_dir(o: &DirInput) -> String {
    if let Some(h) = non_empty(o.home.as_deref()) {
        return h;
    }
    let key = if platform_of(o) == "win32" {
        "USERPROFILE"
    } else {
        "HOME"
    };
    env_get(o, key).unwrap_or_else(os_homedir)
}

/// Where small settings and state files go.
pub fn config_dir(o: &DirInput) -> String {
    if let Some(explicit) = non_empty(o.app_data.as_deref())
        .or_else(|| override_dir(o, CONFIG_DIR_ENV))
        .or_else(|| env_get(o, "APPDATA"))
    {
        return explicit;
    }
    let home = home_dir(o);
    match platform_of(o) {
        "win32" => join_path(&home, &["AppData", "Roaming"]),
        "darwin" => join_path(&home, &["Library", "Application Support"]),
        _ => env_get(o, "XDG_CONFIG_HOME").unwrap_or_else(|| join_path(&home, &[".config"])),
    }
}

fn data_dir_inner(o: &DirInput, allow_appdata: bool) -> String {
    let input_override = if allow_appdata { non_empty(o.app_data.as_deref()) } else { None };
    let appdata = if allow_appdata { env_get(o, "APPDATA") } else { None };
    if let Some(explicit) = input_override
        .or_else(|| override_dir(o, DATA_DIR_ENV))
        .or(appdata)
    {
        return explicit;
    }
    let home = home_dir(o);
    match platform_of(o) {
        "win32" => join_path(&home, &["AppData", "Roaming"]),
        "darwin" => join_path(&home, &["Library", "Application Support"]),
        _ => env_get(o, "XDG_DATA_HOME").unwrap_or_else(|| join_path(&home, &[".local", "share"])),
    }
}

/// Where user data (the default library) goes.
pub fn data_dir(o: &DirInput) -> String {
    data_dir_inner(o, true)
}

/// Machine-local data that must not roam (updates, helper binaries).
pub fn local_data_dir(o: &DirInput) -> String {
    if let Some(explicit) = override_dir(o, DATA_DIR_ENV).or_else(|| env_get(o, "LOCALAPPDATA")) {
        return explicit;
    }
    if platform_of(o) == "win32" {
        return join_path(&home_dir(o), &["AppData", "Local"]);
    }
    data_dir_inner(o, false)
}

/// Where files go that can be made again. `None` when the home folder is not known.
pub fn cache_dir(o: &DirInput) -> Option<String> {
    if let Some(explicit) = trimmed_env(o, "XDG_CACHE_HOME").or_else(|| trimmed_env(o, "LOCALAPPDATA")) {
        return Some(explicit);
    }
    let home = non_empty(Some(&home_dir(o)))?;
    Some(match platform_of(o) {
        "win32" => join_path(&home, &["AppData", "Local"]),
        "darwin" => join_path(&home, &["Library", "Caches"]),
        _ => join_path(&home, &[".cache"]),
    })
}

/// Zinc's own folder in [`cache_dir`].
pub fn zinc_cache_dir() -> PathBuf {
    cache_dir(&DirInput::default()).map_or_else(
        || std::env::temp_dir().join("zinc-cache"),
        |dir| PathBuf::from(dir).join("zinc"),
    )
}

/// The folder that holds Zotero's profile folders (each with a `prefs.js`).
pub fn zotero_profiles_dir(o: &DirInput) -> String {
    let platform = platform_of(o);
    let explicit = non_empty(o.app_data.as_deref())
        .or_else(|| override_dir(o, CONFIG_DIR_ENV))
        .or_else(|| env_get(o, "APPDATA"));
    if platform == "win32" {
        let base = explicit.unwrap_or_else(|| join_path(&home_dir(o), &["AppData", "Roaming"]));
        return join_path(&base, &["Zotero", "Zotero", "Profiles"]);
    }
    if let Some(exp) = explicit {
        return join_path(&exp, &["Zotero", "Zotero", "Profiles"]);
    }
    if platform == "darwin" {
        return join_path(
            &home_dir(o),
            &["Library", "Application Support", "Zotero", "Profiles"],
        );
    }
    join_path(&home_dir(o), &[".zotero", "zotero"])
}

/// Places Mendeley Desktop may keep its data, most likely first.
pub fn mendeley_data_dirs(o: &DirInput) -> Vec<String> {
    let platform = platform_of(o);
    let mut dirs = Vec::new();
    let sandbox = override_dir(o, DATA_DIR_ENV);
    let local = sandbox.clone().or_else(|| env_get(o, "LOCALAPPDATA")).or_else(|| {
        if platform == "win32" {
            Some(join_path(&home_dir(o), &["AppData", "Local"]))
        } else {
            None
        }
    });
    if let Some(loc) = local {
        dirs.push(join_path(&loc, &["Mendeley Ltd", "Mendeley Desktop"]));
        dirs.push(join_path(&loc, &["Mendeley Ltd.", "Mendeley Desktop"]));
    }
    if sandbox.is_some() {
        // An isolated run looks only inside its own folder, never in the real user's.
        return dirs;
    }
    if platform == "darwin" {
        dirs.push(join_path(
            &home_dir(o),
            &["Library", "Application Support", "Mendeley Desktop"],
        ));
    } else if platform != "win32" {
        let base = env_get(o, "XDG_DATA_HOME")
            .unwrap_or_else(|| join_path(&home_dir(o), &[".local", "share"]));
        dirs.push(join_path(
            &base,
            &["data", "Mendeley Ltd.", "Mendeley Desktop"],
        ));
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_input(platform: &str, env: &[(&str, &str)], home: Option<&str>, app_data: Option<&str>) -> DirInput {
        let mut map = BTreeMap::new();
        for (k, v) in env {
            map.insert((*k).to_string(), (*v).to_string());
        }
        DirInput {
            platform: Some(platform.to_string()),
            env: Some(map),
            home: home.map(str::to_string),
            app_data: app_data.map(str::to_string),
        }
    }

    #[test]
    fn config_dir_per_platform_and_overrides() {
        let win = dir_input("win32", &[], Some("H"), None);
        let mac = dir_input("darwin", &[], Some("H"), None);
        let lin = dir_input("linux", &[], Some("H"), None);

        assert_eq!(config_dir(&win), join_path("H", &["AppData", "Roaming"]));
        assert_eq!(config_dir(&mac), join_path("H", &["Library", "Application Support"]));
        assert_eq!(config_dir(&lin), join_path("H", &[".config"]));
        assert_eq!(
            config_dir(&dir_input("linux", &[("XDG_CONFIG_HOME", "X")], Some("H"), None)),
            "X"
        );
        assert_eq!(
            config_dir(&dir_input("linux", &[("XDG_CONFIG_HOME", "")], Some("H"), None)),
            join_path("H", &[".config"])
        );

        for p in ["win32", "darwin", "linux"] {
            assert_eq!(
                config_dir(&dir_input(
                    p,
                    &[("APPDATA", "A"), ("XDG_CONFIG_HOME", "X")],
                    Some("H"),
                    None
                )),
                "A"
            );
        }
        assert_eq!(
            config_dir(&dir_input("linux", &[("APPDATA", "A")], Some("H"), Some("O"))),
            "O"
        );
    }

    #[test]
    fn data_dir_per_platform_and_overrides() {
        let win = dir_input("win32", &[], Some("H"), None);
        let mac = dir_input("darwin", &[], Some("H"), None);
        let lin = dir_input("linux", &[], Some("H"), None);

        assert_eq!(data_dir(&win), config_dir(&win));
        assert_eq!(data_dir(&mac), config_dir(&mac));
        assert_eq!(data_dir(&lin), join_path("H", &[".local", "share"]));
        assert_eq!(
            data_dir(&dir_input(
                "linux",
                &[("XDG_DATA_HOME", "D"), ("XDG_CONFIG_HOME", "C")],
                Some("H"),
                None
            )),
            "D"
        );
        assert_eq!(
            data_dir(&dir_input(
                "linux",
                &[("APPDATA", "A"), ("XDG_DATA_HOME", "D")],
                Some("H"),
                None
            )),
            "A"
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_test_that_names_no_folder_never_gets_the_real_one() {
        let temp = std::env::temp_dir();
        let o = DirInput::default();
        for dir in [config_dir(&o), data_dir(&o), local_data_dir(&o), zotero_profiles_dir(&o)] {
            assert!(PathBuf::from(&dir).starts_with(&temp), "{dir}");
        }
        assert_ne!(config_dir_override(), data_dir_override());
        assert!(is_test_program("zn_ui_state-b1a3262aa721d63e"));
        for real in ["zinc-gpui", "zinc-cite-api", "zinc-host", "zinc"] {
            assert!(!is_test_program(real), "{real}");
        }
    }

    #[test]
    fn zn_config_dir_wins_over_appdata_xdg_and_home_on_every_platform() {
        for p in ["win32", "darwin", "linux"] {
            let env = [
                ("ZN_CONFIG_DIR", "Z"),
                ("APPDATA", "A"),
                ("XDG_CONFIG_HOME", "X"),
                ("HOME", "H2"),
            ];
            assert_eq!(config_dir(&dir_input(p, &env, Some("H"), None)), "Z", "{p}");
            // An explicit `app_data` input still beats the variable.
            assert_eq!(config_dir(&dir_input(p, &env, Some("H"), Some("O"))), "O", "{p}");
            // Blank or whitespace-only values are ignored; a padded value is trimmed.
            assert_eq!(
                config_dir(&dir_input(p, &[("ZN_CONFIG_DIR", "  "), ("APPDATA", "A")], Some("H"), None)),
                "A",
                "{p}"
            );
            assert_eq!(
                config_dir(&dir_input(p, &[("ZN_CONFIG_DIR", " Z ")], Some("H"), None)),
                "Z",
                "{p}"
            );
        }
        // ZN_DATA_DIR does not move the config folder.
        assert_eq!(
            config_dir(&dir_input("linux", &[("ZN_DATA_DIR", "D")], Some("H"), None)),
            join_path("H", &[".config"])
        );
    }

    #[test]
    fn zn_data_dir_wins_over_appdata_xdg_and_localappdata_on_every_platform() {
        for p in ["win32", "darwin", "linux"] {
            let env = [
                ("ZN_DATA_DIR", "Z"),
                ("APPDATA", "A"),
                ("LOCALAPPDATA", "L"),
                ("XDG_DATA_HOME", "X"),
            ];
            assert_eq!(data_dir(&dir_input(p, &env, Some("H"), None)), "Z", "{p}");
            assert_eq!(local_data_dir(&dir_input(p, &env, Some("H"), None)), "Z", "{p}");
            assert_eq!(data_dir(&dir_input(p, &env, Some("H"), Some("O"))), "O", "{p}");
            assert_eq!(
                data_dir(&dir_input(p, &[("ZN_DATA_DIR", ""), ("APPDATA", "A")], Some("H"), None)),
                "A",
                "{p}"
            );
        }
        // ZN_CONFIG_DIR does not move the data folder.
        assert_eq!(
            data_dir(&dir_input("linux", &[("ZN_CONFIG_DIR", "C")], Some("H"), None)),
            join_path("H", &[".local", "share"])
        );
    }

    #[test]
    fn overrides_also_sandbox_the_zotero_and_mendeley_lookups() {
        let cfg = dir_input("darwin", &[("ZN_CONFIG_DIR", "Z")], Some("H"), None);
        assert_eq!(
            zotero_profiles_dir(&cfg),
            join_path("Z", &["Zotero", "Zotero", "Profiles"])
        );
        let data = dir_input("darwin", &[("ZN_DATA_DIR", "Z")], Some("H"), None);
        assert_eq!(
            mendeley_data_dirs(&data),
            vec![
                join_path("Z", &["Mendeley Ltd", "Mendeley Desktop"]),
                join_path("Z", &["Mendeley Ltd.", "Mendeley Desktop"]),
            ]
        );
    }

    #[test]
    fn home_dir_precedence() {
        assert_eq!(
            home_dir(&dir_input("win32", &[("USERPROFILE", "U"), ("HOME", "X")], None, None)),
            "U"
        );
        assert_eq!(
            home_dir(&dir_input("linux", &[("USERPROFILE", "U"), ("HOME", "X")], None, None)),
            "X"
        );
        assert_eq!(
            home_dir(&dir_input("linux", &[("HOME", "X")], Some("G"), None)),
            "G"
        );
    }

    #[test]
    fn cache_dir_per_platform() {
        let of = |platform, env: &[(&str, &str)]| cache_dir(&dir_input(platform, env, Some("H"), None)).unwrap();
        assert_eq!(of("win32", &[]), join_path("H", &["AppData", "Local"]));
        assert_eq!(of("darwin", &[]), join_path("H", &["Library", "Caches"]));
        assert_eq!(of("linux", &[]), join_path("H", &[".cache"]));
        assert_eq!(of("win32", &[("LOCALAPPDATA", "L")]), "L");
        assert_eq!(of("linux", &[("XDG_CACHE_HOME", "X"), ("LOCALAPPDATA", "L")]), "X");
    }

    #[test]
    fn local_data_dir_per_platform() {
        let win = dir_input("win32", &[], Some("H"), None);
        let mac = dir_input("darwin", &[], Some("H"), None);
        let lin = dir_input("linux", &[], Some("H"), None);

        assert_eq!(local_data_dir(&win), join_path("H", &["AppData", "Local"]));
        assert_eq!(
            local_data_dir(&dir_input("linux", &[("LOCALAPPDATA", "L")], Some("H"), None)),
            "L"
        );
        assert_eq!(
            local_data_dir(&mac),
            join_path("H", &["Library", "Application Support"])
        );
        assert_eq!(local_data_dir(&lin), join_path("H", &[".local", "share"]));
        assert_eq!(
            local_data_dir(&dir_input("linux", &[("XDG_DATA_HOME", "D")], Some("H"), None)),
            "D"
        );
        assert_eq!(
            local_data_dir(&dir_input("linux", &[("APPDATA", "A")], Some("H"), None)),
            join_path("H", &[".local", "share"])
        );
    }

    #[test]
    fn zotero_profiles_dir_per_platform() {
        let win = dir_input("win32", &[], Some("H"), None);
        let mac = dir_input("darwin", &[], Some("H"), None);

        assert_eq!(
            zotero_profiles_dir(&win),
            join_path("H", &["AppData", "Roaming", "Zotero", "Zotero", "Profiles"])
        );
        assert_eq!(
            zotero_profiles_dir(&dir_input("win32", &[("APPDATA", "A")], Some("H"), None)),
            join_path("A", &["Zotero", "Zotero", "Profiles"])
        );
        assert_eq!(
            zotero_profiles_dir(&mac),
            join_path("H", &["Library", "Application Support", "Zotero", "Profiles"])
        );
        assert_eq!(
            zotero_profiles_dir(&dir_input("linux", &[("XDG_CONFIG_HOME", "X")], Some("H"), None)),
            join_path("H", &[".zotero", "zotero"])
        );
        assert_eq!(
            zotero_profiles_dir(&dir_input("linux", &[("APPDATA", "A")], Some("H"), None)),
            join_path("A", &["Zotero", "Zotero", "Profiles"])
        );
    }

    #[test]
    fn mendeley_data_dirs_per_platform() {
        let win = dir_input("win32", &[], Some("H"), None);
        let mac = dir_input("darwin", &[], Some("H"), None);
        let lin = dir_input("linux", &[], Some("H"), None);

        assert_eq!(
            mendeley_data_dirs(&win),
            vec![
                join_path("H", &["AppData", "Local", "Mendeley Ltd", "Mendeley Desktop"]),
                join_path("H", &["AppData", "Local", "Mendeley Ltd.", "Mendeley Desktop"]),
            ]
        );
        assert_eq!(
            mendeley_data_dirs(&dir_input("win32", &[("LOCALAPPDATA", "L")], Some("H"), None))[0],
            join_path("L", &["Mendeley Ltd", "Mendeley Desktop"])
        );
        assert_eq!(
            mendeley_data_dirs(&mac),
            vec![join_path("H", &["Library", "Application Support", "Mendeley Desktop"])]
        );
        assert_eq!(
            mendeley_data_dirs(&lin),
            vec![join_path("H", &[".local", "share", "data", "Mendeley Ltd.", "Mendeley Desktop"])]
        );
        assert_eq!(
            mendeley_data_dirs(&dir_input("linux", &[("XDG_DATA_HOME", "D")], Some("H"), None)),
            vec![join_path("D", &["data", "Mendeley Ltd.", "Mendeley Desktop"])]
        );
    }
}
