//! The browser extension that ships with Zinc, unpacked in one folder that never moves.
//!
//! Chrome and Edge load an unpacked extension from its folder at every start and do not update it.
//! The copy inside the app cannot be that folder: an AppImage mounts at a new path every time, and
//! an update swaps the app's folder. So Zinc keeps its own copy (issue #52). It is made when the
//! person asks for the extension, and brought up to date when a newer Zinc starts. The extension
//! itself notices the newer files and offers to reload.

use std::path::{Path, PathBuf};

use serde_json::Value;
use zn_base::util::platform_dirs::{DirInput, local_data_dir};

use crate::integrations::sync_bundled_host_binary;

const FOLDER_NAME: &str = "zinc-browser-extension";
const MANIFEST: &str = "manifest.json";

/// `%LOCALAPPDATA%\zinc-browser-extension`, `~/Library/Application Support/zinc-browser-extension`
/// or `~/.local/share/zinc-browser-extension`.
pub fn folder() -> PathBuf {
    PathBuf::from(local_data_dir(&DirInput::default())).join(FOLDER_NAME)
}

/// The extension inside this copy of Zinc: `connector/extension` beside the program. Development
/// and fast portable builds have none.
fn shipped() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("connector").join("extension");
    dir.join(MANIFEST).is_file().then_some(dir)
}

/// Makes sure the folder holds this version of the extension and returns it. `None` when this copy
/// of Zinc ships no extension.
pub fn prepare() -> Result<Option<PathBuf>, String> {
    let Some(shipped) = shipped() else {
        return Ok(None);
    };
    let folder = folder();
    update(&shipped, &folder)?;
    Ok(Some(folder))
}

/// Brings the folder up to date if the person has one. Runs in the background at every start;
/// reads two small files when there is nothing to do.
pub fn refresh_on_startup() {
    let folder = folder();
    if !folder.join(MANIFEST).is_file() {
        return;
    }
    let Some(shipped) = shipped() else {
        return;
    };
    match update(&shipped, &folder) {
        Ok(true) => log::info!("browser extension updated in {}", folder.display()),
        Ok(false) => {}
        Err(e) => log::warn!("browser extension not updated: {e}"),
    }
}

/// Copies `shipped` over `folder` and removes files it no longer has. Returns `false` when the
/// folder is current, or belongs to a newer Zinc.
///
/// The manifest goes last: until then the browser sees no new version, and an update that was cut
/// off starts again next time.
fn update(shipped: &Path, folder: &Path) -> Result<bool, String> {
    let new = std::fs::read(shipped.join(MANIFEST)).map_err(|e| describe(shipped, &e))?;
    if let Ok(old) = std::fs::read(folder.join(MANIFEST))
        && (old == new || version(&old) > version(&new))
    {
        return Ok(false);
    }
    let mut files = Vec::new();
    list_files(shipped, Path::new(""), &mut files).map_err(|e| describe(shipped, &e))?;
    files.sort_by_key(|file| file == Path::new(MANIFEST));
    for file in &files {
        sync_bundled_host_binary(&shipped.join(file), &folder.join(file))?;
    }
    let mut present = Vec::new();
    list_files(folder, Path::new(""), &mut present).map_err(|e| describe(folder, &e))?;
    for file in present.iter().filter(|file| !files.contains(file)) {
        let path = folder.join(file);
        if let Err(e) = std::fs::remove_file(&path) {
            log::info!("could not remove old extension file {}: {e}", path.display());
        }
    }
    Ok(true)
}

fn describe(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// `major.minor.patch` of a manifest. The fourth number only counts betas (`0.9.4-beta.1` is
/// `0.9.4.1`), and `0.9.4` must be able to follow them.
fn version(manifest: &[u8]) -> [u32; 3] {
    let mut out = [0; 3];
    if let Ok(manifest) = serde_json::from_slice::<Value>(manifest)
        && let Some(text) = manifest["version"].as_str()
    {
        for (slot, part) in out.iter_mut().zip(text.split('.')) {
            *slot = part.parse().unwrap_or(0);
        }
    }
    out
}

/// All files below `root`, as paths relative to it.
fn list_files(root: &Path, below: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(below))? {
        let entry = entry?;
        let path = below.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            list_files(root, &path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dirs {
        root: PathBuf,
        shipped: PathBuf,
        folder: PathBuf,
    }

    impl Dirs {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("zn-ext-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            Self {
                shipped: root.join("app"),
                folder: root.join("fixed"),
                root,
            }
        }

        fn ship(&self, version: &str, files: &[(&str, &str)]) {
            let _ = std::fs::remove_dir_all(&self.shipped);
            let manifest = format!(r#"{{"version":"{version}"}}"#);
            for (name, text) in files.iter().chain(&[(MANIFEST, manifest.as_str())]) {
                let path = self.shipped.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
        }

        fn update(&self) -> Result<bool, String> {
            update(&self.shipped, &self.folder)
        }

        fn text(&self, name: &str) -> Option<String> {
            std::fs::read_to_string(self.folder.join(name)).ok()
        }

        fn version(&self) -> [u32; 3] {
            version(&std::fs::read(self.folder.join(MANIFEST)).unwrap())
        }
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_newer_zinc_replaces_changed_files_and_removes_old_ones() {
        let d = Dirs::new("replace");
        d.ship("0.9.4", &[("bg.js", "one"), ("library/old.wasm", "x")]);
        assert_eq!(d.update(), Ok(true));
        assert_eq!(d.text("library/old.wasm").as_deref(), Some("x"));
        assert_eq!(d.update(), Ok(false), "nothing to do the second time");

        d.ship("0.9.5", &[("bg.js", "two"), ("library/new.wasm", "y")]);
        assert_eq!(d.update(), Ok(true));
        assert_eq!(d.text("bg.js").as_deref(), Some("two"));
        assert_eq!(d.text("library/new.wasm").as_deref(), Some("y"));
        assert_eq!(d.text("library/old.wasm"), None);
        assert_eq!(d.version(), [0, 9, 5]);
    }

    #[test]
    fn an_older_zinc_leaves_a_newer_folder_alone() {
        let d = Dirs::new("older");
        d.ship("0.10.0", &[("bg.js", "new")]);
        d.update().unwrap();
        d.ship("0.9.9", &[("bg.js", "old")]);
        assert_eq!(d.update(), Ok(false));
        assert_eq!(d.text("bg.js").as_deref(), Some("new"));
    }

    #[test]
    fn the_final_version_follows_its_beta() {
        let d = Dirs::new("beta");
        d.ship("0.9.4.2", &[("bg.js", "beta")]);
        d.update().unwrap();
        d.ship("0.9.4", &[("bg.js", "final")]);
        assert_eq!(d.update(), Ok(true));
        assert_eq!(d.text("bg.js").as_deref(), Some("final"));
    }

    /// The browser must not see a new version before all of its files are there.
    #[test]
    fn an_update_that_fails_halfway_keeps_the_old_manifest_and_is_repeated() {
        let d = Dirs::new("halfway");
        d.ship("0.9.4", &[("a.js", "one")]);
        d.update().unwrap();
        d.ship("0.9.5", &[("a.js", "two"), ("lib/b.js", "two")]);
        // A file where the new version needs a folder.
        std::fs::write(d.folder.join("lib"), "in the way").unwrap();
        assert!(d.update().is_err());
        assert_eq!(d.version(), [0, 9, 4]);

        std::fs::remove_file(d.folder.join("lib")).unwrap();
        assert_eq!(d.update(), Ok(true));
        assert_eq!(d.version(), [0, 9, 5]);
        assert_eq!(d.text("lib/b.js").as_deref(), Some("two"));
    }
}
