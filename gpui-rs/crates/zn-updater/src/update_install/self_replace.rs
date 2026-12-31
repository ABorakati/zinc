//! Putting a verified download in place of the running app on Linux (an AppImage) and macOS
//! (Zinc.app). Windows runs the installer instead.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zn_base::error::{CoreError, CoreResult};

/// Structured reason why this copy cannot install an update itself and must be updated by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualInstallReason {
    UnsupportedBuild,
    NotAppImage,
    AppImageMissing(String),
    AppImageDirReadOnly(String),
    NotMacAppBundle,
    MacAppTranslocated,
    MacAppReadOnly(String),
}

impl ManualInstallReason {
    pub fn english_message(&self) -> String {
        match self {
            Self::UnsupportedBuild => {
                "Automatic updates are not available for this build of Zinc.".to_owned()
            }
            Self::NotAppImage => {
                "This Zinc is not running from an AppImage, so it cannot replace itself. Download the new AppImage from the release page.".to_owned()
            }
            Self::AppImageMissing(path) => format!(
                "The AppImage {path} is not there any more, so Zinc cannot replace it. Download the new AppImage by hand."
            ),
            Self::AppImageDirReadOnly(dir) => format!(
                "Zinc cannot write to {dir}, so it cannot replace its AppImage. Download the new AppImage and replace the old file by hand."
            ),
            Self::NotMacAppBundle => {
                "This Zinc is not running from Zinc.app, so it cannot replace itself. Download the new disk image from the release page.".to_owned()
            }
            Self::MacAppTranslocated => {
                "macOS runs this Zinc from a temporary read-only copy, so it cannot replace itself. Move Zinc to Applications and open it from there.".to_owned()
            }
            Self::MacAppReadOnly(dir) => format!(
                "Zinc cannot write to {dir}, so it cannot replace Zinc.app. Download the new disk image and drag Zinc to Applications by hand."
            ),
        }
    }
}

/// One platform's way of putting a verified download in place. Errors are sentences for the
/// person.
pub trait SelfReplace {
    /// Where downloads go when they must be on the same filesystem as what they replace.
    fn download_dir(&self) -> Option<&str> {
        None
    }
    /// Structured reason if this copy cannot replace itself.
    fn manual_reason_kind(&self) -> Option<ManualInstallReason> {
        None
    }
    /// `None` if this copy can replace itself; `Some(reason)` otherwise.
    #[cfg_attr(not(test), allow(dead_code))]
    fn manual_reason(&self) -> Option<String> {
        self.manual_reason_kind()
            .map(|r| r.english_message())
    }
    /// After the download is verified and before the app closes: make it runnable or unpack it.
    fn prepare(&self, file: &str, sha256: &str) -> Result<(), String>;
    /// Synchronous apply in the exit path.
    fn apply(&self, file: &str, relaunch: bool, pid: u32) -> Result<(), String>;
}

/// Single-quote a string for POSIX `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `sh -c` program: wait until pid `$1` is gone (at most ~2 min), then run `$2`.
const WAIT_THEN_EXEC: &str = r#"i=0; while kill -0 "$1" 2>/dev/null; do i=$((i+1)); [ "$i" -gt 600 ] && exit 1; sleep 0.2; done; exec "$2""#;

/// Strip AppImage runtime variables and mount-internal `LD_LIBRARY_PATH` entries before relaunch.
fn relaunch_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let appdir = env.get("APPDIR");
    for (k, v) in env {
        if matches!(k.as_str(), "APPIMAGE" | "APPDIR" | "ARGV0" | "OWD") {
            continue;
        }
        if k == "LD_LIBRARY_PATH"
            && let Some(appdir) = appdir
        {
            let prefix = format!("{appdir}/");
            let kept: Vec<&str> = v
                .split(':')
                .filter(|p| !p.is_empty() && *p != appdir.as_str() && !p.starts_with(&prefix))
                .collect();
            if !kept.is_empty() {
                out.insert(k.clone(), kept.join(":"));
            }
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    out
}

/// Helper script written by [`MacAppReplace`] to swap `Zinc.app` once the process exits.
fn mac_swap_script(app: &str, fresh: &str, stage: &str, log: &str, open: &str) -> String {
    [
        "#!/bin/sh".to_owned(),
        "# Zinc update helper, written by Zinc: wait for Zinc to quit, swap the app bundle, start it again if asked.".to_owned(),
        format!("APP={}", sh_quote(app)),
        format!("NEW={}", sh_quote(fresh)),
        format!("STAGE={}", sh_quote(stage)),
        format!("OPEN={}", sh_quote(open)),
        r#"PID="$1""#.to_owned(),
        r#"RELAUNCH="$2""#.to_owned(),
        format!("exec >>{} 2>&1", sh_quote(log)),
        r#"finish() { if [ "$RELAUNCH" = 1 ]; then "$OPEN" "$APP"; fi; exit "$1"; }"#.to_owned(),
        r#"echo "$(date) zinc update: waiting for pid $PID to quit""#.to_owned(),
        "i=0".to_owned(),
        r#"while kill -0 "$PID" 2>/dev/null; do i=$((i+1)); if [ "$i" -gt 600 ]; then echo "Zinc did not quit within 2 minutes; not updating"; exit 1; fi; sleep 0.2; done"#.to_owned(),
        r#"if [ ! -d "$NEW" ]; then echo "no new app at $NEW"; finish 1; fi"#.to_owned(),
        r#"rm -rf "$STAGE/previous.app""#.to_owned(),
        r#"if ! mv "$APP" "$STAGE/previous.app"; then echo "cannot move $APP aside; not updating"; finish 1; fi"#.to_owned(),
        r#"if ! mv "$NEW" "$APP"; then echo "cannot move the new app into place; putting the old one back"; mv "$STAGE/previous.app" "$APP"; finish 1; fi"#.to_owned(),
        r#"rm -rf "$STAGE""#.to_owned(),
        r#"echo "$(date) zinc update: replaced $APP""#.to_owned(),
        "finish 0".to_owned(),
        String::new(),
    ]
    .join("\n")
}

/// Injectable OS hooks for [`AppImageReplace`] and [`MacAppReplace`].
pub trait ReplaceOps {
    fn exists(&self, path: &str) -> bool;
    fn can_write(&self, path: &str) -> bool;
    fn chmod_exec(&self, path: &str) -> CoreResult<()>;
    fn rename(&self, from: &str, to: &str) -> CoreResult<()>;
    fn read_to_string(&self, path: &str) -> CoreResult<String>;
    fn write_string(&self, path: &str, contents: &str) -> CoreResult<()>;
    fn create_dir_all(&self, path: &str) -> CoreResult<()>;
    fn remove_dir_all(&self, path: &str) -> CoreResult<()>;
    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>>;
    fn exec(&self, cmd: &str, args: &[&str]) -> i32;
    fn spawn_detached(&self, cmd: &str, args: &[&str], env: Option<&BTreeMap<String, String>>);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NativeReplaceOps;

fn io_error(e: std::io::Error) -> CoreError {
    CoreError::Io(e.to_string())
}

impl ReplaceOps for NativeReplaceOps {
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    fn can_write(&self, path: &str) -> bool {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            if let Ok(c) = CString::new(path) {
                unsafe extern "C" {
                    fn access(pathname: *const std::ffi::c_char, mode: i32) -> i32;
                }
                const W_OK: i32 = 2;
                // SAFETY: `c` is a valid NUL-terminated `CString` for the duration of the call.
                return unsafe { access(c.as_ptr(), W_OK) } == 0;
            }
            false
        }
        #[cfg(not(unix))]
        {
            std::fs::metadata(path)
                .map(|m| !m.permissions().readonly())
                .unwrap_or(false)
        }
    }
    fn chmod_exec(&self, path: &str) -> CoreResult<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .map_err(io_error)?;
        }
        let _ = path;
        Ok(())
    }
    fn rename(&self, from: &str, to: &str) -> CoreResult<()> {
        std::fs::rename(from, to).map_err(io_error)
    }
    fn read_to_string(&self, path: &str) -> CoreResult<String> {
        std::fs::read_to_string(path).map_err(io_error)
    }
    fn write_string(&self, path: &str, contents: &str) -> CoreResult<()> {
        std::fs::write(path, contents).map_err(io_error)
    }
    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        std::fs::create_dir_all(path).map_err(io_error)
    }
    fn remove_dir_all(&self, path: &str) -> CoreResult<()> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }
    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        let entries = std::fs::read_dir(path).map_err(io_error)?;
        Ok(entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect())
    }
    fn exec(&self, cmd: &str, args: &[&str]) -> i32 {
        std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.code().unwrap_or(1))
            .unwrap_or(127)
    }
    fn spawn_detached(&self, cmd: &str, args: &[&str], env: Option<&BTreeMap<String, String>>) {
        let mut c = std::process::Command::new(cmd);
        c.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(env_map) = env {
            c.env_clear();
            c.envs(env_map);
        }
        if let Err(e) = c.spawn() {
            log::warn!("zn-services: could not start the update helper: {e}");
        }
    }
}

fn parent_dir(path: &str) -> String {
    std::path::Path::new(path)
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_owned())
}

fn join_str(base: &str, segs: &[&str]) -> String {
    let mut p = PathBuf::from(base);
    for s in segs {
        p.push(s);
    }
    p.to_string_lossy().into_owned()
}

pub struct AppImageReplace<O: ReplaceOps> {
    appimage: String,
    dir: String,
    env: BTreeMap<String, String>,
    ops: O,
}

impl<O: ReplaceOps> AppImageReplace<O> {
    pub fn new(appimage: impl Into<String>, env: BTreeMap<String, String>, ops: O) -> Self {
        let appimage = appimage.into();
        let dir = parent_dir(&appimage);
        Self {
            appimage,
            dir,
            env,
            ops,
        }
    }
}

impl<O: ReplaceOps> SelfReplace for AppImageReplace<O> {
    fn download_dir(&self) -> Option<&str> {
        Some(&self.dir)
    }
    fn manual_reason_kind(&self) -> Option<ManualInstallReason> {
        if !self.ops.exists(&self.appimage) {
            return Some(ManualInstallReason::AppImageMissing(self.appimage.clone()));
        }
        if !self.ops.can_write(&self.dir) {
            return Some(ManualInstallReason::AppImageDirReadOnly(self.dir.clone()));
        }
        None
    }
    fn prepare(&self, file: &str, _sha256: &str) -> Result<(), String> {
        self.ops.chmod_exec(file).map_err(|e| e.to_string())
    }
    fn apply(&self, file: &str, relaunch: bool, pid: u32) -> Result<(), String> {
        self.ops
            .rename(file, &self.appimage)
            .map_err(|e| e.to_string())?;
        if relaunch {
            let pid_s = pid.to_string();
            let clean_env = relaunch_env(&self.env);
            self.ops.spawn_detached(
                "/bin/sh",
                &["-c", WAIT_THEN_EXEC, "zinc-relaunch", &pid_s, &self.appimage],
                Some(&clean_env),
            );
        }
        Ok(())
    }
}

const OPEN: &str = "/usr/bin/open";
const CODESIGN: &str = "/usr/bin/codesign";
const DITTO: &str = "/usr/bin/ditto";
const XATTR: &str = "/usr/bin/xattr";

pub struct MacAppReplace<O: ReplaceOps> {
    app: String,
    updates_dir: String,
    ops: O,
}

impl<O: ReplaceOps> MacAppReplace<O> {
    pub fn new(app: impl Into<String>, updates_dir: impl Into<String>, ops: O) -> Self {
        Self {
            app: app.into(),
            updates_dir: updates_dir.into(),
            ops,
        }
    }

    fn stage(&self) -> String {
        join_str(&parent_dir(&self.app), &[".zinc-update"])
    }

    pub fn script(&self) -> String {
        join_str(&self.stage(), &["apply.sh"])
    }

    pub fn marker(&self) -> String {
        join_str(&self.stage(), &["prepared.sha256"])
    }

    fn is_signed(&self, app: &str) -> bool {
        self.ops
            .exec(CODESIGN, &["--verify", "--deep", "--strict", app])
            == 0
    }

    fn ad_hoc_sign(&self, app: &str) -> Result<(), String> {
        let macos = join_str(app, &["Contents", "MacOS"]);
        let files = self.ops.read_dir(&macos).map_err(|e| e.to_string())?;
        for f in files {
            if f.ends_with(".dylib") {
                let p = join_str(&macos, &[&f]);
                self.ops.exec(CODESIGN, &["--force", "--sign", "-", &p]);
            }
        }
        if self.ops.exec(CODESIGN, &["--force", "--sign", "-", app]) != 0 {
            return Err("the new Zinc.app could not be signed".to_owned());
        }
        Ok(())
    }
}

impl<O: ReplaceOps> SelfReplace for MacAppReplace<O> {
    fn manual_reason_kind(&self) -> Option<ManualInstallReason> {
        if self.app.contains("/AppTranslocation/") {
            return Some(ManualInstallReason::MacAppTranslocated);
        }
        let parent = parent_dir(&self.app);
        if !self.ops.can_write(&parent) || !self.ops.can_write(&self.app) {
            return Some(ManualInstallReason::MacAppReadOnly(parent));
        }
        None
    }
    fn prepare(&self, file: &str, sha256: &str) -> Result<(), String> {
        let marker = self.marker();
        let script = self.script();
        if let Ok(done) = self.ops.read_to_string(&marker)
            && done.trim() == sha256
            && self.ops.exists(&script)
        {
            return Ok(());
        }
        let stage = self.stage();
        // A leftover of an interrupted update; `create_dir_all` below reports a real problem.
        let _ = self.ops.remove_dir_all(&stage);
        self.ops.create_dir_all(&stage).map_err(|e| e.to_string())?;
        if self.ops.exec(DITTO, &["-x", "-k", file, &stage]) != 0 {
            return Err("the update archive could not be unpacked".to_owned());
        }
        let apps: Vec<String> = self
            .ops
            .read_dir(&stage)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|n| n.ends_with(".app"))
            .collect();
        let [name] = apps.as_slice() else {
            return Err("the update archive does not hold exactly one .app".to_owned());
        };
        let fresh = join_str(&stage, &[name]);
        let exe = join_str(&fresh, &["Contents", "MacOS", "zinc-gpui"]);
        if !self.ops.exists(&exe) {
            return Err(format!(
                "the update archive's {name} has no Contents/MacOS/zinc-gpui"
            ));
        }
        self.ops
            .exec(XATTR, &["-dr", "com.apple.quarantine", &fresh]);
        if !self.is_signed(&fresh) {
            self.ad_hoc_sign(&fresh)?;
            if !self.is_signed(&fresh) {
                return Err("the new Zinc.app's signature does not verify".to_owned());
            }
        }
        self.ops
            .create_dir_all(&self.updates_dir)
            .map_err(|e| e.to_string())?;
        let log = join_str(&self.updates_dir, &["apply.log"]);
        let content = mac_swap_script(&self.app, &fresh, &stage, &log, OPEN);
        self.ops
            .write_string(&script, &content)
            .map_err(|e| e.to_string())?;
        self.ops.chmod_exec(&script).map_err(|e| e.to_string())?;
        self.ops
            .write_string(&marker, &format!("{sha256}\n"))
            .map_err(|e| e.to_string())
    }
    fn apply(&self, _file: &str, relaunch: bool, pid: u32) -> Result<(), String> {
        let script = self.script();
        if !self.ops.exists(&script) {
            return Err("the update was not prepared".to_owned());
        }
        let pid_s = pid.to_string();
        let rel_s = if relaunch { "1" } else { "0" };
        self.ops
            .spawn_detached("/bin/sh", &[&script, &pid_s, rel_s], None);
        Ok(())
    }
}

/// A copy that can only be updated by hand; `manual_reason` explains why.
struct ManualReplace {
    reason: ManualInstallReason,
}

impl SelfReplace for ManualReplace {
    fn manual_reason_kind(&self) -> Option<ManualInstallReason> {
        Some(self.reason.clone())
    }
    fn prepare(&self, _file: &str, _sha256: &str) -> Result<(), String> {
        Err(self.reason.english_message())
    }
    fn apply(&self, _file: &str, _relaunch: bool, _pid: u32) -> Result<(), String> {
        Err(self.reason.english_message())
    }
}

/// How this copy replaces itself, for `platform` as [`crate::updater::current_platform`] names
/// it. `None` on Windows, which runs the installer, and on platforms without builds.
pub fn detect_self_replace(
    updates_dir: &str,
    platform: &str,
    env: &BTreeMap<String, String>,
    exec_path: Option<&str>,
) -> Option<Box<dyn SelfReplace>> {
    let manual = |reason: ManualInstallReason| -> Option<Box<dyn SelfReplace>> {
        Some(Box::new(ManualReplace { reason }))
    };
    match platform {
        "linux-x64" => match env.get("APPIMAGE").filter(|s| !s.is_empty()) {
            Some(appimage) => Some(Box::new(AppImageReplace::new(
                appimage.clone(),
                env.clone(),
                NativeReplaceOps,
            ))),
            None => manual(ManualInstallReason::NotAppImage),
        },
        "darwin-arm64" | "darwin-x64" => {
            let app = exec_path
                .and_then(|path| path.split_once("/Contents/MacOS/"))
                .filter(|(app, exe)| {
                    app.ends_with(".app") && !exe.is_empty() && !exe.contains('/')
                });
            match app {
                Some((app, _)) => Some(Box::new(MacAppReplace::new(
                    app,
                    updates_dir,
                    NativeReplaceOps,
                ))),
                None => manual(ManualInstallReason::NotMacAppBundle),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_env_and_mac_swap_script_quoting() {
        let env = BTreeMap::from(
            [
                ("APPIMAGE", "/a/Z.AppImage"),
                ("APPDIR", "/tmp/.mount_Zx"),
                ("ARGV0", "z"),
                ("OWD", "/home"),
                ("HOME", "/home/a"),
                (
                    "LD_LIBRARY_PATH",
                    "/opt/lib:/usr/lib:/tmp/.mount_Zx/usr/lib/zinc/lib",
                ),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned())),
        );
        assert_eq!(
            relaunch_env(&env),
            BTreeMap::from(
                [("HOME", "/home/a"), ("LD_LIBRARY_PATH", "/opt/lib:/usr/lib")]
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
            )
        );

        let script = mac_swap_script(
            "/Users/o'neil/Apps/Zinc.app",
            "/x/new.app",
            "/x",
            "/l/apply.log",
            OPEN,
        );
        assert!(script.contains(r"APP='/Users/o'\''neil/Apps/Zinc.app'"));
        assert!(script.starts_with("#!/bin/sh\n"));
    }

    #[test]
    fn each_platform_replaces_itself_or_says_why_not() {
        let empty = BTreeMap::new();
        assert!(detect_self_replace("/u", "win-x64", &empty, None).is_none());
        let not_an_appimage =
            detect_self_replace("/u", "linux-x64", &empty, None).expect("linux has a way");
        assert!(
            not_an_appimage
                .manual_reason()
                .is_some_and(|r| r.contains("not running from an AppImage"))
        );
        let outside_bundle = detect_self_replace("/u", "darwin-arm64", &empty, Some("/usr/bin/x"))
            .expect("macOS has a way");
        assert!(
            outside_bundle
                .manual_reason()
                .is_some_and(|r| r.contains("not running from Zinc.app"))
        );

        let translocated = detect_self_replace(
            "/u",
            "darwin-arm64",
            &empty,
            Some("/private/var/x/AppTranslocation/1/Zinc.app/Contents/MacOS/zinc-gpui"),
        )
        .expect("a bundle");
        assert!(
            translocated
                .manual_reason()
                .is_some_and(|r| r.contains("temporary read-only copy"))
        );
    }
}
