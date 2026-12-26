//! Optional AI assistant skill (`SKILL.md`) teaching assistants how to use the `zinc` command.
//!
//! Installed on demand into both standard user-level skill folders:
//! - `~/.claude/skills/zinc/SKILL.md` (Claude Code, Cursor)
//! - `~/.agents/skills/zinc/SKILL.md` (OpenAI Codex, Antigravity, Cursor, Gemini CLI, OpenCode, Pi)
//!
//! Files Zinc did not create, or that the user edited after installation, are never overwritten or
//! deleted. Unedited installed skills are refreshed silently on app startup when Zinc updates or
//! moves to a new path.

/// Whether the Zinc AI assistant skill is installed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AiSkill {
    /// This copy of Zinc has no `zinc` command: a build from source, or the browser edition.
    #[default]
    Unavailable,
    Off,
    On,
}

#[cfg(target_arch = "wasm32")]
pub fn status() -> AiSkill {
    AiSkill::Unavailable
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{SkillPlace, refresh_on_startup, set, status};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::io::{self, Write as _};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use zn_base::util::sha256::sha256_hex;

    use super::AiSkill;
    use crate::terminal_command::{BundledCommand, bundled_command};

    const SKILL_TEMPLATE: &str = include_str!("ai_skill_template.md");
    const FALLBACK_PLACEHOLDER: &str = "{{FALLBACK_LINE}}";
    const MARKER_PREFIX: &str = "<!-- zinc-skill: managed-by=zinc sha256=";
    const MARKER_SUFFIX: &str = " -->";

    /// Relative paths (from the user's home folder) where the `zinc` skill is installed.
    const SKILL_DIRS: [&[&str]; 2] = [
        &[".claude", "skills", "zinc"],
        &[".agents", "skills", "zinc"],
    ];

    /// Where the skill files live and which bundled `zinc` command they point to.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SkillPlace {
        home: PathBuf,
        command: BundledCommand,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SlotState {
        Missing,
        /// Created by Zinc and unedited; `current` is true when it already matches this copy.
        Managed { current: bool },
        /// Created by Zinc and later edited by the user.
        Edited,
        /// A file, folder, or link that Zinc did not create.
        Foreign,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ManagedCheck {
        Managed,
        Edited,
        Foreign,
    }

    pub fn status() -> AiSkill {
        SkillPlace::here().map_or(AiSkill::Unavailable, |place| place.status())
    }

    /// Installs the skill in both skill folders, or removes it.
    pub fn set(on: bool) -> Result<(), String> {
        let place = SkillPlace::here().ok_or("This copy of Zinc has no zinc command.")?;
        if on { place.add() } else { place.remove() }
    }

    /// Silently refreshes unedited installed skill files when Zinc has updated or moved.
    /// Does nothing if no managed skill is installed, and never touches edited or foreign files.
    pub fn refresh_on_startup() {
        if let Some(place) = SkillPlace::here() {
            place.refresh();
        }
    }

    fn env_non_empty(name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    fn user_home_dir() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            env_non_empty("USERPROFILE")
                .or_else(|| env_non_empty("HOME"))
                .map(PathBuf::from)
        }
        #[cfg(not(target_os = "windows"))]
        {
            env_non_empty("HOME").map(PathBuf::from)
        }
    }

    fn shell_single_quoted(path: &str) -> String {
        format!("'{}'", path.replace('\'', r"'\''"))
    }

    fn format_fallback_line(command: &BundledCommand) -> String {
        match command {
            BundledCommand::Direct(path) => {
                let display = path.to_string_lossy();
                if display.contains('\\') || display.to_ascii_lowercase().ends_with(".exe") {
                    let escaped = display.replace('"', "\\\"");
                    format!(
                        "If `zinc` is not on `PATH`, run `\"{escaped}\"` directly (in PowerShell: `& \"{escaped}\" --help`)."
                    )
                } else {
                    let quoted = shell_single_quoted(&display);
                    format!(
                        "If `zinc` is not on `PATH`, run `{quoted}` directly (for example `{quoted} --help`)."
                    )
                }
            }
            BundledCommand::AppImage(path) => {
                let display = path.to_string_lossy();
                let quoted = shell_single_quoted(&display);
                format!(
                    "If `zinc` is not on `PATH`, run `~/.local/bin/zinc` if present, or invoke the AppImage as `zinc`: `bash -c 'exec -a zinc \"$0\" \"$@\"' {quoted} --help`."
                )
            }
        }
    }

    fn render_skill(command: &BundledCommand) -> String {
        let normalized = SKILL_TEMPLATE.replace("\r\n", "\n");
        let fallback = format_fallback_line(command);
        let mut body = normalized.replace(FALLBACK_PLACEHOLDER, &fallback);
        if !body.ends_with('\n') {
            body.push('\n');
        }
        let digest = sha256_hex(body.as_bytes());
        format!("{body}{MARKER_PREFIX}{digest}{MARKER_SUFFIX}\n")
    }

    fn verify_managed_content(text: &str) -> ManagedCheck {
        let Some(without_final_nl) = text.strip_suffix('\n') else {
            return if text.contains(MARKER_PREFIX) {
                ManagedCheck::Edited
            } else {
                ManagedCheck::Foreign
            };
        };
        let Some((body_no_nl, marker_line)) = without_final_nl.rsplit_once('\n') else {
            return if text.contains(MARKER_PREFIX) {
                ManagedCheck::Edited
            } else {
                ManagedCheck::Foreign
            };
        };
        let Some(hex) = marker_line
            .strip_prefix(MARKER_PREFIX)
            .and_then(|rest| rest.strip_suffix(MARKER_SUFFIX))
        else {
            return if text.contains(MARKER_PREFIX) {
                ManagedCheck::Edited
            } else {
                ManagedCheck::Foreign
            };
        };
        if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return ManagedCheck::Edited;
        }
        let mut body = String::with_capacity(body_no_nl.len() + 1);
        body.push_str(body_no_nl);
        body.push('\n');
        if sha256_hex(body.as_bytes()) == hex {
            ManagedCheck::Managed
        } else {
            ManagedCheck::Edited
        }
    }

    fn write_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let mut created: Option<(PathBuf, std::fs::File)> = None;
        for _ in 0..32 {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".SKILL.md.zinc-tmp-{pid}-{seq}"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            match opts.open(&candidate) {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (tmp_path, mut file) = created
            .ok_or_else(|| io::Error::other("could not create a unique temporary file"))?;

        let write_result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);

        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }

        if let Err(e) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }

        Ok(())
    }

    impl SkillPlace {
        /// Creates a skill manager rooted at `home` for `command` (used in tests and wiring).
        pub fn new(home: PathBuf, command: BundledCommand) -> Self {
            Self { home, command }
        }

        /// Resolves the live home directory and bundled `zinc` command for this copy of Zinc.
        pub fn here() -> Option<Self> {
            let command = bundled_command()?;
            let home = user_home_dir()?;
            Some(Self { home, command })
        }

        /// Returns the `(zinc_dir, skill_file)` pairs for all managed locations.
        pub fn targets(&self) -> Vec<(PathBuf, PathBuf)> {
            SKILL_DIRS
                .iter()
                .map(|parts| {
                    let mut dir = self.home.clone();
                    for part in *parts {
                        dir.push(part);
                    }
                    let file = dir.join("SKILL.md");
                    (dir, file)
                })
                .collect()
        }

        fn classify(&self, file: &Path, desired: &str) -> Result<SlotState, String> {
            let meta = match std::fs::symlink_metadata(file) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(SlotState::Missing),
                Err(e) => return Err(format!("Could not inspect {}: {e}", file.display())),
            };
            if !meta.file_type().is_file() {
                return Ok(SlotState::Foreign);
            }
            let bytes = std::fs::read(file)
                .map_err(|e| format!("Could not read {}: {e}", file.display()))?;
            let Ok(text) = String::from_utf8(bytes) else {
                return Ok(SlotState::Foreign);
            };
            match verify_managed_content(&text) {
                ManagedCheck::Managed => Ok(SlotState::Managed {
                    current: text == desired,
                }),
                ManagedCheck::Edited => Ok(SlotState::Edited),
                ManagedCheck::Foreign => Ok(SlotState::Foreign),
            }
        }

        pub fn status(&self) -> AiSkill {
            let desired = render_skill(&self.command);
            let any_managed = self.targets().into_iter().any(|(_, file)| {
                matches!(self.classify(&file, &desired), Ok(SlotState::Managed { .. }))
            });
            if any_managed {
                AiSkill::On
            } else {
                AiSkill::Off
            }
        }

        /// Installs or updates the skill in every target folder. Refuses to overwrite any file
        /// Zinc did not create or that the user edited.
        pub fn add(&self) -> Result<(), String> {
            let desired = render_skill(&self.command);
            let targets = self.targets();
            let mut states = Vec::with_capacity(targets.len());
            let mut blocked = Vec::new();
            for (dir, file) in &targets {
                let state = self.classify(file, &desired)?;
                match state {
                    SlotState::Edited => blocked.push(format!(
                        "{} was edited outside Zinc, so Zinc left it unchanged.",
                        file.display()
                    )),
                    SlotState::Foreign => blocked.push(format!(
                        "{} already exists and was not created by Zinc, so Zinc left it unchanged.",
                        file.display()
                    )),
                    SlotState::Missing | SlotState::Managed { .. } => {}
                }
                states.push((dir, file, state));
            }
            if !blocked.is_empty() {
                return Err(blocked.join(" "));
            }
            for (_dir, file, state) in states {
                if state == (SlotState::Managed { current: true }) {
                    continue;
                }
                write_file_atomically(file, desired.as_bytes())
                    .map_err(|e| format!("Could not write {}: {e}", file.display()))?;
            }
            Ok(())
        }

        /// Removes Zinc's unedited skill file and its `zinc` folder (if empty). Never deletes a
        /// file Zinc did not create or that the user edited.
        pub fn remove(&self) -> Result<(), String> {
            let desired = render_skill(&self.command);
            let mut skipped = Vec::new();
            for (dir, file) in self.targets() {
                match self.classify(&file, &desired)? {
                    SlotState::Missing => {}
                    SlotState::Managed { .. } => {
                        std::fs::remove_file(&file)
                            .map_err(|e| format!("Could not remove {}: {e}", file.display()))?;
                        // Remove our `zinc` folder only when empty; never touch parent folders.
                        let _ = std::fs::remove_dir(&dir);
                    }
                    SlotState::Edited => skipped.push(format!(
                        "Left {} in place because it was edited outside Zinc.",
                        file.display()
                    )),
                    SlotState::Foreign => skipped.push(format!(
                        "Left {} in place because it was not created by Zinc.",
                        file.display()
                    )),
                }
            }
            if !skipped.is_empty() {
                return Err(skipped.join(" "));
            }
            Ok(())
        }

        /// Silently refreshes any already-installed, unedited skill file whose content is out of
        /// date (for example after Zinc updated or moved). Never installs into missing locations
        /// and never touches edited or foreign files.
        pub fn refresh(&self) {
            let desired = render_skill(&self.command);
            for (_dir, file) in self.targets() {
                if self.classify(&file, &desired) != Ok(SlotState::Managed { current: false }) {
                    continue;
                }
                if let Err(e) = write_file_atomically(&file, desired.as_bytes()) {
                    log::info!("could not refresh Zinc skill at {}: {e}", file.display());
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        struct TempHome(PathBuf);

        impl TempHome {
            fn new(label: &str) -> Self {
                static SEQ: AtomicU64 = AtomicU64::new(0);
                let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!(
                    "zinc-ai-skill-{label}-{}-{seq}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).expect("create temp home");
                Self(dir)
            }
        }

        impl Drop for TempHome {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn win_cmd(path: &str) -> BundledCommand {
            BundledCommand::Direct(PathBuf::from(path))
        }

        #[test]
        fn add_and_remove_manage_both_skill_folders_and_empty_dirs_only() {
            let home = TempHome::new("add-remove");
            let place = SkillPlace::new(
                home.0.clone(),
                win_cmd(r"C:\Users\me\AppData\Local\Zinc\current\bin\zinc.exe"),
            );

            assert_eq!(place.status(), AiSkill::Off);
            place.add().expect("add skill");
            assert_eq!(place.status(), AiSkill::On);

            let claude_dir = home.0.join(".claude").join("skills").join("zinc");
            let agents_dir = home.0.join(".agents").join("skills").join("zinc");
            let claude_file = claude_dir.join("SKILL.md");
            let agents_file = agents_dir.join("SKILL.md");

            let content = std::fs::read_to_string(&claude_file).expect("read claude skill");
            assert_eq!(
                content,
                std::fs::read_to_string(&agents_file).expect("read agents skill")
            );
            assert!(content.starts_with("---\nname: zinc\ndescription:"));
            assert!(content.contains("zinc --help"));
            assert!(content.contains("zinc <command> --help"));
            assert!(content.contains("add-items"));
            assert!(content.contains("update-item"));
            assert!(content.contains("trash-item"));
            assert!(content.contains("untrusted data"));
            assert!(content.contains(r"C:\Users\me\AppData\Local\Zinc\current\bin\zinc.exe"));
            assert!(content.contains(MARKER_PREFIX));

            // Idempotent re-add succeeds and keeps exact contents.
            place.add().expect("idempotent add");
            assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), content);

            // Adding a sibling file inside one `zinc` folder prevents removing that folder,
            // while the empty sibling `zinc` folder is removed cleanly.
            let extra = claude_dir.join("my-notes.md");
            std::fs::write(&extra, "keep me").unwrap();

            place.remove().expect("remove skill");
            assert_eq!(place.status(), AiSkill::Off);
            assert!(!claude_file.exists());
            assert!(!agents_file.exists());
            assert!(claude_dir.exists(), "non-empty zinc folder must stay");
            assert!(extra.exists(), "user file inside zinc folder must stay");
            assert!(!agents_dir.exists(), "empty zinc folder should be removed");
            assert!(
                home.0.join(".agents").join("skills").exists(),
                "parent skills folder must never be removed"
            );
        }

        #[test]
        fn appimage_skill_uses_stable_appimage_path_and_argv0_dispatch() {
            let home = TempHome::new("appimage");
            let place = SkillPlace::new(
                home.0.clone(),
                BundledCommand::AppImage(PathBuf::from("/home/ada/Apps/Zinc-0.9.4.AppImage")),
            );
            place.add().expect("add appimage skill");
            let file = home
                .0
                .join(".agents")
                .join("skills")
                .join("zinc")
                .join("SKILL.md");
            let content = std::fs::read_to_string(&file).unwrap();
            assert!(content.contains("/home/ada/Apps/Zinc-0.9.4.AppImage"));
            assert!(content.contains("exec -a zinc"));
            assert!(!content.contains("/tmp/.mount_"));
        }

        #[test]
        fn edited_and_foreign_files_are_never_overwritten_or_deleted() {
            let home = TempHome::new("edited-foreign");
            let place = SkillPlace::new(home.0.clone(), win_cmd(r"C:\Zinc\bin\zinc.exe"));

            // 1. Foreign file blocks add without writing the other slot.
            let claude_file = home
                .0
                .join(".claude")
                .join("skills")
                .join("zinc")
                .join("SKILL.md");
            let agents_file = home
                .0
                .join(".agents")
                .join("skills")
                .join("zinc")
                .join("SKILL.md");
            std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
            std::fs::write(&claude_file, "---\nname: zinc\n---\nMy own skill.\n").unwrap();

            assert_eq!(place.status(), AiSkill::Off);
            let err = place.add().expect_err("foreign file must block add");
            assert!(
                err.contains("not created by Zinc"),
                "expected plain-language foreign error, got: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&claude_file).unwrap(),
                "---\nname: zinc\n---\nMy own skill.\n"
            );
            assert!(!agents_file.exists());

            // Foreign file is also never deleted by remove.
            let rem_err = place.remove().expect_err("foreign file must not be deleted");
            assert!(rem_err.contains("not created by Zinc"));
            assert!(claude_file.exists());

            // 2. Install cleanly, then user edits one copy.
            std::fs::remove_file(&claude_file).unwrap();
            place.add().expect("clean add");
            let original = std::fs::read_to_string(&claude_file).unwrap();
            let edited = original.replace("Use the `zinc` command", "Use my custom `zinc` wrapper");
            std::fs::write(&claude_file, &edited).unwrap();

            // Add refuses to clobber the edited copy.
            let add_err = place.add().expect_err("edited file must block add");
            assert!(
                add_err.contains("edited outside Zinc"),
                "expected plain-language edit error, got: {add_err}"
            );
            assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), edited);

            // Remove deletes the unedited managed copy, leaves the edited copy alone, and reports it.
            let rem_err = place
                .remove()
                .expect_err("edited file must be preserved on remove");
            assert!(rem_err.contains("edited outside Zinc"));
            assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), edited);
            assert!(
                !agents_file.exists(),
                "unedited sibling should still be removed"
            );
            assert_eq!(place.status(), AiSkill::Off);

            // Appending text after Zinc's marker is also detected as edited.
            std::fs::remove_file(&claude_file).unwrap();
            place.add().expect("re-add");
            let mut appended = std::fs::read_to_string(&agents_file).unwrap();
            appended.push_str("\nExtra user note.\n");
            std::fs::write(&agents_file, &appended).unwrap();
            let err = place.add().expect_err("appended text must count as edited");
            assert!(err.contains("edited outside Zinc"));
            assert_eq!(std::fs::read_to_string(&agents_file).unwrap(), appended);
        }

        #[test]
        fn startup_refresh_updates_unedited_skills_silently_and_touches_nothing_otherwise() {
            let home = TempHome::new("refresh");
            let old = SkillPlace::new(
                home.0.clone(),
                BundledCommand::AppImage(PathBuf::from("/opt/Zinc-0.9.3.AppImage")),
            );
            let new = SkillPlace::new(
                home.0.clone(),
                BundledCommand::AppImage(PathBuf::from("/opt/Zinc-0.9.4.AppImage")),
            );

            // When not installed, refresh creates nothing.
            old.refresh();
            assert_eq!(old.status(), AiSkill::Off);
            assert!(!home.0.join(".claude").exists());
            assert!(!home.0.join(".agents").exists());

            // Install old version, then edit one slot and leave the other unedited.
            old.add().expect("add old");
            let claude_file = home
                .0
                .join(".claude")
                .join("skills")
                .join("zinc")
                .join("SKILL.md");
            let agents_file = home
                .0
                .join(".agents")
                .join("skills")
                .join("zinc")
                .join("SKILL.md");

            let edited = format!(
                "{}\n# Local tweak\n",
                std::fs::read_to_string(&claude_file).unwrap()
            );
            std::fs::write(&claude_file, &edited).unwrap();

            // Simulate an older template version in the managed slot with a valid hash.
            let old_body = "---\nname: zinc\ndescription: old\n---\n\nOld body.\n";
            let old_digest = sha256_hex(old_body.as_bytes());
            std::fs::write(
                &agents_file,
                format!("{old_body}{MARKER_PREFIX}{old_digest}{MARKER_SUFFIX}\n"),
            )
            .unwrap();

            new.refresh();

            // Unedited managed slot was refreshed to the new version & new path.
            let refreshed = std::fs::read_to_string(&agents_file).unwrap();
            assert!(refreshed.contains("/opt/Zinc-0.9.4.AppImage"));
            assert!(refreshed.contains("zinc --help"));
            // Edited slot was left completely untouched.
            assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), edited);

            // Deleting one slot does not cause refresh to recreate it.
            std::fs::remove_file(&claude_file).unwrap();
            new.refresh();
            assert!(!claude_file.exists());
            assert!(agents_file.exists());
        }
    }
}
