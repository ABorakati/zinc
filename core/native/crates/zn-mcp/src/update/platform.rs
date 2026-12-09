//! Update platform selection, feed URL rewriting, self-replace helpers, and portable update environment
//! (`core/src/update/platform.ts`, `core/src/update/env.ts`, `core/src/update/replace.ts`).
//!
//! Pure platform, URL, shell-script, and HTTP/FS abstractions are `wasm32-unknown-unknown` clean;
//! direct OS filesystem and subprocess calls are gated to `#[cfg(not(target_arch = "wasm32"))]`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use zn_base::error::CoreResult;
use zn_db::files::storage::Sha256;
use zn_base::traits::{FsBackend, HttpBackend, HttpRequest};
use crate::update::manifest::{Manifest, UpdateEnv, UpdateError, UpdateErrorCode, assert_secure_url};
use zn_base::util::platform_dirs::{DirInput, local_data_dir};

// ---------------------------------------------------------------- platform (`platform.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UpdatePlatform {
    #[serde(rename = "win-x64")]
    WinX64,
    #[serde(rename = "linux-x64")]
    LinuxX64,
    #[serde(rename = "darwin-arm64")]
    DarwinArm64,
    #[serde(rename = "darwin-x64")]
    DarwinX64,
}

impl UpdatePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WinX64 => "win-x64",
            Self::LinuxX64 => "linux-x64",
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "win-x64" => Some(Self::WinX64),
            "linux-x64" => Some(Self::LinuxX64),
            "darwin-arm64" => Some(Self::DarwinArm64),
            "darwin-x64" => Some(Self::DarwinX64),
            _ => None,
        }
    }
}

impl fmt::Display for UpdatePlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The platform of `(os, arch)`, or `None` for targets with no builds.
/// Accepts Node/Rust OS names (`win32`/`windows`, `linux`, `darwin`/`macos`) and arch (`x64`/`x86_64`, `arm64`/`aarch64`).
pub fn current_platform(platform: &str, arch: &str) -> Option<UpdatePlatform> {
    let os = match platform {
        "win32" | "windows" => "win32",
        "linux" => "linux",
        "darwin" | "macos" => "darwin",
        _ => return None,
    };
    let ar = match arch {
        "x64" | "x86_64" => "x64",
        "arm64" | "aarch64" => "arm64",
        _ => return None,
    };
    match (os, ar) {
        ("win32", "x64") => Some(UpdatePlatform::WinX64),
        ("linux", "x64") => Some(UpdatePlatform::LinuxX64),
        ("darwin", "arm64") => Some(UpdatePlatform::DarwinArm64),
        ("darwin", "x64") => Some(UpdatePlatform::DarwinX64),
        _ => None,
    }
}

/// The platform of the current compiled process.
pub fn host_platform() -> Option<UpdatePlatform> {
    current_platform(std::env::consts::OS, std::env::consts::ARCH)
}

/// The platform a manifest is for: its `"platform"` field, else `"win-x64"`.
pub fn manifest_platform(platform: Option<&str>) -> &str {
    platform.unwrap_or("win-x64")
}

/// File name of a platform's manifest.
pub fn feed_file_name(p: UpdatePlatform) -> &'static str {
    match p {
        UpdatePlatform::WinX64 => "latest.json",
        UpdatePlatform::LinuxX64 => "latest-linux-x64.json",
        UpdatePlatform::DarwinArm64 => "latest-darwin-arm64.json",
        UpdatePlatform::DarwinX64 => "latest-darwin-x64.json",
    }
}

/// Rewrite a feed URL ending in `/latest.json` (keeping query and fragment) for `p`.
pub fn feed_url_for(url: &str, p: UpdatePlatform) -> String {
    if p == UpdatePlatform::WinX64 {
        return url.to_owned();
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        return url.to_owned();
    }
    let Some(slash_idx) = rest.find('/') else {
        return url.to_owned();
    };
    let authority = &rest[..slash_idx];
    if authority.is_empty() || authority.bytes().any(|b| b.is_ascii_whitespace()) {
        return url.to_owned();
    }
    let path_and_tail = &rest[slash_idx..];
    let tail_idx = path_and_tail.find(['?', '#']).unwrap_or(path_and_tail.len());
    let pathname = &path_and_tail[..tail_idx];
    let tail = &path_and_tail[tail_idx..];

    if pathname == "/latest.json" || pathname.ends_with("/latest.json") {
        let prefix = &pathname[..pathname.len() - "latest.json".len()];
        format!(
            "{scheme}://{authority}{prefix}{}{tail}",
            feed_file_name(p)
        )
    } else {
        url.to_owned()
    }
}

// ---------------------------------------------------------------- default updates dir (`env.ts`)

/// `%LOCALAPPDATA%\zotero-next-gpui\updates` (`ZN_UPDATE_DIR` overrides).
pub fn default_updates_dir(o: &DirInput) -> String {
    if let Some(env) = &o.env
        && let Some(val) = env.get("ZN_UPDATE_DIR")
        && !val.is_empty()
    {
        return val.clone();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if o.env.is_none()
        && let Ok(val) = std::env::var("ZN_UPDATE_DIR")
        && !val.is_empty()
    {
        return val;
    }
    let mut p = PathBuf::from(local_data_dir(o));
    p.push("zotero-next-gpui");
    p.push("updates");
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------- self-replace (`replace.ts`)

/// One platform's way of putting a verified download in place.
pub trait SelfReplace {
    fn platform(&self) -> UpdatePlatform;
    /// Where downloads go when they must be on the same filesystem as what they replace.
    fn download_dir(&self) -> Option<&str> {
        None
    }
    /// `None` if this copy can replace itself; `Some(reason)` otherwise.
    fn manual_reason(&self) -> Option<String>;
    /// After download is verified and before the app closes: make runnable / unpack.
    fn prepare(&self, file: &str, m: &Manifest) -> Result<(), UpdateError>;
    /// Synchronous apply in the exit path.
    fn apply(&self, file: &str, relaunch: bool, pid: u32) -> Result<(), UpdateError>;
    /// Clean up stale staging artifacts left by an interrupted update.
    fn cleanup_stale(&self) {}
}

/// Single-quote a string for POSIX `sh`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `sh -c` program: wait until pid `$1` is gone (at most ~2 min), then run `$2`.
pub const WAIT_THEN_EXEC: &str =
    r#"i=0; while kill -0 "$1" 2>/dev/null; do i=$((i+1)); [ "$i" -gt 600 ] && exit 1; sleep 0.2; done; exec "$2""#;

/// Strip AppImage runtime variables and mount-internal `LD_LIBRARY_PATH` entries before relaunch.
pub fn relaunch_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let appdir = env.get("APPDIR").cloned();
    for (k, v) in env {
        if matches!(k.as_str(), "APPIMAGE" | "APPDIR" | "ARGV0" | "OWD") {
            continue;
        }
        if k == "LD_LIBRARY_PATH"
            && let Some(ref ad) = appdir
        {
            let prefix = format!("{ad}/");
            let kept: Vec<&str> = v
                .split(':')
                .filter(|p| !p.is_empty() && *p != ad.as_str() && !p.starts_with(&prefix))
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

/// Helper script written by `MacAppReplace` to swap `Zinc.app` once the process exits.
pub fn mac_swap_script(
    app: &str,
    fresh: &str,
    stage: &str,
    log: &str,
    open: Option<&str>,
) -> String {
    [
        "#!/bin/sh".to_owned(),
        "# Zinc update helper, written by Zinc (core/src/update/replace.ts): wait for Zinc to quit, swap the app bundle, start it again if asked.".to_owned(),
        format!("APP={}", sh_quote(app)),
        format!("NEW={}", sh_quote(fresh)),
        format!("STAGE={}", sh_quote(stage)),
        format!("OPEN={}", sh_quote(open.unwrap_or("/usr/bin/open"))),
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

/// Injectable OS hooks for `AppImageReplace` and `MacAppReplace`.
pub trait ReplaceOps {
    fn exists(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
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

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeReplaceOps;

#[cfg(not(target_arch = "wasm32"))]
impl ReplaceOps for NativeReplaceOps {
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    fn is_dir(&self, path: &str) -> bool {
        std::path::Path::new(path).is_dir()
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
                .map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
        }
        let _ = path;
        Ok(())
    }
    fn rename(&self, from: &str, to: &str) -> CoreResult<()> {
        std::fs::rename(from, to).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
    }
    fn read_to_string(&self, path: &str) -> CoreResult<String> {
        std::fs::read_to_string(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
    }
    fn write_string(&self, path: &str, contents: &str) -> CoreResult<()> {
        std::fs::write(path, contents).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
    }
    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        std::fs::create_dir_all(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
    }
    fn remove_dir_all(&self, path: &str) -> CoreResult<()> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(zn_base::error::CoreError::Io(e.to_string())),
        }
    }
    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        let entries =
            std::fs::read_dir(path).map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for e in entries.flatten() {
            out.push(e.file_name().to_string_lossy().into_owned());
        }
        Ok(out)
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
            for (k, v) in env_map {
                c.env(k, v);
            }
        }
        let _ = c.spawn();
    }
}

fn parent_dir(path: &str) -> String {
    let p = std::path::Path::new(path);
    p.parent()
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
    pub appimage: String,
    pub dir: String,
    pub env: BTreeMap<String, String>,
    pub ops: O,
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
    fn platform(&self) -> UpdatePlatform {
        UpdatePlatform::LinuxX64
    }
    fn download_dir(&self) -> Option<&str> {
        Some(&self.dir)
    }
    fn manual_reason(&self) -> Option<String> {
        if !self.ops.exists(&self.appimage) {
            return Some(format!(
                "The AppImage {} is not there any more, so Zinc cannot replace it. Download the new AppImage by hand.",
                self.appimage
            ));
        }
        if !self.ops.can_write(&self.dir) {
            return Some(format!(
                "Zinc cannot write to {}, so it cannot replace its AppImage. Download the new AppImage and replace the old file by hand.",
                self.dir
            ));
        }
        None
    }
    fn prepare(&self, file: &str, _m: &Manifest) -> Result<(), UpdateError> {
        self.ops
            .chmod_exec(file)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))
    }
    fn apply(&self, file: &str, relaunch: bool, pid: u32) -> Result<(), UpdateError> {
        self.ops
            .rename(file, &self.appimage)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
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

pub struct MacAppReplace<O: ReplaceOps> {
    pub app: String,
    pub updates_dir: String,
    pub platform: UpdatePlatform,
    pub open: String,
    pub codesign: String,
    pub ditto: String,
    pub xattr: String,
    pub ops: O,
}

impl<O: ReplaceOps> MacAppReplace<O> {
    pub fn new(
        app: impl Into<String>,
        updates_dir: impl Into<String>,
        platform: UpdatePlatform,
        ops: O,
    ) -> Self {
        Self {
            app: app.into(),
            updates_dir: updates_dir.into(),
            platform,
            open: "/usr/bin/open".into(),
            codesign: "/usr/bin/codesign".into(),
            ditto: "/usr/bin/ditto".into(),
            xattr: "/usr/bin/xattr".into(),
            ops,
        }
    }

    fn parent(&self) -> String {
        parent_dir(&self.app)
    }

    fn stage(&self) -> String {
        join_str(&self.parent(), &[".zinc-update"])
    }

    pub fn script(&self) -> String {
        join_str(&self.stage(), &["apply.sh"])
    }

    pub fn marker(&self) -> String {
        join_str(&self.stage(), &["prepared.sha256"])
    }

    fn is_signed(&self, app: &str) -> bool {
        self.ops.exec(&self.codesign, &["--verify", "--deep", "--strict", app]) == 0
    }

    fn ad_hoc_sign(&self, app: &str) -> Result<(), UpdateError> {
        let macos = join_str(app, &["Contents", "MacOS"]);
        let files = self
            .ops
            .read_dir(&macos)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        for f in files {
            if f.ends_with(".dylib") {
                let p = join_str(&macos, &[&f]);
                self.ops.exec(&self.codesign, &["--force", "--sign", "-", &p]);
            }
        }
        if self.ops.exec(&self.codesign, &["--force", "--sign", "-", app]) != 0 {
            return Err(UpdateError::new(
                UpdateErrorCode::Installer,
                "the new Zinc.app could not be signed",
            ));
        }
        Ok(())
    }
}

impl<O: ReplaceOps> SelfReplace for MacAppReplace<O> {
    fn platform(&self) -> UpdatePlatform {
        self.platform
    }
    fn manual_reason(&self) -> Option<String> {
        if self.app.contains("/AppTranslocation/") {
            return Some("macOS runs this Zinc from a temporary read-only copy, so it cannot replace itself. Move Zinc to Applications and open it from there.".into());
        }
        let parent = self.parent();
        if !self.ops.can_write(&parent) || !self.ops.can_write(&self.app) {
            return Some(format!(
                "Zinc cannot write to {parent}, so it cannot replace Zinc.app. Download the new disk image and drag Zinc to Applications by hand."
            ));
        }
        None
    }
    fn prepare(&self, file: &str, m: &Manifest) -> Result<(), UpdateError> {
        let marker = self.marker();
        let script = self.script();
        if let Ok(done) = self.ops.read_to_string(&marker)
            && done.trim() == m.sha256
            && self.ops.exists(&script)
        {
            return Ok(());
        }
        let stage = self.stage();
        let _ = self.ops.remove_dir_all(&stage);
        self.ops
            .create_dir_all(&stage)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        if self.ops.exec(&self.ditto, &["-x", "-k", file, &stage]) != 0 {
            return Err(UpdateError::new(
                UpdateErrorCode::Installer,
                "the update archive could not be unpacked",
            ));
        }
        let apps: Vec<String> = self
            .ops
            .read_dir(&stage)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?
            .into_iter()
            .filter(|n| n.ends_with(".app"))
            .collect();
        if apps.len() != 1 {
            return Err(UpdateError::new(
                UpdateErrorCode::Installer,
                "the update archive does not hold exactly one .app",
            ));
        }
        let fresh = join_str(&stage, &[&apps[0]]);
        let exe = join_str(&fresh, &["Contents", "MacOS", "zinc-gpui"]);
        if !self.ops.exists(&exe) {
            return Err(UpdateError::new(
                UpdateErrorCode::Installer,
                format!(
                    "the update archive's {} has no Contents/MacOS/zinc-gpui",
                    apps[0]
                ),
            ));
        }
        self.ops
            .exec(&self.xattr, &["-dr", "com.apple.quarantine", &fresh]);
        if !self.is_signed(&fresh) {
            self.ad_hoc_sign(&fresh)?;
            if !self.is_signed(&fresh) {
                return Err(UpdateError::new(
                    UpdateErrorCode::Installer,
                    "the new Zinc.app's signature does not verify",
                ));
            }
        }
        self.ops
            .create_dir_all(&self.updates_dir)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        let log = join_str(&self.updates_dir, &["apply.log"]);
        let content = mac_swap_script(&self.app, &fresh, &stage, &log, Some(&self.open));
        self.ops
            .write_string(&script, &content)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        self.ops
            .chmod_exec(&script)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        self.ops
            .write_string(&marker, &format!("{}\n", m.sha256))
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        Ok(())
    }
    fn apply(&self, _file: &str, relaunch: bool, pid: u32) -> Result<(), UpdateError> {
        let script = self.script();
        if !self.ops.exists(&script) {
            return Err(UpdateError::new(
                UpdateErrorCode::Installer,
                "the update was not prepared",
            ));
        }
        let pid_s = pid.to_string();
        let rel_s = if relaunch { "1" } else { "0" };
        self.ops
            .spawn_detached("/bin/sh", &[&script, &pid_s, rel_s], None);
        Ok(())
    }
    fn cleanup_stale(&self) {
        let _ = self.ops.remove_dir_all(&self.stage());
    }
}

/// A copy that can only be updated by hand: checks still run, and `manual_reason` explains why.
#[derive(Debug, Clone)]
pub struct ManualReplace {
    pub platform: UpdatePlatform,
    pub reason: String,
}

impl SelfReplace for ManualReplace {
    fn platform(&self) -> UpdatePlatform {
        self.platform
    }
    fn manual_reason(&self) -> Option<String> {
        Some(self.reason.clone())
    }
    fn prepare(&self, _file: &str, _m: &Manifest) -> Result<(), UpdateError> {
        Err(UpdateError::new(UpdateErrorCode::Installer, &self.reason))
    }
    fn apply(&self, _file: &str, _relaunch: bool, _pid: u32) -> Result<(), UpdateError> {
        Err(UpdateError::new(UpdateErrorCode::Installer, &self.reason))
    }
}

/// Pure detection result for how a build replaces itself (`detectSelfReplace` parity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedSelfReplace {
    AppImage {
        appimage: String,
        download_dir: String,
    },
    MacApp {
        app: String,
        updates_dir: String,
        platform: UpdatePlatform,
    },
    Manual {
        platform: UpdatePlatform,
        reason: String,
    },
}

/// Detect the self-replace strategy for `(platform, arch, env, exec_path)`.
/// Returns `None` on Windows (uses installer) and unsupported targets.
pub fn detect_self_replace_kind(
    updates_dir: &str,
    platform: &str,
    arch: &str,
    env: &BTreeMap<String, String>,
    exec_path: Option<&str>,
) -> Option<DetectedSelfReplace> {
    let p = current_platform(platform, arch)?;
    match p {
        UpdatePlatform::LinuxX64 => {
            if let Some(appimage) = env.get("APPIMAGE").filter(|s| !s.is_empty()) {
                Some(DetectedSelfReplace::AppImage {
                    appimage: appimage.clone(),
                    download_dir: parent_dir(appimage),
                })
            } else {
                Some(DetectedSelfReplace::Manual {
                    platform: p,
                    reason: "This Zinc is not running from an AppImage, so it cannot replace itself. Download the new AppImage from the release page.".into(),
                })
            }
        }
        UpdatePlatform::DarwinArm64 | UpdatePlatform::DarwinX64 => {
            if let Some(ep) = exec_path
                && let Some((app_prefix, exe_part)) = ep.split_once("/Contents/MacOS/")
                && app_prefix.ends_with(".app")
                && !exe_part.is_empty()
                && !exe_part.contains('/')
            {
                Some(DetectedSelfReplace::MacApp {
                    app: app_prefix.to_owned(),
                    updates_dir: updates_dir.to_owned(),
                    platform: p,
                })
            } else {
                Some(DetectedSelfReplace::Manual {
                    platform: p,
                    reason: "This Zinc is not running from Zinc.app, so it cannot replace itself. Download the new disk image from the release page.".into(),
                })
            }
        }
        UpdatePlatform::WinX64 => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn detect_self_replace(
    updates_dir: &str,
    platform: &str,
    arch: &str,
    env: &BTreeMap<String, String>,
    exec_path: Option<&str>,
) -> Option<Box<dyn SelfReplace>> {
    match detect_self_replace_kind(updates_dir, platform, arch, env, exec_path)? {
        DetectedSelfReplace::AppImage { appimage, .. } => {
            Some(Box::new(AppImageReplace::new(appimage, env.clone(), NativeReplaceOps)))
        }
        DetectedSelfReplace::MacApp {
            app,
            updates_dir,
            platform,
        } => Some(Box::new(MacAppReplace::new(
            app,
            updates_dir,
            platform,
            NativeReplaceOps,
        ))),
        DetectedSelfReplace::Manual { platform, reason } => {
            Some(Box::new(ManualReplace { platform, reason }))
        }
    }
}

// ---------------------------------------------------------------- portable HttpUpdateEnv (`env.ts`)

fn url_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let auth = rest.split(['/', '?', '#']).next()?;
    if auth.is_empty() {
        return None;
    }
    Some(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        auth.to_ascii_lowercase()
    ))
}

fn parse_content_range_start(header_val: &str) -> Option<u64> {
    let rest = header_val.strip_prefix("bytes ")?;
    let digits = rest.split('-').next()?;
    digits.parse::<u64>().ok()
}

/// Portable `UpdateEnv` backed by `HttpBackend` + `FsBackend` (works on native and `wasm32`).
pub struct HttpUpdateEnv<'a> {
    pub updates_dir: String,
    pub pid: u32,
    pub http: &'a dyn HttpBackend,
    pub fs: &'a dyn FsBackend,
    pub token: Option<String>,
    pub token_origin: Option<String>,
    pub timeout_ms: u64,
    pub replace: Option<Box<dyn SelfReplace + 'a>>,
}

impl<'a> HttpUpdateEnv<'a> {
    pub fn new(
        updates_dir: impl Into<String>,
        pid: u32,
        http: &'a dyn HttpBackend,
        fs: &'a dyn FsBackend,
    ) -> Self {
        Self {
            updates_dir: updates_dir.into().replace('\\', "/"),
            pid,
            http,
            fs,
            token: None,
            token_origin: None,
            timeout_ms: 20_000,
            replace: None,
        }
    }

    fn build_headers(&self, url: &str, accept: &str, range_from: Option<u64>) -> BTreeMap<String, String> {
        let mut h = BTreeMap::new();
        h.insert("User-Agent".into(), "zinc-updater".into());
        h.insert("Accept".into(), accept.into());
        if let (Some(tok), Some(want_origin), Some(actual)) =
            (&self.token, &self.token_origin, url_origin(url))
            && actual.eq_ignore_ascii_case(want_origin)
        {
            h.insert("Authorization".into(), format!("Bearer {tok}"));
        }
        if let Some(from) = range_from
            && from > 0
        {
            h.insert("Range".into(), format!("bytes={from}-"));
        }
        h
    }
}

impl<'a> UpdateEnv for HttpUpdateEnv<'a> {
    fn updates_dir(&self) -> &str {
        &self.updates_dir
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn fetch_text(&self, url: &str, max_bytes: usize) -> Result<String, UpdateError> {
        assert_secure_url(url)?;
        let res = self
            .http
            .send(HttpRequest {
                method: "GET".into(),
                url: url.to_owned(),
                headers: self.build_headers(url, "application/json, application/octet-stream", None),
                body: None,
                timeout_ms: Some(self.timeout_ms),
            })
            .map_err(|e| UpdateError::new(UpdateErrorCode::Network, format!("network error: {e}")))?;
        if !(200..300).contains(&res.status) {
            return Err(UpdateError::new(
                UpdateErrorCode::Http,
                format!("the update feed answered {}", res.status),
            ));
        }
        if let Some(cl) = res
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            && cl > max_bytes
        {
            return Err(UpdateError::new(
                UpdateErrorCode::TooLarge,
                "the update manifest is too large",
            ));
        }
        if res.body.len() > max_bytes {
            return Err(UpdateError::new(
                UpdateErrorCode::TooLarge,
                "the update manifest is too large",
            ));
        }
        String::from_utf8(res.body)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Malformed, e.to_string()))
    }

    fn download(
        &self,
        url: &str,
        dest: &str,
        offset: u64,
        max_bytes: Option<u64>,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), UpdateError> {
        assert_secure_url(url)?;
        self.fs
            .create_dir_all(&self.updates_dir)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Network, e.to_string()))?;
        let mut from = offset;
        for _attempt in 0..2 {
            let res = self
                .http
                .send(HttpRequest {
                    method: "GET".into(),
                    url: url.to_owned(),
                    headers: self.build_headers(url, "application/octet-stream", Some(from)),
                    body: None,
                    timeout_ms: None,
                })
                .map_err(|e| {
                    UpdateError::new(UpdateErrorCode::Network, format!("network error: {e}"))
                })?;

            if res.status == 416 && from > 0 {
                let _ = self.fs.write_bytes(dest, &[]);
                from = 0;
                continue;
            }
            if !(200..300).contains(&res.status) {
                return Err(UpdateError::new(
                    UpdateErrorCode::Http,
                    format!("the installer download answered {}", res.status),
                ));
            }

            let mut resumed = from > 0 && res.status == 206;
            if resumed {
                let cr = res
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-range"))
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("");
                if parse_content_range_start(cr) != Some(from) {
                    resumed = false;
                }
            }
            if from > 0 && !resumed {
                from = 0;
            }

            let got_len = from + res.body.len() as u64;
            if let Some(cap) = max_bytes
                && got_len > cap
            {
                return Err(UpdateError::new(
                    UpdateErrorCode::TooLarge,
                    "the installer is larger than the update manifest says",
                ));
            }

            let mut combined = if from > 0 {
                self.fs.read_bytes(dest).unwrap_or_default()
            } else {
                Vec::new()
            };
            combined.extend_from_slice(&res.body);
            self.fs
                .write_bytes(dest, &combined)
                .map_err(|e| UpdateError::new(UpdateErrorCode::Network, e.to_string()))?;
            on_progress(got_len, got_len);
            return Ok(());
        }
        Ok(())
    }

    fn file_size(&self, path: &str) -> Option<u64> {
        if !self.fs.exists(path) {
            return None;
        }
        self.fs.file_size(path).ok()
    }

    fn sha256(&self, path: &str) -> Result<String, UpdateError> {
        let bytes = self
            .fs
            .read_bytes(path)
            .map_err(|e| UpdateError::new(UpdateErrorCode::HashMismatch, e.to_string()))?;
        let mut h = Sha256::new();
        h.update(&bytes);
        Ok(h.finalize_hex())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), UpdateError> {
        let bytes = self
            .fs
            .read_bytes(from)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        self.fs
            .write_bytes(to, &bytes)
            .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        let _ = self.fs.remove_file(from);
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), UpdateError> {
        if self.fs.exists(path) {
            self.fs
                .remove_file(path)
                .map_err(|e| UpdateError::new(UpdateErrorCode::Installer, e.to_string()))?;
        }
        Ok(())
    }

    fn list(&self, dir: &str) -> Vec<String> {
        self.fs.read_dir(dir).unwrap_or_default()
    }

    fn run_installer(&self, _file: &str, _args: &[String]) -> Result<(), UpdateError> {
        Err(UpdateError::new(
            UpdateErrorCode::Installer,
            "run_installer is not configured on HttpUpdateEnv",
        ))
    }

    fn exit(&self, _code: i32) {}

    fn replace(&self) -> Option<&dyn SelfReplace> {
        self.replace.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::manifest::{KeyPair, generate_test_keypair, sign_manifest_with_seed, UnsignedManifest};

    #[test]
    fn platforms_and_feed_urls() {
        assert_eq!(current_platform("win32", "x64"), Some(UpdatePlatform::WinX64));
        assert_eq!(current_platform("linux", "x64"), Some(UpdatePlatform::LinuxX64));
        assert_eq!(
            current_platform("darwin", "arm64"),
            Some(UpdatePlatform::DarwinArm64)
        );
        assert_eq!(current_platform("linux", "arm64"), None);
        assert_eq!(feed_file_name(UpdatePlatform::WinX64), "latest.json");
        assert_eq!(
            feed_file_name(UpdatePlatform::LinuxX64),
            "latest-linux-x64.json"
        );

        let gh = "https://github.com/o/zotero-next-releases/releases/latest/download/latest.json";
        assert_eq!(feed_url_for(gh, UpdatePlatform::WinX64), gh);
        assert_eq!(
            feed_url_for(gh, UpdatePlatform::LinuxX64),
            "https://github.com/o/zotero-next-releases/releases/latest/download/latest-linux-x64.json"
        );
        assert_eq!(
            feed_url_for("https://e.org/feed/latest.json?x=1", UpdatePlatform::DarwinArm64),
            "https://e.org/feed/latest-darwin-arm64.json?x=1"
        );
        assert_eq!(
            feed_url_for("https://e.org/latest-linux-x64.json", UpdatePlatform::LinuxX64),
            "https://e.org/latest-linux-x64.json"
        );
        assert_eq!(
            feed_url_for(
                "https://api.github.com/repos/o/r/releases/assets/123",
                UpdatePlatform::LinuxX64
            ),
            "https://api.github.com/repos/o/r/releases/assets/123"
        );
        assert_eq!(feed_url_for("not a url", UpdatePlatform::LinuxX64), "not a url");
        assert_eq!(manifest_platform(None), "win-x64");
        assert_eq!(manifest_platform(Some("linux-x64")), "linux-x64");
    }

    #[test]
    fn relaunch_env_and_mac_swap_script_quoting() {
        let mut env = BTreeMap::new();
        env.insert("APPIMAGE".into(), "/a/Z.AppImage".into());
        env.insert("APPDIR".into(), "/tmp/.mount_Zx".into());
        env.insert("ARGV0".into(), "z".into());
        env.insert("OWD".into(), "/home".into());
        env.insert("HOME".into(), "/home/a".into());
        env.insert(
            "LD_LIBRARY_PATH".into(),
            "/opt/lib:/usr/lib:/tmp/.mount_Zx/usr/lib/zinc/lib".into(),
        );
        let got = relaunch_env(&env);
        assert_eq!(
            got,
            BTreeMap::from([
                ("HOME".into(), "/home/a".into()),
                ("LD_LIBRARY_PATH".into(), "/opt/lib:/usr/lib".into()),
            ])
        );

        let mut only_mount = BTreeMap::new();
        only_mount.insert("APPDIR".into(), "/tmp/.mount_Zx".into());
        only_mount.insert(
            "LD_LIBRARY_PATH".into(),
            "/tmp/.mount_Zx/usr/lib/zinc/lib".into(),
        );
        assert!(relaunch_env(&only_mount).is_empty());

        let t = mac_swap_script(
            "/Users/o'neil/Apps/Zinc.app",
            "/x/new.app",
            "/x",
            "/l/apply.log",
            None,
        );
        assert!(t.contains(r"APP='/Users/o'\''neil/Apps/Zinc.app'"));
        assert!(t.starts_with("#!/bin/sh\n"));
    }

    #[test]
    fn detect_self_replace_variants() {
        let empty = BTreeMap::new();
        assert_eq!(
            detect_self_replace_kind("/u", "win32", "x64", &empty, None),
            None
        );
        let lin_man = detect_self_replace_kind("/u", "linux", "x64", &empty, None).unwrap();
        assert!(matches!(lin_man, DetectedSelfReplace::Manual { platform: UpdatePlatform::LinuxX64, .. }));

        let appimg_env = BTreeMap::from([("APPIMAGE".into(), "/home/a/Apps/Zinc.AppImage".into())]);
        let lin_app =
            detect_self_replace_kind("/u", "linux", "x64", &appimg_env, None).unwrap();
        assert_eq!(
            lin_app,
            DetectedSelfReplace::AppImage {
                appimage: "/home/a/Apps/Zinc.AppImage".into(),
                download_dir: "/home/a/Apps".into(),
            }
        );

        let mac_app = detect_self_replace_kind(
            "/u",
            "darwin",
            "arm64",
            &empty,
            Some("/Applications/Zinc.app/Contents/MacOS/zinc-gpui"),
        )
        .unwrap();
        assert!(matches!(
            mac_app,
            DetectedSelfReplace::MacApp {
                platform: UpdatePlatform::DarwinArm64,
                ..
            }
        ));

        let mac_man = detect_self_replace_kind(
            "/u",
            "darwin",
            "arm64",
            &empty,
            Some("/usr/local/bin/bun"),
        )
        .unwrap();
        assert!(matches!(mac_man, DetectedSelfReplace::Manual { .. }));
    }

    #[test]
    fn mac_app_replace_prepare_signs_and_writes_script() {
        use std::cell::RefCell;
        use std::collections::HashSet;

        struct MockOps {
            files: RefCell<BTreeMap<String, String>>,
            dirs: RefCell<HashSet<String>>,
            can_write: bool,
            verify_codes: RefCell<Vec<i32>>,
            calls: RefCell<Vec<String>>,
            spawned: RefCell<Vec<(String, Vec<String>)>>,
            bad_archive: bool,
        }

        impl ReplaceOps for MockOps {
            fn exists(&self, path: &str) -> bool {
                let p = path.replace('\\', "/");
                self.files.borrow().contains_key(&p) || self.dirs.borrow().contains(&p)
            }
            fn is_dir(&self, path: &str) -> bool {
                let p = path.replace('\\', "/");
                self.dirs.borrow().contains(&p)
            }
            fn can_write(&self, _path: &str) -> bool {
                self.can_write
            }
            fn chmod_exec(&self, _path: &str) -> CoreResult<()> {
                Ok(())
            }
            fn rename(&self, from: &str, to: &str) -> CoreResult<()> {
                let f = from.replace('\\', "/");
                let t = to.replace('\\', "/");
                let v = self.files.borrow_mut().remove(&f).unwrap();
                self.files.borrow_mut().insert(t, v);
                Ok(())
            }
            fn read_to_string(&self, path: &str) -> CoreResult<String> {
                let p = path.replace('\\', "/");
                self.files
                    .borrow()
                    .get(&p)
                    .cloned()
                    .ok_or_else(|| zn_base::error::CoreError::Io("ENOENT".into()))
            }
            fn write_string(&self, path: &str, contents: &str) -> CoreResult<()> {
                let p = path.replace('\\', "/");
                self.files.borrow_mut().insert(p, contents.to_owned());
                Ok(())
            }
            fn create_dir_all(&self, path: &str) -> CoreResult<()> {
                let p = path.replace('\\', "/");
                self.dirs.borrow_mut().insert(p);
                Ok(())
            }
            fn remove_dir_all(&self, path: &str) -> CoreResult<()> {
                let prefix = format!("{path}/");
                self.files
                    .borrow_mut()
                    .retain(|k, _| k != path && !k.starts_with(&prefix));
                self.dirs
                    .borrow_mut()
                    .retain(|k| k != path && !k.starts_with(&prefix));
                Ok(())
            }
            fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
                let norm = path.replace('\\', "/");
                let prefix = format!("{norm}/");
                let mut seen = HashSet::new();
                for k in self
                    .files
                    .borrow()
                    .keys()
                    .chain(self.dirs.borrow().iter())
                {
                    let kn = k.replace('\\', "/");
                    if let Some(rest) = kn.strip_prefix(&prefix)
                        && let Some(seg) = rest.split('/').next()
                        && !seg.is_empty()
                    {
                        seen.insert(seg.to_owned());
                    }
                }
                Ok(seen.into_iter().collect())
            }
            fn exec(&self, cmd: &str, args: &[&str]) -> i32 {
                let short = cmd.rsplit('/').next().unwrap_or(cmd);
                self.calls
                    .borrow_mut()
                    .push(format!("{short} {}", args.join(" ")));
                if short == "ditto" {
                    let stage = args[3].replace('\\', "/");
                    self.dirs.borrow_mut().insert(format!("{stage}/Zinc.app"));
                    self.dirs
                        .borrow_mut()
                        .insert(format!("{stage}/Zinc.app/Contents"));
                    self.dirs
                        .borrow_mut()
                        .insert(format!("{stage}/Zinc.app/Contents/MacOS"));
                    if !self.bad_archive {
                        self.files.borrow_mut().insert(
                            format!("{stage}/Zinc.app/Contents/MacOS/zinc-gpui"),
                            "new".into(),
                        );
                    } else {
                        self.files.borrow_mut().insert(
                            format!("{stage}/Zinc.app/Contents/MacOS/zotero-next-gpui"),
                            "stale".into(),
                        );
                    }
                    self.files.borrow_mut().insert(
                        format!("{stage}/Zinc.app/Contents/MacOS/libzn_pdf.dylib"),
                        "lib".into(),
                    );
                    return 0;
                }
                if short == "codesign" && args.first() == Some(&"--verify") {
                    let mut v = self.verify_codes.borrow_mut();
                    return if v.is_empty() { 0 } else { v.remove(0) };
                }
                0
            }
            fn spawn_detached(
                &self,
                cmd: &str,
                args: &[&str],
                _env: Option<&BTreeMap<String, String>>,
            ) {
                self.spawned.borrow_mut().push((
                    cmd.to_owned(),
                    args.iter().map(|s| (*s).to_owned()).collect(),
                ));
            }
        }

        let kp: KeyPair = generate_test_keypair([7u8; 32]);
        let m = sign_manifest_with_seed(
            &UnsignedManifest {
                version: "0.2.0".into(),
                released_at: "2026-12-01T09:00:00Z".into(),
                notes: "notes".into(),
                url: "https://example.org/Zinc.app.zip".into(),
                sha256: "ab".repeat(32),
                size: 100,
                min_version: None,
                platform: Some("darwin-arm64".into()),
            },
            &kp.seed,
        )
        .unwrap();

        let ops = MockOps {
            files: RefCell::new(BTreeMap::new()),
            dirs: RefCell::new(HashSet::new()),
            can_write: true,
            verify_codes: RefCell::new(vec![1, 0]),
            calls: RefCell::new(Vec::new()),
            spawned: RefCell::new(Vec::new()),
            bad_archive: false,
        };
        let mac = MacAppReplace::new(
            "/Applications/Zinc.app",
            "/updates",
            UpdatePlatform::DarwinArm64,
            ops,
        );
        assert_eq!(mac.manual_reason(), None);
        mac.prepare("/updates/z.zip", &m).unwrap();
        // Verify ad-hoc signing was triggered because first codesign --verify returned 1
        let calls = mac.ops.calls.borrow();
        assert!(calls.iter().any(|c| c.contains("--force --sign -") && c.contains("libzn_pdf.dylib")));
        assert!(calls.iter().any(|c| c.replace('\\', "/").contains("--force --sign - /Applications/.zinc-update/Zinc.app")));
        drop(calls);

        // Second prepare is cached by prepared.sha256
        let before = mac.ops.calls.borrow().len();
        mac.prepare("/updates/z.zip", &m).unwrap();
        assert_eq!(mac.ops.calls.borrow().len(), before);

        mac.apply("/updates/z.zip", true, 4242).unwrap();
        assert_eq!(mac.ops.spawned.borrow().len(), 1);
        assert_eq!(mac.ops.spawned.borrow()[0].1[1], "4242");
        assert_eq!(mac.ops.spawned.borrow()[0].1[2], "1");

        // Translocated copy -> manual_reason
        let mut trans = MacAppReplace::new(
            "/private/var/folders/x/AppTranslocation/1/Zinc.app",
            "/updates",
            UpdatePlatform::DarwinArm64,
            MockOps {
                files: RefCell::new(BTreeMap::new()),
                dirs: RefCell::new(HashSet::new()),
                can_write: true,
                verify_codes: RefCell::new(vec![0]),
                calls: RefCell::new(Vec::new()),
                spawned: RefCell::new(Vec::new()),
                bad_archive: false,
            },
        );
        assert!(trans.manual_reason().unwrap().contains("temporary read-only copy"));
        trans.app = "/Applications/Zinc.app".into();
        trans.ops.can_write = false;
        assert!(trans.manual_reason().unwrap().contains("cannot write"));

        // Archive containing only the stale `zotero-next-gpui` binary must be rejected.
        let stale = MacAppReplace::new(
            "/Applications/Zinc.app",
            "/updates-stale",
            UpdatePlatform::DarwinArm64,
            MockOps {
                files: RefCell::new(BTreeMap::new()),
                dirs: RefCell::new(HashSet::new()),
                can_write: true,
                verify_codes: RefCell::new(vec![0]),
                calls: RefCell::new(Vec::new()),
                spawned: RefCell::new(Vec::new()),
                bad_archive: true,
            },
        );
        let err = stale
            .prepare("/updates-stale/z.zip", &m)
            .expect_err("stale binary name must be rejected");
        assert_eq!(err.code, UpdateErrorCode::Installer);
        assert!(
            err.message.contains("Contents/MacOS/zinc-gpui"),
            "unexpected error: {err}"
        );
    }
}
