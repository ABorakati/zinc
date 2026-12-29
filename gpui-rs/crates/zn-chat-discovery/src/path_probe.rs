use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

#[cfg(windows)]
const DEFAULT_PATHEXT: &[&str] = &[".com", ".exe", ".bat", ".cmd"];

#[cfg(windows)]
const ALLOWED_WINDOWS_EXTS: &[&str] = &[".com", ".exe", ".bat", ".cmd"];

/// Find the first executable matching `name` on `path` without executing it
/// or inspecting user profiles.
///
/// Rejects empty `PATH` segments (never resolves relative to the current
/// working directory) and rejects names containing path separators or `..`.
pub fn find_executable(
    name: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    if !is_safe_bare_name(name) {
        return None;
    }
    let path_var = path?;
    let dirs = std::env::split_paths(path_var);

    #[cfg(windows)]
    let exts = parse_windows_pathext(pathext);
    #[cfg(not(windows))]
    let _ = pathext;

    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        {
            if let Some(found) = find_in_dir_windows(&dir, name, &exts) {
                return Some(found);
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join(name);
            if is_valid_executable_file(&candidate, None) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Find the first matching executable from an ordered slice of candidate names.
pub fn find_first_executable(
    names: &[&str],
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    for name in names {
        if let Some(found) = find_executable(name, path, pathext) {
            return Some(found);
        }
    }
    None
}

/// Returns `true` when `path` points to a regular file suitable for direct
/// execution on the current platform (checking executable bits on Unix and
/// spawnable `PATHEXT` extensions on Windows).
pub fn is_valid_executable_file(path: &Path, pathext: Option<&OsStr>) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }

    #[cfg(windows)]
    {
        let _ = pathext;
        let Some(ext) = path.extension().and_then(OsStr::to_str) else {
            return false;
        };
        let dot_ext = format!(".{}", ext.to_ascii_lowercase());
        ALLOWED_WINDOWS_EXTS.contains(&dot_ext.as_str())
    }

    #[cfg(not(windows))]
    {
        let _ = pathext;
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
}

/// Returns `true` when `path` is a Windows batch/command shim (`.cmd`/`.bat`),
/// which callers should handle carefully when spawning.
pub fn is_script_shim(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat")
}

fn is_safe_bare_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') {
        return false;
    }
    if name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

#[cfg(windows)]
fn parse_windows_pathext(pathext: Option<&OsStr>) -> Vec<String> {
    let Some(raw) = pathext.and_then(OsStr::to_str) else {
        return DEFAULT_PATHEXT.iter().map(|s| (*s).to_owned()).collect();
    };
    let mut exts = Vec::new();
    for entry in raw.split(';') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = if trimmed.starts_with('.') {
            trimmed.to_ascii_lowercase()
        } else {
            format!(".{}", trimmed.to_ascii_lowercase())
        };
        if ALLOWED_WINDOWS_EXTS.contains(&normalized.as_str()) && !exts.contains(&normalized) {
            exts.push(normalized);
        }
    }
    if exts.is_empty() {
        DEFAULT_PATHEXT.iter().map(|s| (*s).to_owned()).collect()
    } else {
        exts
    }
}

#[cfg(windows)]
fn find_in_dir_windows(dir: &Path, name: &str, exts: &[String]) -> Option<PathBuf> {
    if let Some(ext) = Path::new(name).extension().and_then(OsStr::to_str) {
        let dot_ext = format!(".{}", ext.to_ascii_lowercase());
        if !ALLOWED_WINDOWS_EXTS.contains(&dot_ext.as_str()) {
            return None;
        }
        let candidate = dir.join(name);
        return is_valid_executable_file(&candidate, None).then_some(candidate);
    }

    for ext in exts {
        let candidate = dir.join(format!("{name}{ext}"));
        if is_valid_executable_file(&candidate, None) {
            return Some(candidate);
        }
    }
    None
}
