//! Makes the `zinc` command (`zn-cli`) work in a terminal without its full path.
//!
//! - **Windows**: the Velopack hooks put the `bin` folder of the installed Zinc on the user's
//!   `PATH`, and take it off again when Zinc is uninstalled.
//! - **macOS and Linux**: every start makes sure that a link to it is in a folder of the usual
//!   `PATH`. The macOS installer package and Homebrew make that link themselves.
//!
//! A `PATH` that cannot be read exactly is never written, and another program's `zinc` is never
//! replaced.

#[cfg(windows)]
pub use user_path::{add_to_user_path, remove_from_user_path};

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
                    "PATH would be {total} characters long, and Windows may then ignore it"
                )));
            }
            Ok(Some(new))
        })?;
        if changed {
            registry::tell_other_programs();
        }
        Ok(changed)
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

#[cfg(unix)]
pub use link::ensure_command_link;

#[cfg(unix)]
mod link {
    use std::io;
    use std::path::{Path, PathBuf};

    /// Put a link to this copy's `zinc` where a terminal finds it. Does nothing for a build from
    /// source, a test run or a `.deb`, whose files are on the `PATH` already.
    pub fn ensure_command_link() {
        if crate::linux_desktop::skipped_by_env()
            || zn_ui_theme::platform::config_dir_override().is_some()
        {
            return;
        }
        let Some((target, folders)) = target_and_folders() else {
            return;
        };
        let record = zn_ui_theme::platform::app_config_dir().join("command-link");
        for folder in folders {
            match ensure_in(&folder, &target, &record) {
                Ok(true) => return,
                Ok(false) => {}
                Err(err) => log::debug!("no zinc command in {}: {err}", folder.display()),
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn target_and_folders() -> Option<(PathBuf, Vec<PathBuf>)> {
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
        let mut folders = vec![PathBuf::from("/usr/local/bin")];
        // Homebrew refuses to install over a link that it did not make.
        if !Path::new("/opt/homebrew/Caskroom/zinc").exists() {
            folders.push(PathBuf::from("/opt/homebrew/bin"));
        }
        let links_here = |f: &str| std::fs::read_link(Path::new(f).join("zinc")).is_ok_and(|t| t == target);
        if ["/usr/local/bin", "/opt/homebrew/bin"].into_iter().any(links_here) {
            return None;
        }
        // An earlier link stays the only one.
        folders.sort_by_key(|f| !std::fs::read_link(f.join("zinc")).is_ok_and(|t| is_bundled(&t)));
        folders.retain(|folder| folder.is_dir());
        Some((target, folders))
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

    /// Whether `folder/zinc` is settled. `record` holds the target of the last link made here:
    /// a link that the person deleted is not made again, and one to a moved Zinc is corrected.
    fn ensure_in(folder: &Path, target: &Path, record: &Path) -> io::Result<bool> {
        let link = folder.join("zinc");
        let recorded = std::fs::read_to_string(record).ok().map(PathBuf::from);
        match std::fs::symlink_metadata(&link) {
            Ok(meta) if meta.is_symlink() => {
                let now = std::fs::read_link(&link)?;
                if now == target {
                    return Ok(true);
                }
                if recorded.as_deref() != Some(&now) && !is_bundled(&now) {
                    return Ok(false);
                }
                std::fs::remove_file(&link)?;
            }
            Ok(_) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if recorded.as_deref() == Some(target) {
                    return Ok(true);
                }
                std::fs::create_dir_all(folder)?;
            }
            Err(err) => return Err(err),
        }
        std::os::unix::fs::symlink(target, &link)?;
        if let Some(parent) = record.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(record, target.as_os_str().as_encoded_bytes())?;
        Ok(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        #[test]
        fn makes_corrects_and_respects_links() {
            let dir =
                std::env::temp_dir().join(format!("zinc-command-link-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (bin, record) = (dir.join("home/.local/bin"), dir.join("cfg/command-link"));
            let (old, new) = (dir.join("old.AppImage"), dir.join("new.AppImage"));
            let link = bin.join("zinc");
            let ensure = |target: &Path| ensure_in(&bin, target, &record).unwrap();

            assert!(ensure(&old));
            assert_eq!(std::fs::read_link(&link).unwrap(), old);
            // Zinc moved, or was replaced by a newer file.
            assert!(ensure(&new));
            assert_eq!(std::fs::read_link(&link).unwrap(), new);
            // Deleted on purpose: it stays away.
            std::fs::remove_file(&link).unwrap();
            assert!(ensure(&new));
            assert!(!link.exists());
            // Another program's command, as a link and as a file.
            symlink("/usr/bin/scala-zinc", &link).unwrap();
            assert!(!ensure(&old));
            assert_eq!(
                std::fs::read_link(&link).unwrap(),
                Path::new("/usr/bin/scala-zinc")
            );
            std::fs::remove_file(&link).unwrap();
            std::fs::write(&link, "theirs").unwrap();
            assert!(!ensure(&old));
            assert_eq!(std::fs::read_to_string(&link).unwrap(), "theirs");
            // A link that the macOS package or Homebrew made for an app in another folder.
            std::fs::remove_file(&link).unwrap();
            symlink("/old/Zinc.app/Contents/MacOS/zinc", &link).unwrap();
            assert!(ensure(&old));
            assert_eq!(std::fs::read_link(&link).unwrap(), old);

            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
