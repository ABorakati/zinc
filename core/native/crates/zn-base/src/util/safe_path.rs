//! Shared output path safety rules for files written on behalf of external or AI callers.
//!
//! Pure-Rust and `wasm32-unknown-unknown` compatible for the string rules; parent
//! symlink/junction resolution is gated to non-wasm32 targets.

/// System, program, and OS-managed directory prefixes that output files must never enter.
pub const PROTECTED_OUTPUT_DIRS: &[&str] = &[
    "c:/windows",
    "c:/program files",
    "c:/program files (x86)",
    "c:/programdata",
    "c:/system volume information",
    "/etc",
    "/bin",
    "/sbin",
    "/usr",
    "/boot",
    "/lib",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "/system",
    "/library",
    "/private/etc",
];

/// Sensitive startup and credential directory fragments that output files must never enter.
pub const PROTECTED_OUTPUT_FRAGMENTS: &[&str] = &[
    "/start menu/",
    "/startup/",
    "/appdata/roaming/microsoft/",
    "/.ssh/",
    "/.gnupg/",
    "/.config/autostart/",
];

fn is_win_abs(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/')
}

/// Strip Windows verbatim prefix (`\\?\`) for rule comparisons.
/// Returns `None` for verbatim UNC paths (`\\?\UNC\...`), which are network paths.
pub fn strip_windows_verbatim(path: &str) -> Option<&str> {
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let upper = rest.get(..4).map(|p| p.to_ascii_uppercase());
        if upper.as_deref() == Some("UNC\\") {
            return None;
        }
        return Some(rest);
    }
    Some(path)
}

/// Return true if `path` is inside (or equal to) `dir`, respecting separator boundaries.
pub fn is_path_inside(path: &str, dir: &str) -> bool {
    let norm_p = strip_windows_verbatim(path)
        .unwrap_or(path)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let norm_d = strip_windows_verbatim(dir)
        .unwrap_or(dir)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if norm_d.is_empty() {
        return false;
    }
    norm_p == norm_d
        || norm_p
            .strip_prefix(&norm_d)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Validate output file path rules shared by BBT export and MCP `pdf_edit` (extension checks stay
/// with each caller). Checks:
/// - non-empty and absolute (Windows or Unix)
/// - no network/device prefixes (`\\`, `//`)
/// - no ASCII control characters or `:` outside a leading Windows drive prefix
/// - no `..` path segments
/// - not inside system, startup, or credential directories
pub fn check_output_path_rules(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("path is required".to_owned());
    }
    if !(is_win_abs(path) || path.starts_with('/')) {
        return Err("path must be an absolute file path".to_owned());
    }
    if path.starts_with("\\\\") || path.starts_with("//") {
        return Err("network and device paths are not allowed".to_owned());
    }
    if path.chars().any(|c| (c as u32) <= 0x1f || c == '\x7f') {
        return Err("invalid output path (control character)".to_owned());
    }
    let has_bad_colon = {
        let mut chars = path.chars();
        match (chars.next(), chars.next()) {
            (Some(d), Some(':')) if d.is_ascii_alphabetic() => chars.any(|c| c == ':'),
            _ => path.contains(':'),
        }
    };
    if has_bad_colon {
        return Err("invalid output path (unexpected ':')".to_owned());
    }
    if path.split(['/', '\\']).any(|seg| seg == "..") {
        return Err("path must not contain \"..\" segments".to_owned());
    }
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let protected_system_dir = PROTECTED_OUTPUT_DIRS.iter().any(|dir| {
        normalized.as_str() == *dir
            || normalized
                .strip_prefix(*dir)
                .is_some_and(|rest| rest.starts_with('/'))
    });
    let normalized_with_separator = format!("{normalized}/");
    let protected_sensitive_fragment = PROTECTED_OUTPUT_FRAGMENTS
        .iter()
        .any(|fragment| normalized_with_separator.contains(fragment));
    if protected_system_dir || protected_sensitive_fragment {
        return Err("cannot write into system, startup, or credential folders".to_owned());
    }
    Ok(())
}

/// Canonicalize `parent` (following symlinks and Windows junctions) and return the stripped
/// path string suitable for [`check_output_path_rules`] and [`is_path_inside`].
#[cfg(not(target_arch = "wasm32"))]
pub fn canonicalize_parent_dir(parent: &std::path::Path) -> Result<(std::path::PathBuf, String), String> {
    if !parent.is_dir() {
        return Err(format!(
            "output directory does not exist: {}",
            parent.display()
        ));
    }
    let canon = std::fs::canonicalize(parent).map_err(|e| {
        format!(
            "cannot resolve output directory {}: {e}",
            parent.display()
        )
    })?;
    let raw = canon.to_string_lossy();
    let stripped = strip_windows_verbatim(&raw)
        .ok_or_else(|| "network paths are not allowed".to_owned())?
        .to_owned();
    Ok((std::path::PathBuf::from(&stripped), stripped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_paths_and_allows_ordinary_ones() {
        for bad in [
            "",
            "relative.pdf",
            "../escape.pdf",
            "/tmp/../etc/out.pdf",
            r"C:\a\..\b\out.pdf",
            r"\\server\share\out.pdf",
            r"\\.\COM1.pdf",
            "//server/share/out.pdf",
            r"C:\tmp\out.pdf:stream.pdf",
            "/tmp/out:stream.pdf",
            "/tmp/bad\x01.pdf",
            "/tmp/bad\x7f.pdf",
            r"C:\Windows\System32\out.pdf",
            r"C:\Program Files\Zinc\out.pdf",
            r"C:\Users\Ada\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\out.pdf",
            "/etc/out.pdf",
            "/usr/share/out.pdf",
            "/home/me/.ssh/out.pdf",
            "/home/me/.gnupg/out.pdf",
            "/home/me/.config/autostart/out.pdf",
        ] {
            assert!(check_output_path_rules(bad).is_err(), "expected error for {bad:?}");
        }
        for ok in [
            "/tmp/out.pdf",
            "/etcetera/out.pdf",
            "/home/ada/Desktop/paper.pdf",
            "/home/ada/Documents/paper.pdf",
            r"C:\Users\Ada\Desktop\paper.pdf",
            r"C:\Users\Ada\Documents\paper.pdf",
        ] {
            assert!(check_output_path_rules(ok).is_ok(), "expected ok for {ok:?}");
        }
    }

    #[test]
    fn is_path_inside_respects_boundaries() {
        assert!(is_path_inside(r"C:\Lib\sub\out.pdf", r"C:\Lib"));
        assert!(is_path_inside(r"\\?\C:\Lib\out.pdf", r"C:\Lib"));
        assert!(!is_path_inside(r"C:\Lib2\out.pdf", r"C:\Lib"));
        assert!(!is_path_inside("/tmp/library2/out.pdf", "/tmp/library"));
        assert!(is_path_inside("/tmp/library/storage/ABCD/a.pdf", "/tmp/library"));
    }
}
