//! Putting a verified update in place: "Restart to Update".
//!
//! Ports the install half of the old updater (`gpui-ui/src/update/service.ts` actions,
//! `core/src/update/updater.ts` install now, `core/src/update/replace.ts`, and
//! `core/native/crates/zn-mcp/src/update/platform.rs` `SelfReplace`):
//! - The download is verified again (exact size, then SHA-256) right before it runs. A mismatch
//!   deletes the file, reports an error, and the old version keeps running.
//! - Windows: the NSIS installer (cargo-packager) runs silently with the same components as
//!   installed (`/S`, plus `/ZNRELAUNCH` to start Zinc again after Zinc exits). `ZN_INSTALLER_ARGS`
//!   (a JSON string array, with `{pid}` and `{file}`) overrides the list without a rebuild.
//! - Linux (AppImage): the verified download, next to the AppImage, is made executable and
//!   renamed over `$APPIMAGE` at exit (one atomic rename; the running app keeps the old file
//!   open). "Restart to Update" starts the new AppImage once this process is gone.
//! - macOS (Zinc.app): the zip is unpacked into `.zinc-update/` and a detached helper waits for
//!   this process, swaps the bundle (putting the old one back if that fails) and starts the new
//!   one on request.
//! - A copy that cannot replace itself (not an AppImage, not inside a `.app`, a folder it cannot
//!   write) is offered "install by hand", with the reason.
//!
//! Nothing here exits the app: the caller quits on `Ok`, so a failed install keeps the old
//! version running.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use serde_json::Value;

    use zn_mcp::update::manifest::{Manifest, UpdateError as PlatformError};
    use zn_mcp::update::platform::{
        SelfReplace, UpdatePlatform, detect_self_replace, host_platform,
    };

    use crate::updater::{Sha256, UpdateError, UpdateManifest, default_updates_dir};

    /// Environment variable that overrides the Windows installer arguments (JSON string array).
    pub const INSTALLER_ARGS_ENV: &str = "ZN_INSTALLER_ARGS";

    /// NSIS installer switch that starts Zinc again once a silent upgrade finished.
    pub const RELAUNCH_PARAM: &str = "/ZNRELAUNCH";

    /// Streaming buffer size for re-reading a downloaded update.
    const VERIFY_CHUNK_BYTES: usize = 64 * 1024;

    /// How this copy puts a verified download in place.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum InstallMethod {
        /// Windows: the downloaded NSIS installer runs once Zinc exits.
        WindowsInstaller,
        /// Linux AppImage and macOS Zinc.app: the download replaces the running copy.
        SelfReplace,
        /// This copy cannot replace itself; the update is installed by hand, for this reason.
        Manual(String),
    }

    /// The switches of the silent NSIS installer, without any environment override.
    ///
    /// No `/COMPONENTS` or `/TASKS` is passed, so an upgrade keeps the components the installed
    /// copy already has instead of adding or dropping optional parts.
    pub fn default_installer_args(relaunch: bool) -> Vec<String> {
        let mut args = vec!["/S".to_owned()];
        if relaunch {
            args.push(RELAUNCH_PARAM.to_owned());
        }
        args
    }

    /// Inputs of [`installer_args`].
    pub struct InstallerArgsInput<'a> {
        pub pid: u32,
        pub file: &'a str,
        /// Start Zinc again after a silent upgrade ("Restart to Update").
        pub relaunch: bool,
        /// `ZN_INSTALLER_ARGS`: a JSON string array; `{pid}` and `{file}` are replaced.
        pub override_json: Option<&'a str>,
    }

    /// The installer command line: the `ZN_INSTALLER_ARGS` override when it is a JSON string
    /// array, else [`default_installer_args`]. A malformed override falls back to the default so
    /// a stale setting can never stop an update.
    pub fn installer_args(input: InstallerArgsInput<'_>) -> Vec<String> {
        if let Some(raw) = input.override_json {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed)
                && items.iter().all(Value::is_string)
            {
                let pid = input.pid.to_string();
                return items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|arg| arg.replace("{pid}", &pid).replace("{file}", input.file))
                    .collect();
            }
        }
        default_installer_args(input.relaunch)
    }

    /// Start a downloaded installer detached, so it outlives Zinc. Only the Windows installer is
    /// ever started: AppImage and Zinc.app copies replace themselves instead.
    fn spawn_installer(file: &Path, args: &[String]) -> Result<(), UpdateError> {
        let mut command = Command::new(file);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Outlive Zinc: no console, and no sharing of its process group.
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|e| UpdateError::Installer(format!("Could not start the installer: {e}")))
    }

    /// Starts a verified installer; the tests inject a recorder, so no real installer runs.
    pub trait InstallerRunner {
        fn run(&self, file: &Path, args: &[String]) -> Result<(), UpdateError>;
    }

    /// The real runner: starts the downloaded installer detached.
    struct SystemRunner;

    impl InstallerRunner for SystemRunner {
        fn run(&self, file: &Path, args: &[String]) -> Result<(), UpdateError> {
            spawn_installer(file, args)
        }
    }

    /// A verified update together with the way this copy puts it in place.
    pub struct InstallPlan {
        manifest: UpdateManifest,
        file: PathBuf,
        method: InstallMethod,
        replace: Option<Box<dyn SelfReplace>>,
        /// `ZN_INSTALLER_ARGS` as read when the plan was made (Windows only).
        args_override: Option<String>,
    }

    struct Detected {
        replace: Option<Box<dyn SelfReplace>>,
        manual_reason: Option<String>,
    }

    /// Detect how this copy replaces itself (Windows uses the installer, so it has no
    /// `SelfReplace`). Desktop only: the browser build never installs anything.
    fn detect() -> Detected {
        let Some(platform) = host_platform() else {
            return Detected {
                replace: None,
                manual_reason: Some(
                    "Automatic updates are not available for this build of Zinc.".to_owned(),
                ),
            };
        };
        if platform == UpdatePlatform::WinX64 {
            return Detected {
                replace: None,
                manual_reason: None,
            };
        }
        let updates_dir = default_updates_dir();
        let env: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        let exec_path = std::env::current_exe()
            .ok()
            .map(|exe| exe.to_string_lossy().into_owned());
        match detect_self_replace(
            &updates_dir.to_string_lossy(),
            std::env::consts::OS,
            std::env::consts::ARCH,
            &env,
            exec_path.as_deref(),
        ) {
            Some(replace) => {
                let manual_reason = replace.manual_reason();
                Detected {
                    replace: Some(replace),
                    manual_reason,
                }
            }
            None => Detected {
                replace: None,
                manual_reason: Some(
                    "Automatic updates are not available for this build of Zinc.".to_owned(),
                ),
            },
        }
    }

    /// Why this copy cannot install an update itself (it must be installed by hand), if it cannot.
    pub fn manual_install_reason(_manifest: &UpdateManifest) -> Option<String> {
        detect().manual_reason
    }

    /// Where a verified download for `manifest` goes: next to the AppImage when the swap must be
    /// on the same file system, else the updates folder (`default_updates_dir`). The macOS zip and
    /// the Windows installer can live in the updates folder.
    pub fn download_dir(_manifest: &UpdateManifest) -> PathBuf {
        detect()
            .replace
            .and_then(|replace| replace.download_dir().map(PathBuf::from))
            .unwrap_or_else(default_updates_dir)
    }

    /// The plan for this copy: Windows runs the installer, Linux and macOS replace themselves,
    /// and a copy that cannot says so and offers "install by hand".
    pub fn install_plan(
        manifest: &UpdateManifest,
        file: impl Into<PathBuf>,
    ) -> Result<InstallPlan, UpdateError> {
        let platform = host_platform();
        if let Some(platform) = platform {
            crate::updater::assert_manifest_platform(manifest, platform.as_str())?;
        }
        let detected = detect();
        let (method, replace) = match detected.manual_reason {
            Some(reason) => (InstallMethod::Manual(reason), None),
            None if platform == Some(UpdatePlatform::WinX64) => {
                (InstallMethod::WindowsInstaller, None)
            }
            None => match detected.replace {
                Some(replace) => (InstallMethod::SelfReplace, Some(replace)),
                None => (
                    InstallMethod::Manual(
                        "Automatic updates are not available for this build of Zinc.".to_owned(),
                    ),
                    None,
                ),
            },
        };
        Ok(InstallPlan {
            manifest: manifest.clone(),
            file: file.into(),
            method,
            replace,
            args_override: std::env::var(INSTALLER_ARGS_ENV).ok(),
        })
    }

    /// Verify a downloaded update against its signed manifest: exact size, then SHA-256. A
    /// mismatch deletes the file, so it can never be run.
    pub fn verify_download(file: &Path, manifest: &UpdateManifest) -> Result<(), UpdateError> {
        let actual_size = fs::metadata(file)
            .map_err(|e| UpdateError::Io(format!("the update download could not be read: {e}")))?
            .len();
        if actual_size != manifest.size {
            let _ = fs::remove_file(file);
            return Err(UpdateError::SizeMismatch {
                expected: manifest.size,
                actual: actual_size,
            });
        }

        let mut reader = File::open(file)
            .map_err(|e| UpdateError::Io(format!("the update download could not be read: {e}")))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; VERIFY_CHUNK_BYTES];
        loop {
            let read = reader.read(&mut buf).map_err(|e| {
                UpdateError::Io(format!("the update download could not be read: {e}"))
            })?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        let actual = hasher.finalize_hex();
        if actual != manifest.sha256 {
            let _ = fs::remove_file(file);
            return Err(UpdateError::HashMismatch {
                expected: manifest.sha256.clone(),
                actual,
            });
        }
        Ok(())
    }

    fn platform_manifest(manifest: &UpdateManifest) -> Manifest {
        Manifest {
            version: manifest.version.clone(),
            released_at: manifest.released_at.clone(),
            notes: manifest.notes.clone(),
            url: manifest.url.clone(),
            sha256: manifest.sha256.clone(),
            size: manifest.size,
            min_version: manifest.min_version.clone(),
            platform: manifest.platform.clone(),
            signature: manifest.signature.clone(),
        }
    }

    fn installer_error(err: PlatformError) -> UpdateError {
        UpdateError::Installer(err.message)
    }

    impl InstallPlan {
        /// How this copy puts the download in place.
        pub fn method(&self) -> &InstallMethod {
            &self.method
        }

        /// The verified download file.
        pub fn file(&self) -> &Path {
            &self.file
        }

        /// Verify the download again; a mismatch deletes it and the old version keeps running.
        pub fn verify(&self) -> Result<(), UpdateError> {
            verify_download(&self.file, &self.manifest)
        }

        /// Verify, then make the download ready to run (AppImage: executable; macOS: unpacked and
        /// signed into `.zinc-update/`). Nothing runs yet. A failure deletes the download, except
        /// for a copy that installs by hand (it needs the download).
        pub fn prepare(&self) -> Result<(), UpdateError> {
            if let InstallMethod::Manual(reason) = &self.method {
                return Err(UpdateError::Installer(reason.clone()));
            }
            let prepared = self.verify().and_then(|()| match &self.replace {
                Some(replace) if matches!(self.method, InstallMethod::SelfReplace) => replace
                    .prepare(
                        &self.file.to_string_lossy(),
                        &platform_manifest(&self.manifest),
                    )
                    .map_err(installer_error),
                _ => Ok(()),
            });
            if prepared.is_err() {
                let _ = fs::remove_file(&self.file);
            }
            prepared
        }

        /// "Restart to Update": verify, prepare, then start the installer or the replacement for
        /// `pid`. The caller quits Zinc on `Ok`; on `Err` the old version keeps running.
        pub fn restart_to_update(&self, pid: u32) -> Result<(), UpdateError> {
            self.restart_to_update_with(pid, &SystemRunner)
        }

        /// [`Self::restart_to_update`] with an injected installer runner (the tests).
        pub fn restart_to_update_with(
            &self,
            pid: u32,
            runner: &dyn InstallerRunner,
        ) -> Result<(), UpdateError> {
            self.prepare()?;
            match &self.method {
                InstallMethod::WindowsInstaller => {
                    let args = installer_args(InstallerArgsInput {
                        pid,
                        file: &self.file.to_string_lossy(),
                        relaunch: true,
                        override_json: self.args_override.as_deref(),
                    });
                    runner.run(&self.file, &args)
                }
                InstallMethod::SelfReplace => match &self.replace {
                    Some(replace) => replace
                        .apply(&self.file.to_string_lossy(), true, pid)
                        .map_err(installer_error),
                    None => Err(UpdateError::Installer(
                        "The update was downloaded, but this copy cannot replace itself."
                            .to_owned(),
                    )),
                },
                InstallMethod::Manual(reason) => Err(UpdateError::Installer(reason.clone())),
            }
        }
    }

    #[cfg(test)]
    impl InstallPlan {
        /// A plan with a chosen method, so the tests exercise the installer and the
        /// self-replacement without a real platform.
        pub(super) fn for_test(
            manifest: UpdateManifest,
            file: PathBuf,
            method: InstallMethod,
            replace: Option<Box<dyn SelfReplace>>,
        ) -> Self {
            Self {
                manifest,
                file,
                method,
                replace,
                args_override: None,
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    INSTALLER_ARGS_ENV, InstallMethod, InstallPlan, InstallerArgsInput, InstallerRunner,
    RELAUNCH_PARAM, default_installer_args, download_dir, install_plan, installer_args,
    manual_install_reason, verify_download,
};

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use zn_mcp::update::manifest::{Manifest, UpdateError as PlatformError};
    use zn_mcp::update::platform::{
        AppImageReplace, MacAppReplace, NativeReplaceOps, ReplaceOps, SelfReplace, UpdatePlatform,
    };

    use crate::updater::{UpdateError, UpdateManifest, sha256_hex};

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zn-update-install-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn sample_manifest(payload: &[u8], version: &str) -> UpdateManifest {
        UpdateManifest {
            version: version.to_owned(),
            released_at: "2026-12-04T09:00:00Z".to_owned(),
            notes: "- a new version".to_owned(),
            url: "https://example.invalid/Zinc-Setup.exe".to_owned(),
            sha256: sha256_hex(payload),
            size: payload.len() as u64,
            min_version: None,
            platform: None,
            signature: "AAAA".to_owned(),
        }
    }

    fn platform_manifest(manifest: &UpdateManifest) -> Manifest {
        Manifest {
            version: manifest.version.clone(),
            released_at: manifest.released_at.clone(),
            notes: manifest.notes.clone(),
            url: manifest.url.clone(),
            sha256: manifest.sha256.clone(),
            size: manifest.size,
            min_version: manifest.min_version.clone(),
            platform: manifest.platform.clone(),
            signature: manifest.signature.clone(),
        }
    }

    #[derive(Default)]
    struct RecordingRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl InstallerRunner for RecordingRunner {
        fn run(&self, file: &Path, args: &[String]) -> Result<(), UpdateError> {
            self.calls
                .borrow_mut()
                .push((file.to_string_lossy().into_owned(), args.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn silent_installer_arguments_keep_the_installed_components() {
        let args = default_installer_args(false);
        assert_eq!(args, vec!["/S"]);
        assert!(
            !args.iter().any(|a| a.starts_with("/COMPONENTS")
                || a.starts_with("/TASKS")
                || a.eq_ignore_ascii_case(RELAUNCH_PARAM)),
            "a silent upgrade must not change the installed components"
        );

        let relaunch = default_installer_args(true);
        assert_eq!(relaunch.last().map(String::as_str), Some(RELAUNCH_PARAM));
        assert_eq!(relaunch.len(), 2);
        assert!(relaunch[..1].iter().all(|a| args.contains(a)));
    }

    #[test]
    fn installer_arguments_honour_the_environment_override() {
        let file = "C:\\Users\\me\\AppData\\Local\\zotero-next-gpui\\updates\\Zinc-0.3.0-setup.exe";
        let default = default_installer_args(true);
        let cases = [
            (None, default.clone()),
            (Some(""), default.clone()),
            (Some("  "), default.clone()),
            (Some("not json"), default.clone()),
            (Some(r#"["/QUIET", 4]"#), default.clone()),
            (Some(r#"{"args": ["/QUIET"]}"#), default.clone()),
        ];
        for (override_json, expected) in cases {
            assert_eq!(
                installer_args(InstallerArgsInput {
                    pid: 4242,
                    file,
                    relaunch: true,
                    override_json,
                }),
                expected,
                "override {override_json:?}"
            );
        }

        let overridden = installer_args(InstallerArgsInput {
            pid: 4242,
            file,
            relaunch: true,
            override_json: Some(r#"["/QUIET", "/OUT={file}.out", "/WAIT={pid}", "/ZNRELAUNCH"]"#),
        });
        assert_eq!(
            overridden,
            vec![
                "/QUIET".to_owned(),
                format!("/OUT={file}.out"),
                "/WAIT=4242".to_owned(),
                "/ZNRELAUNCH".to_owned(),
            ]
        );

        let empty = installer_args(InstallerArgsInput {
            pid: 1,
            file,
            relaunch: true,
            override_json: Some("[]"),
        });
        assert!(empty.is_empty(), "an explicit empty override is respected");
    }

    #[test]
    fn restart_to_update_never_launches_a_tampered_download() {
        let dir = temp_dir("tampered");
        let payload = b"MZ installer bytes";
        let file = dir.join("Zinc-0.3.0-setup.exe");
        fs::write(&file, b"MZ different bytes").expect("write download");
        let manifest = sample_manifest(payload, "0.3.0");
        let runner = RecordingRunner::default();
        let plan = InstallPlan::for_test(
            manifest,
            file.clone(),
            InstallMethod::WindowsInstaller,
            None,
        );

        let err = plan
            .restart_to_update_with(4242, &runner)
            .expect_err("a tampered download is refused");
        assert!(matches!(err, UpdateError::HashMismatch { .. }), "{err}");
        assert!(
            runner.calls.borrow().is_empty(),
            "a tampered installer is never started"
        );
        assert!(!file.exists(), "the tampered download is deleted");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_to_update_never_launches_a_wrong_size_download() {
        let dir = temp_dir("wrong-size");
        let payload = b"MZ installer bytes";
        let file = dir.join("Zinc-0.3.0-setup.exe");
        fs::write(&file, b"short").expect("write download");
        let manifest = sample_manifest(payload, "0.3.0");
        let runner = RecordingRunner::default();
        let plan = InstallPlan::for_test(
            manifest,
            file.clone(),
            InstallMethod::WindowsInstaller,
            None,
        );

        let err = plan
            .restart_to_update_with(4242, &runner)
            .expect_err("an incomplete download is refused");
        assert!(matches!(err, UpdateError::SizeMismatch { .. }), "{err}");
        assert!(runner.calls.borrow().is_empty());
        assert!(!file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_to_update_starts_the_verified_installer_with_the_relaunch_switch() {
        let dir = temp_dir("verified");
        let payload = b"MZ installer bytes";
        let file = dir.join("Zinc-0.3.0-setup.exe");
        fs::write(&file, payload).expect("write download");
        let manifest = sample_manifest(payload, "0.3.0");
        let runner = RecordingRunner::default();
        let plan = InstallPlan::for_test(
            manifest,
            file.clone(),
            InstallMethod::WindowsInstaller,
            None,
        );

        plan.restart_to_update_with(4242, &runner)
            .expect("a verified installer starts");

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, file.display().to_string());
        assert_eq!(calls[0].1, vec!["/S".to_owned(), RELAUNCH_PARAM.to_owned()]);

        let _ = fs::remove_dir_all(&dir);
    }

    struct FailingRunner;

    impl InstallerRunner for FailingRunner {
        fn run(&self, _file: &Path, _args: &[String]) -> Result<(), UpdateError> {
            Err(UpdateError::Installer(
                "Could not start the installer: access denied".to_owned(),
            ))
        }
    }

    #[test]
    fn a_failed_installer_start_keeps_the_verified_download_for_a_retry() {
        let dir = temp_dir("installer-failed");
        let payload = b"MZ installer bytes";
        let file = dir.join("Zinc-0.3.0-setup.exe");
        fs::write(&file, payload).expect("write download");
        let plan = InstallPlan::for_test(
            sample_manifest(payload, "0.3.0"),
            file.clone(),
            InstallMethod::WindowsInstaller,
            None,
        );

        let err = plan
            .restart_to_update_with(4242, &FailingRunner)
            .expect_err("the installer could not start");
        assert!(matches!(err, UpdateError::Installer(_)), "{err}");
        assert!(file.exists(), "a verified download stays for another try");

        let _ = fs::remove_dir_all(&dir);
    }

    /// What a fake `SelfReplace` saw, so a test can prove nothing ran.
    #[derive(Default)]
    struct FakeReplaceState {
        prepared: RefCell<usize>,
        applied: RefCell<usize>,
    }

    #[derive(Clone, Default)]
    struct FakeReplace {
        state: Rc<FakeReplaceState>,
        reason: Option<String>,
    }

    impl SelfReplace for FakeReplace {
        fn platform(&self) -> UpdatePlatform {
            UpdatePlatform::LinuxX64
        }

        fn manual_reason(&self) -> Option<String> {
            self.reason.clone()
        }

        fn prepare(&self, _file: &str, _m: &Manifest) -> Result<(), PlatformError> {
            *self.state.prepared.borrow_mut() += 1;
            Ok(())
        }

        fn apply(&self, _file: &str, _relaunch: bool, _pid: u32) -> Result<(), PlatformError> {
            *self.state.applied.borrow_mut() += 1;
            Ok(())
        }
    }

    #[test]
    fn restart_to_update_never_replaces_with_a_tampered_download() {
        let dir = temp_dir("tampered-replace");
        let payload = b"\x7fELF new AppImage";
        let file = dir.join(".zinc-update-0.3.0.AppImage.download");
        // Same length as the real download, so the size check passes and the hash check refuses it.
        fs::write(&file, b"\x7fELF bad AppImage").expect("write download");
        let fake = FakeReplace::default();
        let plan = InstallPlan::for_test(
            sample_manifest(payload, "0.3.0"),
            file.clone(),
            InstallMethod::SelfReplace,
            Some(Box::new(fake.clone())),
        );

        let err = plan
            .restart_to_update(4242)
            .expect_err("a tampered download is refused");
        assert!(matches!(err, UpdateError::HashMismatch { .. }), "{err}");
        assert_eq!(*fake.state.prepared.borrow(), 0);
        assert_eq!(*fake.state.applied.borrow(), 0);
        assert!(!file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_copies_never_run_anything_and_keep_the_download() {
        let dir = temp_dir("manual");
        let payload = b"zip bytes";
        let file = dir.join("zinc-update-0.3.0.app.zip");
        fs::write(&file, payload).expect("write download");
        let plan = InstallPlan::for_test(
            sample_manifest(payload, "0.3.0"),
            file.clone(),
            InstallMethod::Manual(
                "Download the new disk image and drag Zinc to Applications by hand.".to_owned(),
            ),
            None,
        );

        let err = plan
            .restart_to_update(4242)
            .expect_err("a copy that cannot replace itself says why");
        assert!(matches!(err, UpdateError::Installer(_)), "{err}");
        assert!(
            file.exists(),
            "the user needs the download to install it by hand"
        );
        assert!(matches!(plan.method(), InstallMethod::Manual(_)));
        assert_eq!(plan.file(), file.as_path());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appimage_swap_replaces_the_old_file_with_one_rename() {
        let dir = temp_dir("appimage-swap");
        let appimage = dir.join("Zinc-0.2.0-x86_64.AppImage");
        fs::write(&appimage, b"old appimage").expect("write old appimage");
        let payload = b"\x7fELF new AppImage";
        let file = dir.join(".zinc-update-0.3.0.AppImage.download");
        fs::write(&file, payload).expect("write download");
        let manifest = sample_manifest(payload, "0.3.0");

        let replace = AppImageReplace::new(
            appimage.to_string_lossy().into_owned(),
            BTreeMap::new(),
            NativeReplaceOps,
        );
        assert_eq!(
            replace.download_dir().map(PathBuf::from),
            Some(dir.clone()),
            "the download must sit next to the AppImage"
        );
        assert_eq!(replace.manual_reason(), None);

        replace
            .prepare(&file.to_string_lossy(), &platform_manifest(&manifest))
            .expect("the AppImage download is made executable");
        replace
            .apply(&file.to_string_lossy(), false, 4242)
            .expect("the AppImage is renamed over the old file");

        assert_eq!(
            fs::read(&appimage).expect("read replaced appimage"),
            payload
        );
        assert!(!file.exists(), "the download is moved into place");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appimage_swap_leaves_the_old_file_when_the_download_is_gone() {
        let dir = temp_dir("appimage-failed");
        let appimage = dir.join("Zinc-0.2.0-x86_64.AppImage");
        fs::write(&appimage, b"old appimage").expect("write old appimage");
        let file = dir.join(".zinc-update-0.3.0.AppImage.download");
        fs::write(&file, b"\x7fELF new AppImage").expect("write download");

        let replace = AppImageReplace::new(
            appimage.to_string_lossy().into_owned(),
            BTreeMap::new(),
            NativeReplaceOps,
        );
        fs::remove_file(&file).expect("drop the download");
        let err = replace
            .apply(&file.to_string_lossy(), false, 4242)
            .expect_err("a missing download cannot be swapped in");
        assert_eq!(err.code.as_str(), "installer", "{err}");
        assert_eq!(
            fs::read(&appimage).expect("read old appimage"),
            b"old appimage"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appimage_copy_that_is_not_an_appimage_offers_install_by_hand() {
        let dir = temp_dir("appimage-manual");
        let replace = AppImageReplace::new(
            dir.join("missing.AppImage").to_string_lossy().into_owned(),
            BTreeMap::new(),
            NativeReplaceOps,
        );
        let reason = replace
            .manual_reason()
            .expect("a missing AppImage cannot be replaced");
        assert!(reason.contains("by hand"), "{reason}");

        let _ = fs::remove_dir_all(&dir);
    }

    /// `ReplaceOps` on real files that fakes only the spawned tools: `ditto` unpacks a prepared
    /// bundle, `codesign`/`xattr` succeed, and the helper spawn is recorded instead of run.
    #[derive(Clone, Default)]
    struct FakeOps {
        spawns: Rc<RefCell<Vec<(String, Vec<String>)>>>,
        binary_name: Option<String>,
    }

    impl FakeOps {
        fn spawns(&self) -> Vec<(String, Vec<String>)> {
            self.spawns.borrow().clone()
        }
    }

    impl ReplaceOps for FakeOps {
        fn exists(&self, path: &str) -> bool {
            std::path::Path::new(path).exists()
        }
        fn is_dir(&self, path: &str) -> bool {
            std::path::Path::new(path).is_dir()
        }
        fn can_write(&self, _path: &str) -> bool {
            true
        }
        fn chmod_exec(&self, _path: &str) -> zn_base::error::CoreResult<()> {
            Ok(())
        }
        fn rename(&self, from: &str, to: &str) -> zn_base::error::CoreResult<()> {
            fs::rename(from, to).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
        }
        fn read_to_string(&self, path: &str) -> zn_base::error::CoreResult<String> {
            fs::read_to_string(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
        }
        fn write_string(&self, path: &str, contents: &str) -> zn_base::error::CoreResult<()> {
            fs::write(path, contents).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
        }
        fn create_dir_all(&self, path: &str) -> zn_base::error::CoreResult<()> {
            fs::create_dir_all(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
        }
        fn remove_dir_all(&self, path: &str) -> zn_base::error::CoreResult<()> {
            match fs::remove_dir_all(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(zn_base::error::CoreError::Io(e.to_string())),
            }
        }
        fn read_dir(&self, path: &str) -> zn_base::error::CoreResult<Vec<String>> {
            let entries =
                fs::read_dir(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
            Ok(entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect())
        }
        fn exec(&self, cmd: &str, args: &[&str]) -> i32 {
            if cmd.ends_with("ditto") && args.len() == 4 && args[0] == "-x" {
                let stage = std::path::Path::new(args[3]);
                let macos = stage.join("Fresh.app").join("Contents").join("MacOS");
                let _ = fs::create_dir_all(&macos);
                let bin = self.binary_name.as_deref().unwrap_or("zinc-gpui");
                let _ = fs::write(macos.join(bin), b"#!new");
            }
            0
        }
        fn spawn_detached(
            &self,
            cmd: &str,
            args: &[&str],
            _env: Option<&BTreeMap<String, String>>,
        ) {
            self.spawns.borrow_mut().push((
                cmd.to_owned(),
                args.iter().map(|a| (*a).to_owned()).collect(),
            ));
        }
    }

    #[test]
    fn mac_app_swap_prepares_the_helper_and_hands_it_the_pid() {
        let dir = temp_dir("mac-swap");
        let app = dir.join("Zinc.app");
        fs::create_dir_all(app.join("Contents").join("MacOS")).expect("old bundle");
        let updates = dir.join("updates");
        fs::create_dir_all(&updates).expect("updates folder");
        let file = dir.join("Zinc-0.3.0-arm64.app.zip");
        fs::write(&file, b"zip bytes").expect("write download");
        let manifest = sample_manifest(b"zip bytes", "0.3.0");

        let ops = FakeOps::default();
        let replace = MacAppReplace::new(
            app.to_string_lossy().into_owned(),
            updates.to_string_lossy().into_owned(),
            UpdatePlatform::DarwinArm64,
            ops.clone(),
        );
        assert_eq!(replace.manual_reason(), None);

        replace
            .prepare(&file.to_string_lossy(), &platform_manifest(&manifest))
            .expect("the new bundle is unpacked");
        assert!(
            replace.script().ends_with("apply.sh"),
            "the helper is written into .zinc-update/"
        );
        assert!(std::path::Path::new(&replace.script()).exists());
        assert!(std::path::Path::new(&replace.marker()).exists());
        assert!(ops.spawns().is_empty(), "nothing runs before the app exits");

        replace
            .apply(&file.to_string_lossy(), true, 4242)
            .expect("the helper is started");
        let spawns = ops.spawns();
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].0, "/bin/sh");
        assert_eq!(spawns[0].1[0], replace.script());
        assert_eq!(spawns[0].1[1], "4242");
        assert_eq!(spawns[0].1[2], "1", "Restart to Update asks for a relaunch");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_app_swap_rejects_archive_with_stale_binary_name() {
        let dir = temp_dir("mac-stale-bin");
        let app = dir.join("Zinc.app");
        fs::create_dir_all(app.join("Contents").join("MacOS")).expect("old bundle");
        let updates = dir.join("updates");
        fs::create_dir_all(&updates).expect("updates folder");
        let file = dir.join("Zinc-0.3.0-arm64.app.zip");
        fs::write(&file, b"zip bytes").expect("write download");
        let manifest = sample_manifest(b"zip bytes", "0.3.0");

        let ops = FakeOps {
            binary_name: Some("zotero-next-gpui".to_owned()),
            ..FakeOps::default()
        };
        let replace = MacAppReplace::new(
            app.to_string_lossy().into_owned(),
            updates.to_string_lossy().into_owned(),
            UpdatePlatform::DarwinArm64,
            ops,
        );
        let err = replace
            .prepare(&file.to_string_lossy(), &platform_manifest(&manifest))
            .expect_err("stale zotero-next-gpui binary must fail prepare");
        assert!(
            err.message.contains("Contents/MacOS/zinc-gpui"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_app_swap_without_a_prepared_helper_starts_nothing() {
        let dir = temp_dir("mac-unprepared");
        let app = dir.join("Zinc.app");
        fs::create_dir_all(app.join("Contents").join("MacOS")).expect("old bundle");
        let ops = FakeOps::default();
        let replace = MacAppReplace::new(
            app.to_string_lossy().into_owned(),
            dir.join("updates").to_string_lossy().into_owned(),
            UpdatePlatform::DarwinArm64,
            ops.clone(),
        );
        let err = replace
            .apply("irrelevant.zip", true, 4242)
            .expect_err("nothing was prepared");
        assert!(err.message.contains("was not prepared"), "{err}");
        assert!(ops.spawns().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_the_install_method_for_this_platform() {
        let dir = temp_dir("plan");
        let file = dir.join("Zinc-0.3.0-setup.exe");
        fs::write(&file, b"MZ installer bytes").expect("write download");
        let mut manifest = sample_manifest(b"MZ installer bytes", "0.3.0");
        manifest.platform = crate::updater::current_platform().map(str::to_owned);
        let plan = install_plan(&manifest, &file).expect("this platform has a plan");

        #[cfg(target_os = "windows")]
        assert_eq!(plan.method(), &InstallMethod::WindowsInstaller);
        #[cfg(not(windows))]
        assert!(
            !matches!(plan.method(), InstallMethod::WindowsInstaller),
            "only Windows runs the NSIS installer"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_dir_is_next_to_the_appimage_on_linux() {
        let manifest = sample_manifest(b"x", "0.3.0");
        let updates = crate::updater::default_updates_dir();
        let chosen = download_dir(&manifest);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let expected = std::env::var("APPIMAGE")
                .ok()
                .filter(|v| !v.is_empty())
                .and_then(|appimage| {
                    std::path::Path::new(&appimage)
                        .parent()
                        .map(std::path::Path::to_path_buf)
                })
                .unwrap_or(updates);
            assert_eq!(chosen, expected);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            assert_eq!(chosen, updates);
        }
    }
}
