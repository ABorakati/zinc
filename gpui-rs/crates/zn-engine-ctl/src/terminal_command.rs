//! The `zinc` command (`zn-cli`) in a terminal: an option, like the MCP server it uses.
//!
//! - **Windows**: the `bin` folder of this Zinc on the user's `PATH`. Uninstalling Zinc takes it off.
//! - **macOS and Linux**: a link in a folder of the usual `PATH`. Homebrew makes one itself.
//!
//! A `PATH` that cannot be read exactly is never written, and another program's `zinc` is never
//! replaced.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

/// How this copy of Zinc provides the `zinc` command.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundledCommand {
    /// A `zinc` executable that can be invoked directly by its full path.
    Direct(PathBuf),
    /// A Linux AppImage whose `AppRun` dispatches to `zinc` when `argv[0]` is named `zinc`.
    AppImage(PathBuf),
}

/// Locates the bundled `zinc` command for this copy of Zinc, or `None` for a build from source
/// or an unstable launch location (such as macOS App Translocation or a mounted disk image).
#[cfg(windows)]
pub fn bundled_command() -> Option<BundledCommand> {
    bin_folder().map(|bin| BundledCommand::Direct(bin.join("zinc.exe")))
}

/// Locates the bundled `zinc` command for this copy of Zinc, or `None` for a build from source
/// or an unstable launch location (such as macOS App Translocation or a mounted disk image).
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub fn bundled_command() -> Option<BundledCommand> {
    link::bundled_command()
}

/// Whether `zinc` works in a terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalCommand {
    /// This copy of Zinc has none: a build from source, or the browser edition.
    #[default]
    Unavailable,
    Off,
    On,
}

#[cfg(windows)]
pub use user_path::remove_from_user_path;

/// The folder to put on the `PATH`: `bin` beside the program.
#[cfg(windows)]
fn bin_folder() -> Option<PathBuf> {
    let bin = std::env::current_exe().ok()?.with_file_name("bin");
    bin.join("zinc.exe").is_file().then_some(bin)
}

#[cfg(windows)]
pub fn status() -> TerminalCommand {
    match bin_folder().map(|bin| user_path::is_on_user_path(&bin)) {
        None => TerminalCommand::Unavailable,
        Some(Ok(true)) => TerminalCommand::On,
        Some(_) => TerminalCommand::Off,
    }
}

/// Adds the command, or takes it away.
#[cfg(windows)]
pub fn set(on: bool) -> Result<(), String> {
    let bin = bin_folder().ok_or("This copy of Zinc has no zinc command.")?;
    let done = if on {
        user_path::add_to_user_path(&bin)
    } else {
        user_path::remove_from_user_path(&bin)
    };
    done.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(windows)]
mod user_path {
    use std::io;
    use std::path::Path;

    /// Explorer drops the whole user part when the system and the user `PATH` together are too
    /// long: 3,640 characters worked and 4,258 did not. Stay well below that.
    const MAX_PATH_CHARS: usize = 4_000;

    const USER_KEY: &str = "Environment";
    const SYSTEM_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

    /// Put `dir` at the end of the user's `PATH`. `Ok(false)`: it is there already.
    pub fn add_to_user_path(dir: &Path) -> io::Result<bool> {
        let system = registry::read(registry::LOCAL_MACHINE, SYSTEM_KEY)?;
        let system = system.map(|(text, _)| text).unwrap_or_default();
        let changed = edit(USER_KEY, |path| {
            let Some(new) = adding(path, &dir.to_string_lossy()) else {
                return Ok(None);
            };
            let chars = |text: &str| {
                let plain = text.encode_utf16().count();
                plain.max(registry::expand(text).encode_utf16().count())
            };
            let total = chars(&system) + 1 + chars(&new);
            if total > MAX_PATH_CHARS {
                return Err(io::Error::other(format!(
                    "Your PATH would be {total} characters long, and Windows may then ignore all of it. Remove entries you no longer need first."
                )));
            }
            Ok(Some(new))
        })?;
        if changed {
            registry::tell_other_programs();
        }
        Ok(changed)
    }

    pub fn is_on_user_path(dir: &Path) -> io::Result<bool> {
        let path = registry::read(registry::CURRENT_USER, USER_KEY)?;
        Ok(path.is_some_and(|(path, _)| adding(&path, &dir.to_string_lossy()).is_none()))
    }

    /// Take `dir` off the user's `PATH`. `Ok(false)`: it was not there.
    pub fn remove_from_user_path(dir: &Path) -> io::Result<bool> {
        let changed = edit(USER_KEY, |path| Ok(removing(path, &dir.to_string_lossy())))?;
        if changed {
            registry::tell_other_programs();
        }
        Ok(changed)
    }

    fn edit(
        key: &str,
        change: impl FnOnce(&str) -> io::Result<Option<String>>,
    ) -> io::Result<bool> {
        let (path, kind) = registry::read(registry::CURRENT_USER, key)?
            .unwrap_or((String::new(), registry::REG_EXPAND_SZ));
        let Some(new) = change(&path)? else {
            return Ok(false);
        };
        registry::write(key, &new, kind)?;
        Ok(true)
    }

    fn is_folder(entry: &str, dir: &str) -> bool {
        let clean = |text: &str| {
            let text = registry::expand(text).replace('/', "\\");
            let text = text.trim().trim_matches('"').trim_end_matches('\\');
            text.to_lowercase()
        };
        clean(entry) == clean(dir)
    }

    fn adding(path: &str, dir: &str) -> Option<String> {
        if path.split(';').any(|entry| is_folder(entry, dir)) {
            return None;
        }
        let separator = if path.is_empty() || path.ends_with(';') {
            ""
        } else {
            ";"
        };
        Some(format!("{path}{separator}{dir}"))
    }

    fn removing(path: &str, dir: &str) -> Option<String> {
        let kept: Vec<&str> = path.split(';').filter(|e| !is_folder(e, dir)).collect();
        (kept.len() < path.split(';').count()).then(|| kept.join(";"))
    }

    /// The `Path` value of an environment key, exactly as it is stored.
    mod registry {
        use std::io;
        use std::ptr::{null, null_mut};
        use std::time::Duration;

        pub const CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
        pub const LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
        const REG_SZ: u32 = 1;
        pub const REG_EXPAND_SZ: u32 = 2;

        const KEY_QUERY_VALUE: u32 = 0x0001;
        const KEY_SET_VALUE: u32 = 0x0002;
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_MORE_DATA: i32 = 234;

        const HWND_BROADCAST: isize = 0xffff;
        const WM_SETTINGCHANGE: u32 = 0x001a;
        const SMTO_ABORTIFHUNG: u32 = 0x0002;

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn RegOpenKeyExW(
                key: isize,
                sub_key: *const u16,
                options: u32,
                access: u32,
                result: *mut isize,
            ) -> i32;
            fn RegQueryValueExW(
                key: isize,
                name: *const u16,
                reserved: *mut u32,
                kind: *mut u32,
                data: *mut u8,
                bytes: *mut u32,
            ) -> i32;
            fn RegSetValueExW(
                key: isize,
                name: *const u16,
                reserved: u32,
                kind: u32,
                data: *const u8,
                bytes: u32,
            ) -> i32;
            fn RegCloseKey(key: isize) -> i32;
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ExpandEnvironmentStringsW(source: *const u16, out: *mut u16, chars: u32) -> u32;
        }

        #[link(name = "user32")]
        unsafe extern "system" {
            fn SendMessageTimeoutW(
                window: isize,
                message: u32,
                wparam: usize,
                lparam: isize,
                flags: u32,
                timeout_ms: u32,
                result: *mut usize,
            ) -> isize;
        }

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }

        fn check(status: i32) -> io::Result<()> {
            match status {
                0 => Ok(()),
                code => Err(io::Error::from_raw_os_error(code)),
            }
        }

        struct Key(isize);

        impl Key {
            fn open(root: isize, name: &str, access: u32) -> io::Result<Self> {
                let mut key = 0;
                // SAFETY: the name is zero-terminated and `key` outlives the call.
                check(unsafe { RegOpenKeyExW(root, wide(name).as_ptr(), 0, access, &mut key) })?;
                Ok(Self(key))
            }
        }

        impl Drop for Key {
            fn drop(&mut self) {
                // SAFETY: the key was opened by `Key::open` and is closed once.
                unsafe { RegCloseKey(self.0) };
            }
        }

        /// The text and its registry type; `None` when there is no `Path` value.
        pub fn read(root: isize, key: &str) -> io::Result<Option<(String, u32)>> {
            let key = Key::open(root, key, KEY_QUERY_VALUE)?;
            let name = wide("Path");
            let mut data = vec![0_u16; 4096];
            loop {
                let mut kind = 0;
                let mut bytes = u32::try_from(data.len() * 2).map_err(io::Error::other)?;
                // SAFETY: `bytes` is the size of `data`, and every pointer outlives the call.
                let status = unsafe {
                    RegQueryValueExW(
                        key.0,
                        name.as_ptr(),
                        null_mut(),
                        &mut kind,
                        data.as_mut_ptr().cast(),
                        &mut bytes,
                    )
                };
                match status {
                    ERROR_FILE_NOT_FOUND => return Ok(None),
                    ERROR_MORE_DATA => data.resize(data.len() * 2, 0),
                    status => {
                        check(status)?;
                        if kind != REG_SZ && kind != REG_EXPAND_SZ {
                            return Err(io::Error::other(format!("PATH has the type {kind}")));
                        }
                        let text = &data[..bytes as usize / 2];
                        let end = text.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
                        let text = String::from_utf16(&text[..end]).map_err(io::Error::other)?;
                        return Ok(Some((text, kind)));
                    }
                }
            }
        }

        pub fn write(key: &str, text: &str, kind: u32) -> io::Result<()> {
            let key = Key::open(CURRENT_USER, key, KEY_SET_VALUE)?;
            let data = wide(text);
            let bytes = u32::try_from(data.len() * 2).map_err(io::Error::other)?;
            // SAFETY: `bytes` is the size of `data`, and every pointer outlives the call.
            check(unsafe {
                RegSetValueExW(
                    key.0,
                    wide("Path").as_ptr(),
                    0,
                    kind,
                    data.as_ptr().cast(),
                    bytes,
                )
            })
        }

        /// `text` with its `%VARIABLES%` filled in.
        pub fn expand(text: &str) -> String {
            if !text.contains('%') {
                return text.to_owned();
            }
            let source = wide(text);
            // SAFETY: a null buffer of size 0 asks for the size.
            let chars = unsafe { ExpandEnvironmentStringsW(source.as_ptr(), null_mut(), 0) };
            let mut out = vec![0_u16; chars as usize];
            // SAFETY: `chars` is the size of `out`, and the source is zero-terminated.
            let used =
                unsafe { ExpandEnvironmentStringsW(source.as_ptr(), out.as_mut_ptr(), chars) };
            if used == 0 || used > chars {
                return text.to_owned();
            }
            String::from_utf16_lossy(&out[..used as usize - 1])
        }

        /// Explorer then hands the new `PATH` to the programs it starts. Setup gives a hook 30
        /// seconds, so this does not wait for slow windows.
        pub fn tell_other_programs() {
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let what = wide("Environment");
                // SAFETY: the text outlives the call, which copies it for every window.
                unsafe {
                    SendMessageTimeoutW(
                        HWND_BROADCAST,
                        WM_SETTINGCHANGE,
                        0,
                        what.as_ptr() as isize,
                        SMTO_ABORTIFHUNG,
                        200,
                        null::<usize>().cast_mut(),
                    )
                };
                let _ = done.send(());
            });
            let _ = finished.recv_timeout(Duration::from_secs(5));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::Command;

        const BIN: &str = r"C:\Users\me\AppData\Local\Zinc\current\bin";

        #[test]
        fn the_folder_is_added_once_and_nothing_else_changes() {
            for path in ["", r"C:\a", r"C:\a;", r"C:\a;;%USERPROFILE%\b;C:\a"] {
                let added = adding(path, BIN).expect(path);
                assert!(added.starts_with(path) && added.ends_with(BIN), "{added}");
                assert_eq!(adding(&added, BIN), None);
                let removed = removing(&added, BIN).expect(path);
                assert_eq!(removed, path.strip_suffix(';').unwrap_or(path));
            }
            assert_eq!(
                adding(r"C:\a", BIN).as_deref(),
                Some(&*format!(r"C:\a;{BIN}"))
            );
            assert_eq!(removing(r"C:\a;C:\b", BIN), None);
        }

        #[test]
        fn other_spellings_of_the_folder_are_recognised() {
            let home = std::env::var("USERPROFILE").unwrap();
            let dir = format!(r"{home}\Zinc\bin");
            for entry in [
                r"%USERPROFILE%\Zinc\bin".to_owned(),
                format!(r"{}\", dir.to_uppercase()),
                format!("\"{dir}\""),
                dir.replace('\\', "/"),
            ] {
                let path = format!(r"C:\a;{entry};C:\b");
                assert_eq!(adding(&path, &dir), None, "{entry}");
                assert_eq!(
                    removing(&path, &dir).as_deref(),
                    Some(r"C:\a;C:\b"),
                    "{entry}"
                );
            }
        }

        /// A throwaway registry key: the real `PATH` is never touched.
        struct TestKey(String);

        impl TestKey {
            fn new(name: &str) -> Self {
                let key = format!(r"Software\zinc-tests-{name}-{}", std::process::id());
                let this = Self(key);
                this.reg("add", &["/f"]);
                this
            }

            fn reg(&self, verb: &str, args: &[&str]) {
                let status = Command::new("reg.exe")
                    .args([verb, &format!(r"HKCU\{}", self.0)])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(status.status.success(), "{status:?}");
            }

            fn set(&self, kind: &str, value: &str) {
                self.reg("add", &["/v", "Path", "/t", kind, "/d", value, "/f"]);
            }

            fn get(&self) -> Option<(String, u32)> {
                registry::read(registry::CURRENT_USER, &self.0).unwrap()
            }
        }

        impl Drop for TestKey {
            fn drop(&mut self) {
                self.reg("delete", &["/f"]);
            }
        }

        #[test]
        fn the_stored_value_keeps_its_type_and_variables() {
            let key = TestKey::new("types");
            assert_eq!(key.get(), None);
            assert!(edit(&key.0, |p| Ok(adding(p, BIN))).unwrap());
            assert_eq!(key.get(), Some((BIN.to_owned(), registry::REG_EXPAND_SZ)));

            let long = format!(r"%USERPROFILE%\é;{}", r"C:\folder;".repeat(900));
            for (name, kind) in [("REG_SZ", 1), ("REG_EXPAND_SZ", 2)] {
                key.set(name, &long);
                assert!(edit(&key.0, |p| Ok(adding(p, BIN))).unwrap());
                assert_eq!(key.get(), Some((format!("{long}{BIN}"), kind)));
                assert!(edit(&key.0, |p| Ok(removing(p, BIN))).unwrap());
                assert_eq!(key.get().unwrap().0, long.trim_end_matches(';'));
            }
        }

        #[test]
        fn a_value_that_is_no_text_is_left_alone() {
            let key = TestKey::new("binary");
            key.set("REG_BINARY", "0102");
            assert!(edit(&key.0, |p| Ok(adding(p, BIN))).is_err());
            assert!(registry::read(registry::CURRENT_USER, &key.0).is_err());
        }
    }
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use link::{refresh_on_startup, set, status};

#[cfg(all(unix, not(target_arch = "wasm32")))]
mod link {
    use std::io;
    use std::path::{Path, PathBuf};

    use zn_base::util::library_location::settings_dir;
    use zn_base::util::platform_dirs::DirInput;

    use super::TerminalCommand;

    /// Where a link may be, and what it points at.
    struct Place {
        target: PathBuf,
        folders: Vec<PathBuf>,
        /// Holds the target of the last link made here, to know it again after Zinc moved.
        record: PathBuf,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Found {
        Nothing,
        /// Zinc's link, and whether it points at this copy.
        Ours {
            current: bool,
        },
        /// Another program's command.
        Theirs,
    }

    pub fn status() -> TerminalCommand {
        Place::here().map_or(TerminalCommand::Unavailable, |place| place.status())
    }

    /// Adds the command, or takes it away.
    pub fn set(on: bool) -> Result<(), String> {
        let place = Place::here().ok_or("This copy of Zinc has no zinc command.")?;
        if on { place.add() } else { place.remove() }
    }

    /// Corrects the link of a person who has one, after Zinc moved. An AppImage gets a new name
    /// with every download.
    pub fn refresh_on_startup() {
        if let Some(place) = Place::here() {
            place.refresh();
        }
    }

    impl Place {
        fn here() -> Option<Self> {
            let (target, folders) = target_and_folders()?;
            let record = settings_dir(&DirInput::default());
            Some(Self {
                target,
                folders,
                record: Path::new(&record).join("command-link"),
            })
        }

        fn found(&self, folder: &Path) -> Found {
            let link = folder.join("zinc");
            let Ok(now) = std::fs::read_link(&link) else {
                return match std::fs::symlink_metadata(&link) {
                    Ok(_) => Found::Theirs,
                    Err(_) => Found::Nothing,
                };
            };
            if now == self.target {
                return Found::Ours { current: true };
            }
            let recorded = std::fs::read_to_string(&self.record).ok();
            if is_bundled(&now) || recorded.is_some_and(|text| Path::new(&text) == now) {
                Found::Ours { current: false }
            } else {
                Found::Theirs
            }
        }

        fn status(&self) -> TerminalCommand {
            let ours = |folder: &PathBuf| matches!(self.found(folder), Found::Ours { .. });
            if self.folders.iter().any(ours) {
                TerminalCommand::On
            } else {
                TerminalCommand::Off
            }
        }

        fn add(&self) -> Result<(), String> {
            if self.status() == TerminalCommand::On {
                self.refresh();
                return Ok(());
            }
            let mut problem = String::new();
            for folder in &self.folders {
                if self.found(folder) == Found::Theirs {
                    problem = format!("Another program called zinc is in {}.", folder.display());
                    continue;
                }
                match self.link(folder) {
                    Ok(()) => return Ok(()),
                    Err(e) => problem = format!("{}: {e}", folder.display()),
                }
            }
            #[cfg(target_os = "macos")]
            if self.found(Path::new(ADMIN_FOLDER)) == Found::Nothing {
                let target = shell_quoted(&self.target);
                return as_administrator(&format!(
                    "mkdir -p {ADMIN_FOLDER} && ln -s {target} {ADMIN_FOLDER}/zinc"
                ));
            }
            Err(problem)
        }

        fn remove(&self) -> Result<(), String> {
            for folder in &self.folders {
                if !matches!(self.found(folder), Found::Ours { .. }) {
                    continue;
                }
                let link = folder.join("zinc");
                match std::fs::remove_file(&link) {
                    Ok(()) => {}
                    #[cfg(target_os = "macos")]
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        as_administrator(&format!("rm {}", shell_quoted(&link)))?;
                    }
                    Err(e) => return Err(format!("{}: {e}", link.display())),
                }
            }
            let _ = std::fs::remove_file(&self.record);
            Ok(())
        }

        fn refresh(&self) {
            for folder in &self.folders {
                if self.found(folder) != (Found::Ours { current: false }) {
                    continue;
                }
                let link = folder.join("zinc");
                if let Err(e) = std::fs::remove_file(&link).and_then(|()| self.link(folder)) {
                    log::info!(
                        "the zinc command in {} is out of date: {e}",
                        folder.display()
                    );
                }
            }
        }

        fn link(&self, folder: &Path) -> io::Result<()> {
            // Zinc makes only its own folder, `~/.local/bin`; the others belong to the system.
            if cfg!(not(target_os = "macos")) {
                std::fs::create_dir_all(folder)?;
            }
            std::os::unix::fs::symlink(&self.target, folder.join("zinc"))?;
            if let Some(parent) = self.record.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&self.record, self.target.as_os_str().as_encoded_bytes())
        }
    }

    /// On the `PATH` of every Mac, but missing on a new one and not writable without a password.
    #[cfg(target_os = "macos")]
    const ADMIN_FOLDER: &str = "/usr/local/bin";

    /// Runs `script` after macOS has asked for an administrator's password.
    #[cfg(target_os = "macos")]
    fn as_administrator(script: &str) -> Result<(), String> {
        let script = script.replace('\\', "\\\\").replace('"', "\\\"");
        let out = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(format!(
                "do shell script \"{script}\" with administrator privileges"
            ))
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let error = String::from_utf8_lossy(&out.stderr);
        Err(if error.contains("-128") {
            "Nothing was changed, because the password was not entered.".to_owned()
        } else {
            error.trim().to_owned()
        })
    }

    #[cfg(target_os = "macos")]
    fn shell_quoted(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn bundled_command() -> Option<super::BundledCommand> {
        let target = std::env::current_exe().ok()?.with_file_name("zinc");
        // Neither a disk image nor the random folder macOS runs a downloaded app from stays.
        let text = target.to_str()?;
        if !is_bundled(&target)
            || !target.is_file()
            || text.contains("/AppTranslocation/")
            || text.starts_with("/Volumes/")
        {
            return None;
        }
        Some(super::BundledCommand::Direct(target))
    }

    #[cfg(target_os = "macos")]
    fn target_and_folders() -> Option<(PathBuf, Vec<PathBuf>)> {
        let super::BundledCommand::Direct(target) = bundled_command()? else {
            return None;
        };
        let folders = [ADMIN_FOLDER, "/opt/homebrew/bin"].map(PathBuf::from);
        Some((target, folders.into_iter().filter(|f| f.is_dir()).collect()))
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn bundled_command() -> Option<super::BundledCommand> {
        // The AppImage runs `zinc` when it is started under that name (its `AppRun`).
        if let Some(path) = std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()) {
            let path = PathBuf::from(path);
            return path.is_file().then_some(super::BundledCommand::AppImage(path));
        }
        let exe = std::env::current_exe().ok()?;
        let unpacked = exe.with_file_name("version.txt").is_file();
        if unpacked || exe.starts_with("/usr") {
            let target = exe.with_file_name("zinc");
            return target.is_file().then_some(super::BundledCommand::Direct(target));
        }
        None
    }

    #[cfg(not(target_os = "macos"))]
    fn target_and_folders() -> Option<(PathBuf, Vec<PathBuf>)> {
        // The AppImage runs `zinc` when it is started under that name (its `AppRun`).
        let target = match std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => {
                let exe = std::env::current_exe().ok()?;
                let unpacked = exe.with_file_name("version.txt").is_file();
                (unpacked && !exe.starts_with("/usr")).then(|| exe.with_file_name("zinc"))?
            }
        };
        let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
        let folder = Path::new(&home).join(".local/bin");
        target.is_file().then(|| (target, vec![folder]))
    }

    fn is_bundled(target: &Path) -> bool {
        target.ends_with("Zinc.app/Contents/MacOS/zinc")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        #[test]
        fn adds_corrects_and_removes_only_its_own_link() {
            let dir = std::env::temp_dir().join(format!("zinc-command-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let link = bin.join("zinc");
            let place = |target: &str| Place {
                target: dir.join(target),
                folders: vec![bin.clone()],
                record: dir.join("cfg/command-link"),
            };
            let (old, new) = (place("old.AppImage"), place("new.AppImage"));

            // A start alone adds nothing.
            old.refresh();
            assert_eq!((old.status(), link.exists()), (TerminalCommand::Off, false));

            old.add().unwrap();
            old.add().unwrap();
            assert_eq!(std::fs::read_link(&link).unwrap(), old.target);
            // Zinc moved, or was replaced by a newer file.
            assert_eq!(new.status(), TerminalCommand::On);
            new.refresh();
            assert_eq!(std::fs::read_link(&link).unwrap(), new.target);
            new.remove().unwrap();
            assert_eq!(new.status(), TerminalCommand::Off);
            new.refresh();
            assert!(std::fs::symlink_metadata(&link).is_err());

            // Another program's command, as a link and as a file.
            symlink("/usr/bin/scala-zinc", &link).unwrap();
            assert_eq!(new.found(&bin), Found::Theirs);
            new.refresh();
            new.remove().unwrap();
            assert_eq!(
                std::fs::read_link(&link).unwrap(),
                Path::new("/usr/bin/scala-zinc")
            );
            std::fs::remove_file(&link).unwrap();
            std::fs::write(&link, "theirs").unwrap();
            new.remove().unwrap();
            assert_eq!(new.status(), TerminalCommand::Off);
            assert_eq!(std::fs::read_to_string(&link).unwrap(), "theirs");

            // A link that an older macOS package or Homebrew made.
            std::fs::remove_file(&link).unwrap();
            symlink("/old/Zinc.app/Contents/MacOS/zinc", &link).unwrap();
            assert_eq!(new.status(), TerminalCommand::On);
            new.remove().unwrap();
            assert_eq!(new.status(), TerminalCommand::Off);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
