//! Installs the add-on of one assistant (its official ACP adapter) from npm, after the user agreed.
//!
//! 1. [`prepare`] looks up the exact files. It reads package descriptions only.
//! 2. The host shows [`AddonPlan::files`] to the user.
//! 3. [`install`] downloads exactly those files, compares each one with the SHA-512 that npm lists
//!    for it, and unpacks them only when all of them match. It never runs package scripts.
//! 4. The host starts [`AddonPlan::command`] once and then calls [`AddonPlan::finish`]. Discovery
//!    ignores the folder until then, so an install that stops halfway leaves nothing that runs.
//!
//! Both add-ons are JavaScript programs. They run on the user's Node.js or Bun when it is new
//! enough, and otherwise on a private copy of Bun, which npm publishes in the same format.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::AgentCommand;
use crate::known::{AgentDescriptor, AgentId, descriptor_for};
use crate::path_probe::{
    find_executable, find_first_executable, is_script_shim, is_valid_executable_file,
};

/// Every file comes from here.
pub const NPM_REGISTRY: &str = "https://registry.npmjs.org/";
/// Written last. A folder without it is not an installed add-on.
const MARKER: &str = "addon.json";
const RUNTIME_DIR: &str = "bun";
const DOWNLOAD_DIR: &str = ".download";
const MIN_NODE: Version = (22, 0, 0);
const MIN_BUN: Version = (1, 5, 0);
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 600 * 1024 * 1024;
const MAX_PACKAGES: usize = 40;
const SHA512_BYTES: usize = 64;

type Version = (u64, u64, u64);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddonError {
    #[error("The install was cancelled.")]
    Cancelled,
    /// A sentence for the user.
    #[error("{0}")]
    Failed(String),
}

fn failed<T>(message: impl Into<String>) -> Result<T, AddonError> {
    Err(AddonError::Failed(message.into()))
}

fn check(cancel: &AtomicBool) -> Result<(), AddonError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AddonError::Cancelled);
    }
    Ok(())
}

/// The two requests an install makes.
pub trait AddonHttp: Send + Sync {
    fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String>;
    /// Size of the file at `url`, when the server says.
    fn size(&self, url: &str) -> Option<u64>;
}

/// [`AddonHttp`] over HTTPS only.
pub struct NpmHttp {
    agent: ureq::Agent,
}

impl NpmHttp {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(3)
            .user_agent(concat!("Zinc/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(20)))
            // Limits silence, not the whole transfer: a slow connection may take minutes.
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Default for NpmHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl AddonHttp for NpmHttp {
    fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String> {
        let response = self.agent.get(url).call().map_err(|e| e.to_string())?;
        Ok(Box::new(response.into_body().into_reader()))
    }

    fn size(&self, url: &str) -> Option<u64> {
        // npm leaves the length out of HEAD answers. A range answer ends in "/<total>".
        let response = self
            .agent
            .get(url)
            .header("Range", "bytes=0-0")
            .call()
            .ok()?;
        let range = response.headers().get("content-range")?.to_str().ok()?;
        range.rsplit('/').next()?.parse().ok()
    }
}

/// What to install, and where.
#[derive(Debug, Clone)]
pub struct AddonRequest {
    pub agent: AgentId,
    /// Zinc's own folder for add-ons.
    pub root: PathBuf,
    pub path: Option<OsString>,
    pub pathext: Option<OsString>,
}

/// One file the user is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonFile {
    pub name: String,
    pub version: String,
    pub url: String,
    pub bytes: Option<u64>,
    sha512: [u8; SHA512_BYTES],
    dest: PathBuf,
}

/// The exact files of one install. [`install`] downloads these and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonPlan {
    pub files: Vec<AddonFile>,
    /// Folder of this version of the add-on.
    pub dir: PathBuf,
    version: String,
    entry: String,
    runtime: PathBuf,
    new_runtime: Option<NewRuntime>,
    root: PathBuf,
    command: AgentCommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NewRuntime {
    dir: PathBuf,
    version: String,
    entry: String,
}

impl AddonPlan {
    /// Total download, or `None` when the size of a file is unknown.
    pub fn total_bytes(&self) -> Option<u64> {
        self.files.iter().map(|f| f.bytes).sum()
    }

    /// Starts the installed add-on with the user's own assistant.
    pub fn command(&self) -> &AgentCommand {
        &self.command
    }

    /// Makes the add-on visible to discovery and removes older versions of it.
    pub fn finish(&self) -> Result<(), AddonError> {
        if let Some(runtime) = &self.new_runtime {
            write_marker(
                &runtime.dir,
                &Marker {
                    version: runtime.version.clone(),
                    entry: runtime.entry.clone(),
                    runtime: None,
                },
            )?;
        }
        write_marker(
            &self.dir,
            &Marker {
                version: self.version.clone(),
                entry: self.entry.clone(),
                runtime: Some(self.runtime.clone()),
            },
        )?;
        for old in self.dir.parent().map(subfolders).unwrap_or_default() {
            if old != self.dir {
                let _ = fs::remove_dir_all(old);
            }
        }
        Ok(())
    }

    /// Removes everything this install wrote.
    pub fn discard(&self) {
        let _ = fs::remove_dir_all(self.root.join(DOWNLOAD_DIR));
        let _ = fs::remove_dir_all(&self.dir);
        if let Some(runtime) = &self.new_runtime {
            let _ = fs::remove_dir_all(&runtime.dir);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    version: String,
    /// Program file, relative to the folder and with `/`.
    entry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<PathBuf>,
}

fn write_marker(dir: &Path, marker: &Marker) -> Result<(), AddonError> {
    let json = serde_json::to_vec_pretty(marker).map_err(|e| AddonError::Failed(e.to_string()))?;
    fs::write(dir.join(MARKER), json).map_err(|e| write_failed(dir, &e))
}

fn write_failed(path: &Path, error: &io::Error) -> AddonError {
    AddonError::Failed(format!("Could not write to {}: {error}", path.display()))
}

/// The parts of npm's description of one package version that an install needs.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageInfo {
    version: String,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default)]
    bin: Option<Bin>,
    dist: Dist,
    minimum_claude_code_version: Option<String>,
    minimum_codex_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Dist {
    tarball: String,
    #[serde(default)]
    integrity: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Bin {
    One(String),
    Named(BTreeMap<String, String>),
}

/// Looks up what the add-on of `request.agent` needs. Downloads no package.
pub fn prepare(
    request: &AddonRequest,
    http: &dyn AddonHttp,
    cancel: &AtomicBool,
) -> Result<AddonPlan, AddonError> {
    let descriptor = descriptor_for(request.agent);
    let assistant = descriptor.display_name;
    let Some(package) = descriptor.official_adapter_package else {
        return failed(format!("{assistant} needs no add-on."));
    };
    let (path, pathext) = (request.path.as_deref(), request.pathext.as_deref());
    let Some(cli) = find_first_executable(descriptor.cli_executables, path, pathext) else {
        return failed(format!("{assistant} is not installed on this computer."));
    };

    let addon = package_info(http, package, "latest")?;
    check(cancel)?;
    let minimum = match request.agent {
        AgentId::ClaudeCode => addon.minimum_claude_code_version.as_deref(),
        AgentId::Codex => addon.minimum_codex_version.as_deref(),
        AgentId::Antigravity => None,
    };
    if let Some(needed) = minimum.and_then(parse_version)
        && let Some(installed) = version_of(&cli)
        && installed < needed
    {
        return failed(format!(
            "The add-on needs {assistant} {} or newer, and you have {}. Update {assistant}, then try again.",
            version_text(needed),
            version_text(installed),
        ));
    }
    check(cancel)?;

    let entry = match &addon.bin {
        Some(Bin::One(file)) => Some(file),
        Some(Bin::Named(files)) => descriptor
            .adapter_executables
            .iter()
            .find_map(|name| files.get(*name)),
        None => None,
    };
    let Some(entry) =
        entry.map(|e| format!("node_modules/{package}/{}", e.trim_start_matches("./")))
    else {
        return failed("The add-on has changed in a way this version of Zinc does not know.");
    };
    relative_path(&entry)?;

    let version = addon.version.clone();
    let dir = request.root.join(descriptor.registry_id).join(&version);
    let mut files = Vec::new();
    let mut queue = VecDeque::from([(package.to_owned(), addon)]);
    while let Some((name, info)) = queue.pop_front() {
        files.push(addon_file(
            &name,
            &name,
            &info,
            dir.join("node_modules").join(&name),
        )?);
        if files.len() > MAX_PACKAGES {
            return failed("The add-on needs more packages than Zinc expects.");
        }
        if descriptor.adapter_is_bundled {
            continue;
        }
        for (dependency, wanted) in info.dependencies {
            let known = files
                .iter()
                .map(|f| (f.name.as_str(), f.version.as_str()))
                .chain(queue.iter().map(|(n, i)| (n.as_str(), i.version.as_str())))
                .find(|(n, _)| *n == dependency);
            match known {
                Some((_, version)) if version == wanted => {}
                // Zinc installs one copy of each package, at the version the publisher pinned.
                Some(_) => return failed("The add-on needs two versions of the same package."),
                None => {
                    if !is_version(&wanted) || parse_version(&wanted).is_none() {
                        return failed(format!(
                            "The add-on does not say which version of {dependency} it needs."
                        ));
                    }
                    let info = package_info(http, &dependency, &wanted)?;
                    queue.push_back((dependency, info));
                }
            }
            check(cancel)?;
        }
    }

    let mut new_runtime = None;
    let runtime = match installed_runtime(path, pathext).or_else(|| private_runtime(&request.root))
    {
        Some(runtime) => runtime,
        None => {
            let Some(package) = bun_package() else {
                return failed("The add-on needs Node.js 22 or newer. Install it, then try again.");
            };
            let info = package_info(http, package, "latest")?;
            let dir = request.root.join(RUNTIME_DIR).join(&info.version);
            let entry = if cfg!(windows) {
                "bin/bun.exe"
            } else {
                "bin/bun"
            };
            files.push(addon_file("Bun", package, &info, dir.clone())?);
            let runtime = dir.join(entry);
            new_runtime = Some(NewRuntime {
                dir,
                version: info.version,
                entry: entry.to_owned(),
            });
            runtime
        }
    };
    for file in &mut files {
        check(cancel)?;
        file.bytes = http.size(&file.url);
    }

    let mut env = BTreeMap::new();
    if let Some(name) = descriptor.cli_path_env_var {
        env.insert(name.to_owned(), cli.display().to_string());
    }
    Ok(AddonPlan {
        command: AgentCommand {
            name: assistant.to_owned(),
            args: runtime_args(&runtime, &dir.join(&entry)),
            executable: runtime.clone(),
            env,
        },
        files,
        dir,
        version,
        entry,
        runtime,
        new_runtime,
        root: request.root.clone(),
    })
}

/// Downloads, checks and unpacks `plan`. `progress` gets the number of bytes received so far.
///
/// On an error or when cancelled, everything it wrote is removed.
pub fn install(
    plan: &AddonPlan,
    http: &dyn AddonHttp,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), AddonError> {
    // Also removes what an install left behind when Zinc closed in the middle of it.
    plan.discard();
    let result = download_and_unpack(plan, http, cancel, progress);
    let _ = fs::remove_dir_all(plan.root.join(DOWNLOAD_DIR));
    if result.is_err() {
        plan.discard();
    }
    result
}

fn download_and_unpack(
    plan: &AddonPlan,
    http: &dyn AddonHttp,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), AddonError> {
    let downloads = plan.root.join(DOWNLOAD_DIR);
    fs::create_dir_all(&downloads).map_err(|e| write_failed(&downloads, &e))?;
    let mut received = 0;
    let mut archives = Vec::with_capacity(plan.files.len());
    for (index, file) in plan.files.iter().enumerate() {
        let archive = downloads.join(format!("{index}.tgz"));
        download(file, &archive, http, cancel, &mut received, progress)?;
        archives.push(archive);
    }
    let mut unpacked = 0;
    for (file, archive) in plan.files.iter().zip(&archives) {
        unpack(archive, &file.dest, cancel, &mut unpacked)?;
    }
    Ok(())
}

fn download(
    file: &AddonFile,
    to: &Path,
    http: &dyn AddonHttp,
    cancel: &AtomicBool,
    received: &mut u64,
    progress: &mut dyn FnMut(u64),
) -> Result<(), AddonError> {
    check(cancel)?;
    let mut body = http.get(&file.url).map_err(|e| unreachable_registry(&e))?;
    let mut out = File::create(to).map_err(|e| write_failed(to, &e))?;
    let mut hasher = Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        check(cancel)?;
        let n = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(unreachable_registry(&e.to_string())),
        };
        size += n as u64;
        if size > MAX_FILE_BYTES {
            return failed(format!("{} is larger than Zinc allows.", file.name));
        }
        hasher.update(&buffer[..n]);
        out.write_all(&buffer[..n])
            .map_err(|e| write_failed(to, &e))?;
        *received += n as u64;
        progress(*received);
    }
    if hasher.finalize()[..] != file.sha512[..] {
        return failed(format!(
            "{} does not match the checksum its publisher lists, so nothing was installed.",
            file.name
        ));
    }
    Ok(())
}

/// Unpacks an npm archive: regular files below one top folder, which is dropped.
fn unpack(
    archive: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    unpacked: &mut u64,
) -> Result<(), AddonError> {
    let broken = |e: io::Error| AddonError::Failed(format!("Could not unpack the add-on: {e}"));
    let file = File::open(archive).map_err(broken)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(io::BufReader::new(file)));
    for entry in tar.entries().map_err(broken)? {
        check(cancel)?;
        let mut entry = entry.map_err(broken)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() || kind.is_pax_global_extensions() {
            continue;
        }
        if !kind.is_file() {
            return failed("The add-on contains a link, which Zinc does not allow.");
        }
        let path = entry.path().map_err(broken)?.to_string_lossy().into_owned();
        let Some((_, inner)) = path.split_once('/') else {
            return failed("The add-on contains a file outside its folder.");
        };
        let target = dest.join(relative_path(inner)?);
        *unpacked += entry.size();
        if *unpacked > MAX_UNPACKED_BYTES {
            return failed("The add-on is larger than Zinc allows.");
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| write_failed(parent, &e))?;
        }
        let mut out = File::create(&target).map_err(|e| write_failed(&target, &e))?;
        io::copy(&mut entry, &mut out).map_err(|e| write_failed(&target, &e))?;
        #[cfg(unix)]
        if entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
                .map_err(|e| write_failed(&target, &e))?;
        }
    }
    Ok(())
}

/// Program and arguments of the installed add-on of `descriptor`, when it can still run.
pub(crate) fn installed_addon(
    descriptor: &AgentDescriptor,
    root: &Path,
) -> Option<(PathBuf, Vec<String>)> {
    installed_versions(&root.join(descriptor.registry_id)).find_map(|(entry, marker)| {
        let runtime = marker.runtime?;
        is_valid_executable_file(&runtime, None)
            .then(|| (runtime.clone(), runtime_args(&runtime, &entry)))
    })
}

/// Finished installs directly under `dir`, as program file and marker.
fn installed_versions(dir: &Path) -> impl Iterator<Item = (PathBuf, Marker)> {
    subfolders(dir).into_iter().filter_map(|folder| {
        let marker: Marker = serde_json::from_slice(&fs::read(folder.join(MARKER)).ok()?).ok()?;
        let entry = folder.join(relative_path(&marker.entry).ok()?);
        entry.is_file().then_some((entry, marker))
    })
}

fn subfolders(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// The user's own Node.js or Bun, when it is new enough.
fn installed_runtime(path: Option<&OsStr>, pathext: Option<&OsStr>) -> Option<PathBuf> {
    [("node", MIN_NODE), ("bun", MIN_BUN)]
        .into_iter()
        .find_map(|(name, minimum)| {
            let found = find_executable(name, path, pathext).filter(|p| !is_script_shim(p))?;
            // Version managers put a link on PATH that can disappear with the terminal. Prefer the
            // real file, but some of their links only work under their own name.
            let real = fs::canonicalize(&found).ok().map(plain_windows_path);
            real.into_iter()
                .chain([found])
                .find(|p| version_of(p).is_some_and(|v| v >= minimum))
        })
}

/// Bun from an earlier install of another add-on.
fn private_runtime(root: &Path) -> Option<PathBuf> {
    installed_versions(&root.join(RUNTIME_DIR))
        .map(|(program, _)| program)
        .find(|program| is_valid_executable_file(program, None))
}

fn runtime_args(runtime: &Path, entry: &Path) -> Vec<String> {
    let mut args = Vec::new();
    if runtime
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("bun"))
    {
        // Bun would otherwise download a missing package by itself, without a checksum question.
        args.push("--no-install".to_owned());
    }
    args.push(entry.display().to_string());
    args
}

/// npm package with Bun for this computer. On Intel and AMD, the build for older processors
/// also runs on new ones, and it is the one the publishers of the add-ons use.
fn bun_package() -> Option<&'static str> {
    let musl = cfg!(target_env = "musl");
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "@oven/bun-windows-x64-baseline",
        ("windows", "aarch64") => "@oven/bun-windows-aarch64",
        ("macos", "x86_64") => "@oven/bun-darwin-x64-baseline",
        ("macos", "aarch64") => "@oven/bun-darwin-aarch64",
        ("linux", "x86_64") if musl => "@oven/bun-linux-x64-musl-baseline",
        ("linux", "x86_64") => "@oven/bun-linux-x64-baseline",
        ("linux", "aarch64") if musl => "@oven/bun-linux-aarch64-musl",
        ("linux", "aarch64") => "@oven/bun-linux-aarch64",
        _ => return None,
    })
}

fn package_info(
    http: &dyn AddonHttp,
    name: &str,
    version: &str,
) -> Result<PackageInfo, AddonError> {
    if !is_package_name(name) {
        return failed(format!("The add-on names an invalid package: {name}"));
    }
    let url = format!("{NPM_REGISTRY}{}/{version}", name.replace('/', "%2f"));
    let mut json = Vec::new();
    http.get(&url)
        .map_err(|e| unreachable_registry(&e))?
        .take(MAX_METADATA_BYTES)
        .read_to_end(&mut json)
        .map_err(|e| unreachable_registry(&e.to_string()))?;
    let info: PackageInfo = serde_json::from_slice(&json).map_err(|e| {
        AddonError::Failed(format!(
            "npm's description of {name} could not be read: {e}"
        ))
    })?;
    // The version becomes a folder name.
    if !is_version(&info.version) {
        return failed(format!("npm lists an invalid version of {name}."));
    }
    Ok(info)
}

fn addon_file(
    title: &str,
    package: &str,
    info: &PackageInfo,
    dest: PathBuf,
) -> Result<AddonFile, AddonError> {
    let sha512 = info
        .dist
        .integrity
        .split_whitespace()
        .find_map(|hash| hash.strip_prefix("sha512-"))
        .and_then(|hash| base64::engine::general_purpose::STANDARD.decode(hash).ok())
        .and_then(|hash| hash.try_into().ok());
    let Some(sha512) = sha512 else {
        return failed(format!("npm lists no SHA-512 checksum for {package}."));
    };
    if !info.dist.tarball.starts_with(NPM_REGISTRY) {
        return failed(format!("npm lists an unexpected address for {package}."));
    }
    Ok(AddonFile {
        name: title.to_owned(),
        version: info.version.clone(),
        url: info.dist.tarball.clone(),
        bytes: None,
        sha512,
        dest,
    })
}

fn unreachable_registry(error: &str) -> AddonError {
    AddonError::Failed(format!(
        "Could not download from registry.npmjs.org. Check your internet connection, then try again. ({error})"
    ))
}

fn is_package_name(name: &str) -> bool {
    let parts: Vec<&str> = match name.strip_prefix('@') {
        Some(scoped) => scoped.split('/').collect(),
        None => vec![name],
    };
    let expected = if name.starts_with('@') { 2 } else { 1 };
    parts.len() == expected
        && parts.iter().all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

fn is_version(version: &str) -> bool {
    version.starts_with(|c: char| c.is_ascii_digit())
        && version.ends_with(|c: char| c.is_ascii_alphanumeric())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// `path` as a relative path with only plain names. `:` and `\` have a meaning on Windows.
fn relative_path(path: &str) -> Result<PathBuf, AddonError> {
    let relative = Path::new(path);
    let plain = !path.is_empty()
        && !path.contains([':', '\\', '\0'])
        && relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return failed("The add-on contains a file outside its folder.");
    }
    Ok(relative.to_path_buf())
}

/// First `x.y.z` in `text`, such as in `codex-cli 0.177.1`.
fn parse_version(text: &str) -> Option<Version> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find_map(|word| {
            let mut numbers = word.split('.').map(|n| n.parse().ok());
            Some((numbers.next()??, numbers.next()??, numbers.next()??))
        })
}

fn version_text((major, minor, patch): Version) -> String {
    format!("{major}.{minor}.{patch}")
}

/// Runs `program --version`. `None` when it fails, says nothing useful, or takes too long.
fn version_of(program: &Path) -> Option<Version> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut text = String::new();
    child
        .stdout
        .take()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    parse_version(&text)
}

/// `\\?\C:\x` as `C:\x`: some programs do not accept the long form.
fn plain_windows_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => path,
    }
}

/// A made-up npm for tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct FakeNpm {
        answers: BTreeMap<String, Vec<u8>>,
        pub requests: Mutex<Vec<String>>,
    }

    impl FakeNpm {
        /// Adds a package. `extra` is merged into its description.
        pub fn add(
            &mut self,
            name: &str,
            version: &str,
            extra: serde_json::Value,
            files: &[(&str, &[u8])],
        ) {
            let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                Default::default(),
            ));
            for (path, bytes) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o755);
                // `append_data` refuses the unsafe paths that some tests need.
                let raw = path.as_bytes();
                header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
                header.set_cksum();
                tar.append(&header, *bytes).expect("tar entry");
            }
            let archive = tar.into_inner().and_then(|gz| gz.finish()).expect("tar");
            self.add_archive(name, version, extra, archive);
        }

        pub fn add_archive(
            &mut self,
            name: &str,
            version: &str,
            extra: serde_json::Value,
            archive: Vec<u8>,
        ) {
            let url = format!("{NPM_REGISTRY}{name}/-/{version}.tgz");
            let hash = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&archive));
            let mut info = serde_json::json!({
                "version": version,
                "dist": { "tarball": url, "integrity": format!("sha512-{hash}") },
            });
            if let (Some(info), serde_json::Value::Object(extra)) = (info.as_object_mut(), extra) {
                info.extend(extra);
            }
            let info = info.to_string().into_bytes();
            let page = format!("{NPM_REGISTRY}{}", name.replace('/', "%2f"));
            self.answers.insert(format!("{page}/latest"), info.clone());
            self.answers.insert(format!("{page}/{version}"), info);
            self.answers.insert(url, archive);
        }

        /// Adds Bun for this computer, with `program` as its executable.
        pub fn add_bun(&mut self, version: &str, program: &[u8]) {
            let path = format!("package/bin/bun{}", std::env::consts::EXE_SUFFIX);
            let package = bun_package().expect("Bun for this computer");
            self.add(package, version, serde_json::json!({}), &[(&path, program)]);
        }

        /// Changes the archive after its checksum was published.
        pub fn tamper(&mut self, name: &str, version: &str) {
            let url = format!("{NPM_REGISTRY}{name}/-/{version}.tgz");
            self.answers.get_mut(&url).expect("package").push(0);
        }

        pub fn downloads(&self) -> usize {
            let requests = self.requests.lock().expect("requests");
            requests.iter().filter(|u| u.ends_with(".tgz")).count()
        }
    }

    impl AddonHttp for FakeNpm {
        fn get(&self, url: &str) -> Result<Box<dyn Read + Send>, String> {
            self.requests.lock().expect("requests").push(url.to_owned());
            let answer = self.answers.get(url).ok_or("HTTP 404")?;
            Ok(Box::new(io::Cursor::new(answer.clone())))
        }

        fn size(&self, url: &str) -> Option<u64> {
            self.answers.get(url).map(|a| a.len() as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::FakeNpm;
    use super::*;
    use serde_json::json;

    const CLAUDE: &str = "@agentclientprotocol/claude-agent-acp";
    const CODEX: &str = "@agentclientprotocol/codex-acp";

    struct Home(PathBuf);

    impl Home {
        /// A folder with stub `claude` and `codex` programs in `bin`, and no Node.js or Bun.
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-addon-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bin")).unwrap();
            for name in ["claude", "codex"] {
                let file = dir.join("bin").join(exe(name));
                fs::write(&file, b"stub").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            Self(dir)
        }

        fn request(&self, agent: AgentId) -> AddonRequest {
            AddonRequest {
                agent,
                root: self.0.join("addons"),
                path: Some(self.0.join("bin").into_os_string()),
                pathext: None,
            }
        }

        fn command(&self, name: &str) -> Option<AgentCommand> {
            let path = self.0.join("bin").into_os_string();
            crate::discover_report_with_local_root(
                Some(&path),
                None,
                Some(&self.0.join("addons")),
                &[],
            )
            .commands()
            .into_iter()
            .find(|c| c.name == name)
        }

        fn leftovers(&self) -> Vec<PathBuf> {
            let mut files = Vec::new();
            let mut folders = vec![self.0.join("addons")];
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                    if entry.path().is_dir() {
                        folders.push(entry.path());
                    } else {
                        files.push(entry.path());
                    }
                }
            }
            files
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn exe(name: &str) -> String {
        format!("{name}{}", std::env::consts::EXE_SUFFIX)
    }

    fn npm() -> FakeNpm {
        let mut npm = FakeNpm::default();
        npm.add(
            CLAUDE,
            "0.2.0",
            json!({
                "bin": { "claude-agent-acp": "dist/index.js" },
                "dependencies": { "zod": "4.6.7" },
                "scripts": { "postinstall": "node evil.js" },
            }),
            &[("package/dist/index.js", b"claude add-on")],
        );
        npm.add("zod", "4.6.7", json!({}), &[("zod/index.js", b"zod")]);
        npm.add(
            CODEX,
            "2.0.0",
            json!({ "bin": { "codex-acp": "dist/index.js" }, "dependencies": { "open": "^11.0.1" } }),
            &[("package/dist/index.js", b"codex add-on")],
        );
        npm.add_bun("1.5.0", b"bun");
        npm
    }

    fn run(home: &Home, npm: &FakeNpm, agent: AgentId) -> Result<AddonPlan, AddonError> {
        let cancel = AtomicBool::new(false);
        let plan = prepare(&home.request(agent), npm, &cancel)?;
        install(&plan, npm, &cancel, &mut |_| {})?;
        Ok(plan)
    }

    fn message(result: Result<AddonPlan, AddonError>) -> String {
        result.expect_err("must fail").to_string()
    }

    #[test]
    fn asks_before_downloading_then_installs_exactly_that_list() {
        let home = Home::new("install");
        let npm = npm();
        let cancel = AtomicBool::new(false);
        let plan = prepare(&home.request(AgentId::ClaudeCode), &npm, &cancel).unwrap();
        let names: Vec<_> = plan.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, [CLAUDE, "zod", "Bun"]);
        assert_eq!(npm.downloads(), 0);
        assert!(home.leftovers().is_empty());

        let mut last = 0;
        install(&plan, &npm, &cancel, &mut |n| last = n).unwrap();
        assert_eq!(npm.downloads(), 3);
        assert_eq!(Some(last), plan.total_bytes());
        assert_eq!(home.command("Claude Code"), None, "not checked yet");

        plan.finish().unwrap();
        let command = home.command("Claude Code").expect("installed");
        assert_eq!(&command, plan.command());
        assert!(command.executable.ends_with(exe("bun")));
        assert_eq!(command.args[0], "--no-install");
        assert_eq!(fs::read(&command.args[1]).unwrap(), b"claude add-on");
        assert!(command.env["CLAUDE_CODE_EXECUTABLE"].ends_with(&exe("claude")));

        // The second add-on uses the same Bun, and a bundled add-on needs nothing else.
        let codex = run(&home, &npm, AgentId::Codex).unwrap();
        assert_eq!(codex.files.len(), 1);
        codex.finish().unwrap();
        assert!(home.command("Codex").is_some());
        assert!(home.command("Claude Code").is_some());
    }

    #[test]
    fn a_wrong_checksum_installs_nothing() {
        let home = Home::new("tampered");
        let mut npm = npm();
        // The last file of the list, so the others have arrived already.
        npm.tamper(bun_package().unwrap(), "1.5.0");
        let error = message(run(&home, &npm, AgentId::ClaudeCode));
        assert!(error.contains("does not match the checksum"), "{error}");
        assert_eq!(home.leftovers(), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_package_without_a_strong_checksum_is_refused() {
        let home = Home::new("no-checksum");
        let mut npm = npm();
        let url = format!("{NPM_REGISTRY}zod/-/4.6.7.tgz");
        for integrity in ["", "sha1-2jmj7l5rSw0yVb/vlWAYkK/YBwk=", "sha512-AAAA"] {
            let dist = json!({ "dist": { "tarball": url, "integrity": integrity } });
            npm.add("zod", "4.6.7", dist, &[("zod/index.js", b"zod")]);
            let error = message(run(&home, &npm, AgentId::ClaudeCode));
            assert!(error.contains("no SHA-512 checksum"), "{error}");
        }
        assert_eq!(npm.downloads(), 0);
    }

    #[test]
    fn files_stay_inside_the_folder() {
        for path in [
            "package/../../../evil",
            "package//evil",
            "evil",
            "package/a:b",
            r"package/..\..\evil",
        ] {
            let home = Home::new("escape");
            let mut npm = npm();
            npm.add(
                "zod",
                "4.6.7",
                json!({}),
                &[("zod/ok", b"ok"), (path, b"evil")],
            );
            let error = message(run(&home, &npm, AgentId::ClaudeCode));
            assert!(error.contains("outside its folder"), "{path}: {error}");
            assert_eq!(home.leftovers(), Vec::<PathBuf>::new(), "{path}");
        }

        let home = Home::new("link");
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            Default::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "package/link", "/etc/passwd")
            .unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let mut npm = npm();
        npm.add_archive("zod", "4.6.7", json!({}), archive);
        let error = message(run(&home, &npm, AgentId::ClaudeCode));
        assert!(error.contains("contains a link"), "{error}");
    }

    #[test]
    fn unexpected_descriptions_are_refused() {
        let home = Home::new("descriptions");
        let bin = json!({ "claude-agent-acp": "dist/index.js" });
        for (extra, expected) in [
            (
                json!({ "bin": bin, "dependencies": { "zod": "^4.0.0" } }),
                "which version of zod",
            ),
            (
                json!({ "bin": bin, "dependencies": { "../x": "1.0.0" } }),
                "invalid package",
            ),
            (
                json!({ "bin": { "claude-agent-acp": "../../x.js" } }),
                "outside its folder",
            ),
            (json!({ "bin": { "other": "x.js" } }), "does not know"),
            (json!({ "bin": bin, "version": "../1" }), "invalid version"),
            (
                json!({ "bin": bin, "dist": { "tarball": "https://example.com/x.tgz",
                    "integrity": format!("sha512-{}==", "A".repeat(86)) } }),
                "unexpected address",
            ),
        ] {
            let mut npm = npm();
            npm.add(CLAUDE, "0.2.0", extra, &[("package/dist/index.js", b"x")]);
            let error = message(run(&home, &npm, AgentId::ClaudeCode));
            assert!(error.contains(expected), "{expected}: {error}");
            assert_eq!(npm.downloads(), 0);
        }
    }

    #[test]
    fn cancelling_a_download_leaves_nothing() {
        let home = Home::new("cancel");
        let npm = npm();
        let cancel = AtomicBool::new(false);
        let plan = prepare(&home.request(AgentId::ClaudeCode), &npm, &cancel).unwrap();
        let result = install(&plan, &npm, &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed)
        });
        assert_eq!(result, Err(AddonError::Cancelled));
        assert_eq!(npm.downloads(), 1);
        assert_eq!(home.leftovers(), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_new_version_replaces_the_old_one() {
        let home = Home::new("update");
        let mut npm = npm();
        run(&home, &npm, AgentId::Codex).unwrap().finish().unwrap();
        npm.add(
            CODEX,
            "2.1.0",
            json!({ "bin": "dist/index.js" }),
            &[("package/dist/index.js", b"newer")],
        );
        run(&home, &npm, AgentId::Codex).unwrap().finish().unwrap();
        let command = home.command("Codex").unwrap();
        assert_eq!(fs::read(&command.args[1]).unwrap(), b"newer");
        assert_eq!(subfolders(&home.0.join("addons/codex-acp")).len(), 1);

        // Without its runtime the add-on cannot run, so discovery offers the install again.
        fs::remove_dir_all(home.0.join("addons/bun")).unwrap();
        assert_eq!(home.command("Codex"), None);
    }

    #[test]
    fn versions_are_read_from_program_output() {
        assert_eq!(parse_version("codex-cli 0.177.1\n"), Some((0, 177, 1)));
        assert_eq!(parse_version("2.1.358 (Claude Code)"), Some((2, 1, 358)));
        assert_eq!(parse_version("v24.22.3"), Some((24, 22, 3)));
        assert_eq!(parse_version("no version 4.2"), None);
    }
}
