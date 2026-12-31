//! Where to look for assistants and the programs they need.
//!
//! A program that the Finder or a Linux desktop starts gets a much shorter `PATH` than a terminal,
//! without the folders that npm, Homebrew and the assistants' own installers use. This module adds
//! them. It does not start the user's shell to ask: its files can run anything or wait for input.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Folders of the user's own programs, inside the home folder.
const HOME_FOLDERS: &[&str] = &[
    ".local/bin",
    "bin",
    ".claude/local",
    ".opencode/bin",
    ".bun/bin",
    ".volta/bin",
    ".npm-global/bin",
    ".local/share/pnpm",
    "Library/pnpm",
    ".local/share/mise/shims",
    ".asdf/shims",
    ".local/share/fnm/aliases/default/bin",
    "Library/Application Support/fnm/aliases/default/bin",
    ".cargo/bin",
];

/// Homebrew's folders and the usual one for programs an administrator installs.
const SHARED_FOLDERS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/home/linuxbrew/.linuxbrew/bin",
];

/// The user's `extra` folders, then `path`, then the usual folders of this system.
pub fn search_path(extra: &[PathBuf], path: Option<&OsStr>) -> Option<OsString> {
    let usual = if cfg!(unix) {
        usual_folders(std::env::home_dir().as_deref(), Path::new("/etc"))
    } else {
        windows_folders(
            std::env::home_dir().as_deref(),
            std::env::var_os("LOCALAPPDATA").as_deref(),
        )
    };
    joined(extra, path, usual)
}

/// `extra`, `path` and `usual` as one `PATH`, each folder once.
pub fn joined(extra: &[PathBuf], path: Option<&OsStr>, usual: Vec<PathBuf>) -> Option<OsString> {
    if extra.is_empty() && usual.is_empty() {
        return path.map(OsStr::to_owned);
    }
    let mut folders: Vec<PathBuf> = Vec::new();
    let all = extra
        .iter()
        .cloned()
        .chain(path.into_iter().flat_map(std::env::split_paths))
        .chain(usual);
    for folder in all {
        if !folder.as_os_str().is_empty() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    // Fails only for a folder whose name holds the separator.
    std::env::join_paths(folders)
        .ok()
        .or_else(|| path.map(OsStr::to_owned))
}

/// The folders that exist, of: the system's lists in `etc` (what `path_helper` reads on a Mac),
/// Homebrew, and the user's own programs.
fn usual_folders(home: Option<&Path>, etc: &Path) -> Vec<PathBuf> {
    let mut lists = vec![etc.join("paths")];
    if let Ok(entries) = std::fs::read_dir(etc.join("paths.d")) {
        let mut more: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        more.sort();
        lists.append(&mut more);
    }
    let mut folders: Vec<PathBuf> = lists
        .iter()
        .filter_map(|list| std::fs::read_to_string(list).ok())
        .flat_map(|text| {
            text.lines()
                .map(|line| PathBuf::from(line.trim()))
                .collect::<Vec<_>>()
        })
        .filter(|folder| folder.is_absolute())
        .collect();
    folders.extend(SHARED_FOLDERS.iter().map(PathBuf::from));
    if let Some(home) = home {
        folders.extend(HOME_FOLDERS.iter().map(|folder| home.join(folder)));
        folders.extend(newest_nvm(home));
    }
    folders.retain(|folder| folder.is_dir());
    folders
}

/// Windows programs get the user's `PATH`, which most installers extend. OpenCode's script does
/// not, and Oh My Pi's does only for programs started later.
fn windows_folders(home: Option<&Path>, local_app_data: Option<&OsStr>) -> Vec<PathBuf> {
    local_app_data
        .map(|dir| Path::new(dir).join("omp"))
        .into_iter()
        .chain(home.map(|home| home.join(".opencode").join("bin")))
        .filter(|folder| folder.is_dir())
        .collect()
}

/// Programs of the newest Node.js that nvm installed. nvm itself lives only in the shell.
fn newest_nvm(home: &Path) -> Option<PathBuf> {
    std::fs::read_dir(home.join(".nvm/versions/node"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version: Vec<u32> = name
                .to_str()?
                .strip_prefix('v')?
                .split('.')
                .map(|part| part.parse().ok())
                .collect::<Option<_>>()?;
            Some((version, entry.path().join("bin")))
        })
        .max()
        .map(|(_, bin)| bin)
}

/// Hands `path` to a program that Zinc starts, unless it is what the program gets anyway. An
/// add-on finds `node` through it.
pub fn add_path(env: &mut BTreeMap<String, String>, path: Option<&OsStr>) {
    if std::env::var_os("PATH").as_deref() != path
        && let Some(path) = path.and_then(OsStr::to_str)
    {
        env.insert("PATH".to_owned(), path.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-path-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp folder");
            Self(dir)
        }

        fn with(&self, folder: &str) -> PathBuf {
            let dir = self.0.join(folder);
            std::fs::create_dir_all(&dir).expect("folder");
            dir
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_the_folders_a_mac_app_does_not_get() {
        let root = Folder::new("usual");
        let home = root.with("home");
        let local = root.with("home/.local/bin");
        let listed = root.with("listed");
        let added = root.with("added");
        root.with("home/.nvm/versions/node/v9.11.2/bin");
        root.with("home/.nvm/versions/node/system/bin");
        let node = root.with("home/.nvm/versions/node/v22.3.0/bin");
        let etc = root.with("etc");
        root.with("etc/paths.d");
        let gone = root.0.join("gone");
        std::fs::write(
            etc.join("paths"),
            format!("{}\n\nrelative\n{}\n", listed.display(), gone.display()),
        )
        .expect("paths");
        std::fs::write(etc.join("paths.d/brew"), added.display().to_string()).expect("paths.d");

        let found = usual_folders(Some(&home), &etc);
        for folder in [&listed, &added, &local, &node] {
            assert!(found.contains(folder), "{folder:?} in {found:?}");
        }
        assert!(found.iter().all(|f| f.is_dir() && f.is_absolute()));
        assert!(!found.iter().any(|f| f.to_string_lossy().contains("v9.11")));
    }

    #[test]
    fn finds_where_opencode_and_oh_my_pi_install_themselves() {
        let root = Folder::new("installers");
        let home = root.with("home");
        let opencode = root.with("home/.opencode/bin");
        let local = root.with("local");
        let omp = root.with("local/omp");
        let etc = root.with("etc");
        assert!(usual_folders(Some(&home), &etc).contains(&opencode));
        assert_eq!(
            windows_folders(Some(&home), Some(local.as_os_str())),
            [omp, opencode]
        );
        assert!(windows_folders(None, None).is_empty());
    }

    #[test]
    fn the_users_folders_come_first_and_each_folder_once() {
        let [mine, given, usual] = ["mine", "given", "usual"].map(PathBuf::from);
        let path = std::env::join_paths([&given, &mine]).expect("path");
        let all = joined(
            std::slice::from_ref(&mine),
            Some(&path),
            vec![given.clone(), usual.clone()],
        )
        .expect("joined");
        let all: Vec<_> = std::env::split_paths(&all).collect();
        assert_eq!(all, [mine, given, usual]);
        assert_eq!(joined(&[], Some(&path), Vec::new()), Some(path));
        assert_eq!(joined(&[], None, Vec::new()), None);
    }

    #[test]
    fn a_program_gets_the_path_only_when_it_differs() {
        let mut env = BTreeMap::new();
        add_path(&mut env, std::env::var_os("PATH").as_deref());
        assert!(env.is_empty());
        add_path(&mut env, Some(OsStr::new("elsewhere")));
        assert_eq!(env["PATH"], "elsewhere");
    }
}
