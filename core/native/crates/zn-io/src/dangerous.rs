// File types that run code when the shell opens them. Used to keep web-saved attachments from keeping such an
// extension, and to stop "open externally" from launching one without an explicit confirmation.

const EXECUTABLE_EXTENSIONS: &[&str] = &[
    // native / installers
    ".exe",
    ".com",
    ".scr",
    ".msi",
    ".msp",
    ".msix",
    ".appx",
    ".dll",
    ".sys",
    ".cpl",
    ".pif",
    ".gadget",
    // scripts and shortcuts
    ".bat",
    ".cmd",
    ".ps1",
    ".psm1",
    ".psd1",
    ".ps1xml",
    ".vbs",
    ".vbe",
    ".js",
    ".jse",
    ".wsf",
    ".wsh",
    ".ws",
    ".hta",
    ".sct",
    ".lnk",
    ".url",
    ".scf",
    ".inf",
    ".reg",
    ".rgs",
    ".msc",
    ".jar",
    ".jnlp",
    ".application",
    ".appref-ms",
    ".library-ms",
    ".search-ms",
    ".settingcontent-ms",
    // office macros
    ".docm",
    ".dotm",
    ".xlsm",
    ".xltm",
    ".xlam",
    ".pptm",
    ".potm",
    ".ppam",
    ".sldm",
    ".xll",
    ".wll",
    ".vba",
    // unix-style
    ".sh",
    ".bash",
    ".command",
    ".app",
    ".py",
    ".pyw",
    ".pl",
    ".rb",
    ".php",
    ".out",
    ".run",
    ".bin",
    ".elf",
    ".zsh",
    ".csh",
    ".ksh",
    ".fish",
    ".tool",
    // what macOS `open` and Linux `xdg-open` launch or install
    ".desktop",
    ".appimage",
    ".flatpakref",
    ".deb",
    ".rpm",
    ".terminal",
    ".fileloc",
    ".inetloc",
    ".webloc",
    ".workflow",
    ".action",
    ".scpt",
    ".scptd",
    ".applescript",
    ".pkg",
    ".mpkg",
    ".dmg",
    ".prefpane",
    ".mobileconfig",
    // other launchers
    ".chm",
    ".iso",
    ".img",
    ".vhd",
    ".vhdx",
    ".appxbundle",
    ".msixbundle",
    ".diagcab",
    ".theme",
    ".themepack",
];

/// The lower-cased extension of a file name as Windows sees it (trailing dots and spaces are ignored).
pub fn file_extension(name: &str) -> String {
    let trimmed = name.trim_end_matches(['.', ' ']);
    let no_trail_sep = trimmed.trim_end_matches(['/', '\\']);
    let base = match no_trail_sep.rfind(['/', '\\']) {
        Some(idx) => &no_trail_sep[idx + 1..],
        None => no_trail_sep,
    };
    if base.is_empty() || base == "." || base == ".." {
        return String::new();
    }
    match base.rfind('.') {
        Some(dot) if dot > 0 => base[dot..].to_lowercase(),
        _ => String::new(),
    }
}

/// True when opening this file name through the shell could run code.
pub fn is_executable_name(name: &str) -> bool {
    let ext = file_extension(name);
    !ext.is_empty() && EXECUTABLE_EXTENSIONS.contains(&ext.as_str())
}

/// Pure, platform-agnostic check for whether handing `path` to the system's opener could run code.
/// Pass `mode = Some(st_mode)` when available, or `None` when stat failed (defaults to `true` to ask first).
pub fn opens_as_program_with_mode(path: &str, platform: &str, mode: Option<u32>) -> bool {
    if is_executable_name(path) {
        return true;
    }
    let ext = file_extension(path);
    let is_version_ext = ext.starts_with('.') && ext.len() > 1 && ext[1..].bytes().all(|b| b.is_ascii_digit());
    if platform == "win32" || (!ext.is_empty() && !is_version_ext) {
        return false;
    }
    match mode {
        Some(m) => (m & 0o170000) != 0o040000 && (m & 0o111) != 0,
        None => true,
    }
}

/// Callback-based version of `opensAsProgram` matching `core/src/io/dangerous.ts`.
pub fn opens_as_program_with<F, E>(path: &str, platform: &str, mode_of: F) -> bool
where
    F: FnOnce(&str) -> Result<u32, E>,
{
    if is_executable_name(path) {
        return true;
    }
    let ext = file_extension(path);
    let is_version_ext = ext.starts_with('.') && ext.len() > 1 && ext[1..].bytes().all(|b| b.is_ascii_digit());
    if platform == "win32" || (!ext.is_empty() && !is_version_ext) {
        return false;
    }
    match mode_of(path) {
        Ok(m) => (m & 0o170000) != 0o040000 && (m & 0o111) != 0,
        Err(_) => true,
    }
}

/// Native filesystem helper matching `opensAsProgram(path, platform)` in `core/src/io/dangerous.ts`.
#[cfg(not(target_arch = "wasm32"))]
pub fn opens_as_program(path: &str, platform: Option<&str>) -> bool {
    let default_platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let plat = platform.unwrap_or(default_platform);
    opens_as_program_with(path, plat, |p| {
        let meta = std::fs::metadata(p)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok::<u32, std::io::Error>(meta.mode())
        }
        #[cfg(not(unix))]
        {
            Ok::<u32, std::io::Error>(if meta.is_dir() { 0o040755 } else { 0o100644 })
        }
    })
}

/// Append ".txt" to an executable / script file name so a saved web download can never launch; other names are unchanged.
pub fn neutralise_executable_name(name: &str) -> String {
    if is_executable_name(name) {
        format!("{}.txt", name.trim_end_matches(['.', ' ']))
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_and_linux_openers_and_safe_names() {
        let exec_names = [
            "x.desktop",
            "x.terminal",
            "x.fileloc",
            "x.inetloc",
            "x.webloc",
            "x.workflow",
            "x.action",
            "x.scpt",
            "x.scptd",
            "x.applescript",
            "x.pkg",
            "x.mpkg",
            "x.dmg",
            "x.tool",
            "x.zsh",
            "x.csh",
            "x.ksh",
            "x.fish",
            "x.AppImage",
            "x.prefPane",
            "x.mobileconfig",
            "x.flatpakref",
            "x.deb",
            "x.rpm",
        ];
        for name in exec_names {
            assert!(is_executable_name(name), "expected executable: {name}");
        }
        for name in ["paper.pdf", "notes.txt", "data.csv", "page.html", "README"] {
            assert!(!is_executable_name(name), "expected non-executable: {name}");
        }
    }

    #[test]
    fn folder_does_not_ask_and_version_is_not_extension() {
        assert!(!opens_as_program_with_mode("/tmp/Papers", "darwin", Some(0o40755)));
        assert!(opens_as_program_with_mode("/tmp/Papers.app", "darwin", Some(0o40755)));
        assert!(opens_as_program_with_mode("/tmp/tool-1.2", "linux", Some(0o100755)));
    }

    #[test]
    fn extensionless_executable_bit_and_win32() {
        assert!(opens_as_program_with_mode("/tmp/tool", "linux", Some(0o755)));
        assert!(!opens_as_program_with_mode("/tmp/tool", "darwin", Some(0o644)));
        assert!(!opens_as_program_with_mode("/tmp/paper.pdf", "darwin", Some(0o755)));
        assert!(!opens_as_program_with_mode("/tmp/tool", "win32", Some(0o755)));
        assert!(opens_as_program_with_mode("/tmp/x.desktop", "win32", None));
        assert!(opens_as_program_with::<_, ()>("/tmp/missing", "linux", |_| Err(())));
    }

    #[test]
    fn trailing_dots_and_spaces_and_neutralise() {
        assert_eq!(file_extension("evil.exe. ."), ".exe");
        assert!(is_executable_name("evil.EXE  .."));
        assert_eq!(neutralise_executable_name("evil.exe ."), "evil.exe.txt");
        assert_eq!(neutralise_executable_name("paper.pdf"), "paper.pdf");
        assert_eq!(file_extension(".bashrc"), "");
    }
}
