//! What the engine set-up in `zn-engine-ctl` needs from the library code: whether Zotero is on
//! this computer.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
use zn_db::files::storage::{DataDirInfo, LocateOptions, NativeFs, locate_zotero_with};

/// Whether Zotero is installed or set up for this user. It uses the same ports as the engine.
/// Checked once per process.
pub fn zotero_on_this_computer() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *FOUND.get_or_init(|| zotero_present(&zotero_places()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Where Zotero is looked for on this computer.
#[cfg(not(target_arch = "wasm32"))]
fn zotero_places() -> LocateOptions {
    let mut options = LocateOptions::default();
    // On Windows the shared code knows the install folders.
    if !cfg!(windows) {
        let home = zn_base::util::platform_dirs::home_dir(
            &zn_base::util::platform_dirs::DirInput::default(),
        );
        let mut programs = vec![
            "/Applications/Zotero.app".to_owned(),
            format!("{home}/Applications/Zotero.app"),
            "/opt/zotero/zotero".to_owned(),
            "/usr/share/applications/zotero.desktop".to_owned(),
            format!("{home}/.local/share/applications/zotero.desktop"),
            "/var/lib/flatpak/app/org.zotero.Zotero".to_owned(),
            format!("{home}/.local/share/flatpak/app/org.zotero.Zotero"),
            "/snap/zotero-snap".to_owned(),
        ];
        if let Some(path) = std::env::var_os("PATH") {
            programs.extend(
                std::env::split_paths(&path)
                    .map(|dir| dir.join("zotero").to_string_lossy().into_owned()),
            );
        }
        options.exe_candidates = Some(programs);
    }
    options
}

#[cfg(not(target_arch = "wasm32"))]
fn zotero_present(options: &LocateOptions) -> bool {
    // Only whether a library exists: opening it to count items would be slow.
    let look = |dir: &str| {
        let database = Path::new(dir).join("zotero.sqlite");
        DataDirInfo {
            dir: dir.to_owned(),
            exists: Path::new(dir).exists(),
            has_database: database.exists(),
            database_path: database.to_string_lossy().into_owned(),
            size_bytes: None,
            item_count: None,
            collection_count: None,
            attachment_count: None,
            last_modified: None,
            has_storage_folder: false,
            readable: false,
            error: None,
        }
    };
    let found = locate_zotero_with(options, false, &NativeFs, &look, &str::to_owned);
    !found.profiles.is_empty() || found.recommended.is_some() || found.installed_exe.is_some()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
