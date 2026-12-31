//! Public ACP Registry catalog: fetching, parsing, installing, discovering, and removing
//! user-added assistants.
//!
//! - [`fetch`] downloads [`REGISTRY_URL`] (max 4 MB, HTTPS only) only when the user opens the list.
//! - [`parse_registry`] skips broken entries rather than failing the whole catalog, and leaves out
//!   `gemini`, entries whose name says legacy, and the built-in assistants in [`KNOWN_AGENTS`].
//! - [`prepare_entry`] reuses [`AddonPlan`] so the consent screen lists every download before
//!   anything is written. Found-on-PATH assistants require no download.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::Deserialize;

use crate::addon::{
    AddonError, AddonFile, AddonHttp, AddonPlan, ArchiveFormat, Bin, FileSource, NPM_REGISTRY,
    NewRuntime, RUNTIME_DIR, addon_file, bun_package, check, failed, installed_bun_runtime,
    is_package_name, is_version, package_info, private_runtime, read_marker, relative_path,
    runtime_args, subfolders, write_failed,
};
use crate::known::{AgentAvailability, AgentStatus, KNOWN_AGENTS};
use crate::path_probe::{find_executable, find_first_executable, is_script_shim, is_valid_executable_file};
use crate::AgentCommand;

/// Official public ACP Registry index.
pub const REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

const MAX_REGISTRY_BYTES: u64 = 4 * 1024 * 1024;
const SHA256_BYTES: usize = 32;
const NO_CHECKSUM_REASON: &str = "Its publisher gives no checksum, so Zinc does not install it.";
const UVX_REASON: &str = "It needs Python tools that Zinc does not install.";
const UNSUPPORTED_ARCHIVE_REASON: &str =
    "This archive format is not supported on this computer yet.";
const NO_PLATFORM_REASON: &str = "No download is available for this computer.";
const UNSUPPORTED_DIST_REASON: &str = "Zinc does not support installing this assistant yet.";

/// Environment variables blocked from registry overrides for safety.
const FORBIDDEN_ENV_KEYS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "COMSPEC",
    "PATHEXT",
    "PATH",
    "BASH_ENV",
    "PROMPT_COMMAND",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub publisher: String,
    pub version: String,
    pub state: CatalogState,
    pub distribution: CatalogDistribution,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogState {
    /// The entry's program is already on `PATH`.
    Found,
    /// Zinc can download and install it.
    Available,
    /// Already added in `local_adapters_root`.
    Added,
    /// Cannot be installed on this computer, with a plain-language reason.
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogDistribution {
    Binary {
        archive: String,
        sha256: Option<String>,
        cmd: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Npx {
        package: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Uvx {
        package: String,
    },
    Unsupported,
}

#[derive(Debug, Deserialize)]
struct RawRegistry {
    #[serde(default)]
    agents: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct RawAgent {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    authors: Vec<String>,
    distribution: RawDistribution,
}

#[derive(Debug, Deserialize)]
struct RawDistribution {
    #[serde(default)]
    binary: Option<BTreeMap<String, RawBinaryTarget>>,
    #[serde(default)]
    npx: Option<RawPackageDist>,
    #[serde(default)]
    uvx: Option<RawPackageDist>,
}

#[derive(Debug, Deserialize)]
struct RawBinaryTarget {
    archive: String,
    #[serde(default)]
    sha256: Option<String>,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RawPackageDist {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// Fetches [`REGISTRY_URL`] (at most 4 MB) and parses it tolerantly.
pub fn fetch(http: &dyn AddonHttp, cancel: &AtomicBool) -> Result<Vec<CatalogEntry>, AddonError> {
    check(cancel)?;
    let mut reader = http.get(REGISTRY_URL).map_err(|e| {
        AddonError::Failed(format!(
            "Could not load the assistant list. Check your internet connection, then try again. ({e})"
        ))
    })?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        check(cancel)?;
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return failed(format!(
                    "Could not load the assistant list. Check your internet connection, then try again. ({e})"
                ));
            }
        };
        if bytes.len() as u64 + n as u64 > MAX_REGISTRY_BYTES {
            return failed("The assistant list is larger than Zinc allows.");
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    check(cancel)?;
    parse_registry(&bytes)
}

/// Parses registry JSON bytes tolerantly: broken entries are skipped rather than failing the list.
/// Leaves out `gemini`, entries whose name mentions legacy, and the built-in assistants that
/// the list cannot install.
pub fn parse_registry(json: &[u8]) -> Result<Vec<CatalogEntry>, AddonError> {
    if json.len() as u64 > MAX_REGISTRY_BYTES {
        return failed("The assistant list is larger than Zinc allows.");
    }
    let raw: RawRegistry = serde_json::from_slice(json)
        .map_err(|e| AddonError::Failed(format!("Could not read the assistant list: {e}")))?;

    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for item in raw.agents {
        let Ok(agent) = serde_json::from_value::<RawAgent>(item) else {
            continue;
        };
        let id = agent.id.trim().to_owned();
        let name = agent.name.trim().to_owned();
        let version = agent.version.trim().to_owned();
        if !is_valid_id(&id) || name.is_empty() || version.is_empty() {
            continue;
        }
        if id == "gemini" {
            continue;
        }
        if name.to_ascii_lowercase().contains("legacy") {
            continue;
        }
        if is_built_in_only(&id) {
            continue;
        }
        if !seen.insert(id.clone()) {
            continue;
        }

        let publisher = agent
            .authors
            .into_iter()
            // "Name <address>": the name alone.
            .filter_map(|a| Some(a.split('<').next()?.trim().to_owned()))
            .filter(|a| !a.is_empty())
            .collect::<Vec<_>>()
            .join(", ");

        let (distribution, state) = select_distribution(&agent.distribution, &version);
        entries.push(CatalogEntry {
            id,
            name,
            description: agent.description.trim().to_owned(),
            publisher,
            version,
            state,
            distribution,
        });
    }
    Ok(entries)
}

/// A built-in assistant that the public list cannot install, so it takes no entry and no folder
/// of that name.
fn is_built_in_only(id: &str) -> bool {
    KNOWN_AGENTS
        .iter()
        .any(|d| d.registry_id == id && !d.in_catalog)
}

/// Updates each entry's `state` against `root` (`Added`) and `path`/`pathext` (`Found` for
/// binaries). npm `bin` names are checked only when [`prepare_entry`] is called. A built-in
/// assistant that is on the computer already is listed, so its entry is dropped.
pub fn refresh_states(
    entries: &mut Vec<CatalogEntry>,
    root: &Path,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) {
    let added: BTreeSet<String> = discover_catalog_assistants(root)
        .into_iter()
        .filter(|status| status.is_ready())
        .filter_map(|status| status.registry_id)
        .collect();

    entries.retain(|entry| {
        added.contains(&entry.id)
            || !KNOWN_AGENTS.iter().any(|d| {
                d.registry_id == entry.id
                    && find_first_executable(d.cli_executables, path, pathext).is_some()
            })
    });

    for entry in entries {
        if added.contains(&entry.id) {
            entry.state = CatalogState::Added;
            continue;
        }
        match &entry.distribution {
            CatalogDistribution::Binary {
                archive,
                sha256,
                cmd,
                args,
                env,
            } => {
                if let Some(bin_name) = cmd_basename(cmd)
                    && find_executable(&bin_name, path, pathext).is_some()
                {
                    entry.state = CatalogState::Found;
                } else {
                    entry.state = binary_availability_state(archive, sha256.as_deref(), cmd, args, env);
                }
            }
            CatalogDistribution::Npx { package, args, env } => {
                entry.state = npx_availability_state(package, &entry.version, args, env);
            }
            CatalogDistribution::Uvx { .. } => {
                entry.state = CatalogState::Unavailable {
                    reason: UVX_REASON.to_owned(),
                };
            }
            CatalogDistribution::Unsupported => {
                entry.state = CatalogState::Unavailable {
                    reason: UNSUPPORTED_DIST_REASON.to_owned(),
                };
            }
        }
    }
}

/// Builds an [`AddonPlan`] for `entry` without downloading any package or binary archive.
///
/// - If the entry's program is already on `PATH` (for `Npx`, resolved via npm metadata), returns
///   a zero-download plan that records the user's program path in `addon.json`.
/// - Otherwise returns the exact download/install plan for user consent.
pub fn prepare_entry(
    entry: &CatalogEntry,
    root: &Path,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    http: &dyn AddonHttp,
    cancel: &AtomicBool,
) -> Result<AddonPlan, AddonError> {
    check(cancel)?;
    if !is_valid_id(&entry.id) {
        return failed("This assistant has an invalid identifier.");
    }
    let folder_version = sanitize_version_folder(&entry.version);
    let dir = root.join(&entry.id).join(&folder_version);

    match &entry.distribution {
        CatalogDistribution::Binary {
            archive,
            sha256,
            cmd,
            args,
            env,
        } => {
            validate_registry_args(args)?;
            validate_registry_env(env)?;
            if let Some(bin_name) = cmd_basename(cmd)
                && let Some(found) = find_executable(&bin_name, path, pathext)
            {
                return Ok(found_plan(entry, root, dir, folder_version, found, args, env));
            }
            let sha_hex = sha256
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AddonError::Failed(NO_CHECKSUM_REASON.to_owned()))?;
            let sha256 = parse_sha256_hex(sha_hex).ok_or_else(|| {
                AddonError::Failed(
                    "Its publisher gives an invalid checksum, so Zinc does not install it."
                        .to_owned(),
                )
            })?;
            if !archive.starts_with("https://") {
                return failed("This assistant's download address is not HTTPS.");
            }
            let format = classify_archive(archive)
                .ok_or_else(|| AddonError::Failed(UNSUPPORTED_ARCHIVE_REASON.to_owned()))?;
            let normalized_cmd = normalize_cmd(cmd)?;
            let cmd_filename = cmd_basename(&normalized_cmd)
                .ok_or_else(|| AddonError::Failed("This assistant names no program file.".to_owned()))?;
            let bytes = http.size(archive);
            check(cancel)?;

            let exe_path = match format {
                ArchiveFormat::RawExecutable => {
                    let entry_rel = cmd_filename.clone();
                    let command = AgentCommand {
                        name: entry.name.clone(),
                        executable: dir.join(&entry_rel),
                        args: args.clone(),
                        env: env.clone(),
                    };
                    (entry_rel, command)
                }
                ArchiveFormat::Zip | ArchiveFormat::TarGz => {
                    let entry_rel = normalized_cmd.clone();
                    let command = AgentCommand {
                        name: entry.name.clone(),
                        executable: dir.join(relative_path(&entry_rel)?),
                        args: args.clone(),
                        env: env.clone(),
                    };
                    (entry_rel, command)
                }
            };
            let file = AddonFile {
                name: entry.name.clone(),
                version: entry.version.clone(),
                url: archive.clone(),
                bytes,
                source: FileSource::BinaryArchive {
                    sha256,
                    format,
                    cmd_filename,
                },
                dest: dir.clone(),
            };
            Ok(AddonPlan {
                files: vec![file],
                dir,
                version: folder_version,
                entry: exe_path.0,
                runtime: None,
                new_runtime: None,
                root: root.to_path_buf(),
                command: exe_path.1,
                name: Some(entry.name.clone()),
                args: args.clone(),
                env: env.clone(),
                external: None,
                catalog: true,
            })
        }
        CatalogDistribution::Npx { package, args, env } => {
            validate_registry_args(args)?;
            validate_registry_env(env)?;
            let (pkg_name, pkg_version) = split_npm_package(package, &entry.version)
                .ok_or_else(|| AddonError::Failed("This package address could not be read.".to_owned()))?;
            let info = package_info(http, &pkg_name, &pkg_version)?;
            check(cancel)?;

            let bins = extract_bins(&pkg_name, info.bin.as_ref());
            let bin_name_refs: Vec<&str> = bins.iter().map(|(n, _)| n.as_str()).collect();
            if !bin_name_refs.is_empty()
                && let Some(found) = find_first_executable(&bin_name_refs, path, pathext)
            {
                return Ok(found_plan(
                    entry,
                    root,
                    dir,
                    sanitize_version_folder(&info.version),
                    found,
                    args,
                    env,
                ));
            }

            let unscoped = pkg_name.rsplit('/').next().unwrap_or(&pkg_name);
            let bin_file = bins
                .iter()
                .find(|(n, _)| n == unscoped)
                .or_else(|| bins.first())
                .map(|(_, f)| f.as_str())
                .ok_or_else(|| {
                    AddonError::Failed(
                        "This package does not say which program file to run.".to_owned(),
                    )
                })?;
            let entry_rel = format!(
                "node_modules/{pkg_name}/{}",
                bin_file.replace('\\', "/").trim_start_matches("./")
            );
            relative_path(&entry_rel)?;

            let mut files = Vec::new();
            let mut new_runtime = None;
            let bun = match installed_bun_runtime(path, pathext)
                .or_else(|| private_runtime(root))
            {
                Some(bun) => bun,
                None => {
                    let Some(bun_pkg) = bun_package() else {
                        return failed(
                            "This assistant needs Bun 1.5 or newer. Install it, then try again.",
                        );
                    };
                    let bun_info = package_info(http, bun_pkg, "latest")?;
                    check(cancel)?;
                    let bun_dir = root.join(RUNTIME_DIR).join(&bun_info.version);
                    let bun_entry = if cfg!(windows) {
                        "bin/bun.exe"
                    } else {
                        "bin/bun"
                    };
                    let mut bun_file = addon_file("Bun", bun_pkg, &bun_info, bun_dir.clone())?;
                    bun_file.bytes = http.size(&bun_file.url);
                    files.push(bun_file);
                    let bun_path = bun_dir.join(bun_entry);
                    new_runtime = Some(NewRuntime {
                        dir: bun_dir,
                        version: bun_info.version,
                        entry: bun_entry.to_owned(),
                    });
                    bun_path
                }
            };

            let ver = info.version;
            let pkg_dir = root.join(&entry.id).join(sanitize_version_folder(&ver));
            let spec_url = format!("{NPM_REGISTRY}{}", pkg_name.replace('/', "%2f"));
            files.push(AddonFile {
                name: format!("{pkg_name} and the packages it depends on"),
                version: ver.clone(),
                url: spec_url,
                bytes: None,
                source: FileSource::BunNpmInstall {
                    package: pkg_name,
                    version: ver.clone(),
                },
                dest: pkg_dir.clone(),
            });

            let mut full_args = runtime_args(&bun, &pkg_dir.join(&entry_rel));
            full_args.extend(args.iter().cloned());
            Ok(AddonPlan {
                files,
                dir: pkg_dir,
                version: ver,
                entry: entry_rel,
                runtime: Some(bun.clone()),
                new_runtime,
                root: root.to_path_buf(),
                command: AgentCommand {
                    name: entry.name.clone(),
                    executable: bun,
                    args: full_args,
                    env: env.clone(),
                },
                name: Some(entry.name.clone()),
                args: args.clone(),
                env: env.clone(),
                external: None,
                catalog: true,
            })
        }
        CatalogDistribution::Uvx { .. } => failed(UVX_REASON),
        CatalogDistribution::Unsupported => failed(UNSUPPORTED_DIST_REASON),
    }
}

/// Removes `<root>/<id>` after checking that `id` is a safe single folder name and is not a
/// built-in adapter, the private runtime, or a link.
pub fn remove(root: &Path, id: &str) -> Result<(), AddonError> {
    if !is_valid_id(id) || id == RUNTIME_DIR || is_built_in_only(id) {
        return failed("That assistant cannot be removed.");
    }
    let target = root.join(id);
    if target.parent() != Some(root) {
        return failed("That assistant cannot be removed.");
    }
    let meta = match fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(write_failed(&target, &e)),
    };
    if meta.file_type().is_symlink() {
        return failed("Refusing to remove a link.");
    }
    if !meta.is_dir() {
        return failed("Expected an assistant folder to remove.");
    }
    fs::remove_dir_all(&target).map_err(|e| write_failed(&target, &e))
}

/// Returns `true` when `id` is a safe single folder name for `local_adapters_root`.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.starts_with('-')
        && id != RUNTIME_DIR
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Reads catalog assistants installed under `root` for `discover_report*`.
pub(crate) fn discover_catalog_assistants(root: &Path) -> Vec<AgentStatus> {
    let mut dirs = subfolders(root);
    dirs.sort();
    let mut statuses = Vec::new();
    for agent_dir in dirs {
        let Some(id) = agent_dir.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if !is_valid_id(id) || is_built_in_only(id) {
            continue;
        }
        let mut versions = subfolders(&agent_dir);
        versions.sort();
        // Pick the newest/last subfolder that contains a catalog marker.
        let Some((folder, marker)) = versions
            .into_iter()
            .rev()
            .find_map(|folder| read_marker(&folder).filter(|m| m.catalog).map(|m| (folder, m)))
        else {
            continue;
        };
        let display_name = marker.name.clone().unwrap_or_else(|| id.to_owned());
        let availability = if let Some(external) = marker.external {
            if external.is_absolute() && is_valid_executable_file(&external, None) {
                let is_shim = is_script_shim(&external);
                AgentAvailability::Ready {
                    command: AgentCommand {
                        name: display_name.clone(),
                        executable: external,
                        args: marker.args,
                        env: marker.env,
                    },
                    underlying_cli: None,
                    is_script_shim: is_shim,
                    env_override_used: None,
                }
            } else {
                AgentAvailability::NotInstalled {
                    expected_executables: vec![external.display().to_string()],
                    action: "Install it again".to_owned(),
                }
            }
        } else if let Some(runtime) = marker.runtime {
            let entry_path = relative_path(&marker.entry).ok().map(|rel| folder.join(rel));
            if let Some(entry_path) = entry_path
                && entry_path.is_file()
                && is_valid_executable_file(&runtime, None)
            {
                let mut args = runtime_args(&runtime, &entry_path);
                args.extend(marker.args);
                let is_shim = is_script_shim(&runtime);
                AgentAvailability::Ready {
                    command: AgentCommand {
                        name: display_name.clone(),
                        executable: runtime,
                        args,
                        env: marker.env,
                    },
                    underlying_cli: None,
                    is_script_shim: is_shim,
                    env_override_used: None,
                }
            } else {
                AgentAvailability::NotInstalled {
                    expected_executables: vec![marker.entry],
                    action: "Install it again".to_owned(),
                }
            }
        } else {
            let entry_path = relative_path(&marker.entry).ok().map(|rel| folder.join(rel));
            if let Some(entry_path) = entry_path
                && is_valid_executable_file(&entry_path, None)
            {
                let is_shim = is_script_shim(&entry_path);
                AgentAvailability::Ready {
                    command: AgentCommand {
                        name: display_name.clone(),
                        executable: entry_path,
                        args: marker.args,
                        env: marker.env,
                    },
                    underlying_cli: None,
                    is_script_shim: is_shim,
                    env_override_used: None,
                }
            } else {
                AgentAvailability::NotInstalled {
                    expected_executables: vec![marker.entry],
                    action: "Install it again".to_owned(),
                }
            }
        };

        statuses.push(AgentStatus {
            name: display_name,
            registry_id: Some(id.to_owned()),
            availability,
            login_workflow: None,
            tos_note: None,
            added: true,
        });
    }
    statuses
}

fn found_plan(
    entry: &CatalogEntry,
    root: &Path,
    dir: PathBuf,
    version: String,
    found: PathBuf,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> AddonPlan {
    AddonPlan {
        files: Vec::new(),
        dir,
        version,
        entry: String::new(),
        runtime: None,
        new_runtime: None,
        root: root.to_path_buf(),
        command: AgentCommand {
            name: entry.name.clone(),
            executable: found.clone(),
            args: args.to_vec(),
            env: env.clone(),
        },
        name: Some(entry.name.clone()),
        args: args.to_vec(),
        env: env.clone(),
        external: Some(found),
        catalog: true,
    }
}

fn select_distribution(
    raw: &RawDistribution,
    entry_version: &str,
) -> (CatalogDistribution, CatalogState) {
    let mut binary_fallback = None;
    if let Some(targets) = &raw.binary {
        if let Some(key) = platform_key()
            && let Some(target) = targets.get(key)
        {
            let state = binary_availability_state(
                &target.archive,
                target.sha256.as_deref(),
                &target.cmd,
                &target.args,
                &target.env,
            );
            let dist = CatalogDistribution::Binary {
                archive: target.archive.clone(),
                sha256: target.sha256.clone(),
                cmd: target.cmd.clone(),
                args: target.args.clone(),
                env: target.env.clone(),
            };
            if matches!(state, CatalogState::Available) {
                return (dist, state);
            }
            binary_fallback = Some((dist, state));
        } else if raw.npx.is_none() && raw.uvx.is_none() {
            return (
                CatalogDistribution::Unsupported,
                CatalogState::Unavailable {
                    reason: NO_PLATFORM_REASON.to_owned(),
                },
            );
        }
    }

    if let Some(npx) = &raw.npx {
        let state = npx_availability_state(&npx.package, entry_version, &npx.args, &npx.env);
        let dist = CatalogDistribution::Npx {
            package: npx.package.clone(),
            args: npx.args.clone(),
            env: npx.env.clone(),
        };
        if matches!(state, CatalogState::Available) || binary_fallback.is_none() {
            return (dist, state);
        }
    }

    if let Some(fallback) = binary_fallback {
        return fallback;
    }

    if let Some(uvx) = &raw.uvx {
        return (
            CatalogDistribution::Uvx {
                package: uvx.package.clone(),
            },
            CatalogState::Unavailable {
                reason: UVX_REASON.to_owned(),
            },
        );
    }

    (
        CatalogDistribution::Unsupported,
        CatalogState::Unavailable {
            reason: UNSUPPORTED_DIST_REASON.to_owned(),
        },
    )
}

fn binary_availability_state(
    archive: &str,
    sha256: Option<&str>,
    cmd: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> CatalogState {
    if !archive.starts_with("https://") {
        return CatalogState::Unavailable {
            reason: "This assistant's download address is not HTTPS.".to_owned(),
        };
    }
    let Some(sha_hex) = sha256.map(str::trim).filter(|s| !s.is_empty()) else {
        return CatalogState::Unavailable {
            reason: NO_CHECKSUM_REASON.to_owned(),
        };
    };
    if parse_sha256_hex(sha_hex).is_none() {
        return CatalogState::Unavailable {
            reason: "Its publisher gives an invalid checksum, so Zinc does not install it."
                .to_owned(),
        };
    }
    if classify_archive(archive).is_none() {
        return CatalogState::Unavailable {
            reason: UNSUPPORTED_ARCHIVE_REASON.to_owned(),
        };
    }
    if normalize_cmd(cmd).is_err() {
        return CatalogState::Unavailable {
            reason: "This assistant names an invalid program path.".to_owned(),
        };
    }
    if validate_registry_args(args).is_err() || validate_registry_env(env).is_err() {
        return CatalogState::Unavailable {
            reason: "This assistant lists unsafe launch settings.".to_owned(),
        };
    }
    CatalogState::Available
}

fn npx_availability_state(
    package: &str,
    entry_version: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> CatalogState {
    if split_npm_package(package, entry_version).is_none() {
        return CatalogState::Unavailable {
            reason: "This package address could not be read.".to_owned(),
        };
    }
    if validate_registry_args(args).is_err() || validate_registry_env(env).is_err() {
        return CatalogState::Unavailable {
            reason: "This assistant lists unsafe launch settings.".to_owned(),
        };
    }
    if bun_package().is_none() {
        return CatalogState::Unavailable {
            reason: NO_PLATFORM_REASON.to_owned(),
        };
    }
    CatalogState::Available
}

fn platform_key() -> Option<&'static str> {
    let musl = cfg!(target_env = "musl");
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "windows-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("macos", "aarch64") => "darwin-aarch64",
        ("linux", "x86_64") if musl => "linux-x86_64-musl",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") if musl => "linux-aarch64-musl",
        ("linux", "aarch64") => "linux-aarch64",
        _ => return None,
    })
}

fn classify_archive(url: &str) -> Option<ArchiveFormat> {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if path.ends_with(".tar.bz2")
        || path.ends_with(".tbz2")
        || path.ends_with(".tar.xz")
        || path.ends_with(".txz")
        || path.ends_with(".tar.zst")
        || path.ends_with(".tzst")
        || path.ends_with(".7z")
        || path.ends_with(".rar")
    {
        None
    } else {
        Some(ArchiveFormat::RawExecutable)
    }
}

fn normalize_cmd(cmd: &str) -> Result<String, AddonError> {
    let replaced = cmd.trim().replace('\\', "/");
    let stripped = replaced.strip_prefix("./").unwrap_or(&replaced);
    relative_path(stripped)?;
    Ok(stripped.to_owned())
}

fn cmd_basename(cmd: &str) -> Option<String> {
    let replaced = cmd.trim().replace('\\', "/");
    let name = replaced.rsplit('/').next()?.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains([':', '\0']) {
        return None;
    }
    Some(name.to_owned())
}

fn parse_sha256_hex(hex: &str) -> Option<[u8; SHA256_BYTES]> {
    if hex.len() != SHA256_BYTES * 2 {
        return None;
    }
    let mut out = [0u8; SHA256_BYTES];
    let bytes = hex.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn split_npm_package(spec: &str, fallback_version: &str) -> Option<(String, String)> {
    let spec = spec.trim();
    let split_at = if let Some(rest) = spec.strip_prefix('@') {
        rest.find('@').map(|i| i + 1)
    } else {
        spec.find('@')
    };
    let (name, version) = match split_at {
        Some(idx) => (&spec[..idx], &spec[idx + 1..]),
        None => (spec, fallback_version),
    };
    (is_package_name(name) && is_version(version)).then(|| (name.to_owned(), version.to_owned()))
}

fn extract_bins(package_name: &str, bin: Option<&Bin>) -> Vec<(String, String)> {
    let unscoped = package_name.rsplit('/').next().unwrap_or(package_name);
    match bin {
        Some(Bin::One(file)) => vec![(unscoped.to_owned(), file.clone())],
        Some(Bin::Named(map)) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        None => Vec::new(),
    }
}

fn sanitize_version_folder(version: &str) -> String {
    let trimmed = version.trim();
    if is_version(trimmed) {
        trimmed.to_owned()
    } else {
        "installed".to_owned()
    }
}

fn validate_registry_args(args: &[String]) -> Result<(), AddonError> {
    if args.iter().any(|a| a.contains('\0')) {
        return failed("This assistant lists an invalid launch argument.");
    }
    Ok(())
}

fn validate_registry_env(env: &BTreeMap<String, String>) -> Result<(), AddonError> {
    for (key, value) in env {
        if key.is_empty()
            || key.contains('=')
            || key.chars().any(|c| c.is_control() || c.is_whitespace())
            || value.contains('\0')
            || FORBIDDEN_ENV_KEYS.contains(&key.to_ascii_uppercase().as_str())
        {
            return failed(format!("This assistant lists an unsafe setting ({key})."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addon::test_support::FakeNpm;
    use crate::addon::install;
    use crate::discover_report_with_local_root;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempHome(PathBuf);

    impl TempHome {
        fn new(label: &str) -> Self {
            let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "zn-catalog-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::create_dir_all(dir.join("addons")).unwrap();
            Self(dir)
        }

        fn bin_dir(&self) -> PathBuf {
            self.0.join("bin")
        }

        fn addons_dir(&self) -> PathBuf {
            self.0.join("addons")
        }

        fn write_exec(&self, dir: &Path, name: &str, body: &[u8]) -> PathBuf {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, body).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn leftovers(&self) -> Vec<PathBuf> {
            let mut out = Vec::new();
            let mut stack = vec![self.addons_dir()];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else {
                        out.push(path);
                    }
                }
            }
            out
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn make_zip(entries: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            for (name, data, mode) in entries {
                let mut opts = zip::write::SimpleFileOptions::default();
                if mode.is_some_and(|m| (m & 0o170000) == 0o120000) {
                    writer
                        .add_symlink(*name, std::str::from_utf8(data).unwrap(), opts)
                        .unwrap();
                    continue;
                }
                if let Some(m) = mode {
                    opts = opts.unix_permissions(*m);
                }
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn make_tar_gz(entries: &[(&str, &[u8], Option<tar::EntryType>)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            Default::default(),
        ));
        for (path, data, kind) in entries {
            let mut header = tar::Header::new_gnu();
            let entry_type = kind.unwrap_or(tar::EntryType::Regular);
            header.set_entry_type(entry_type);
            header.set_mode(0o755);
            let raw = path.as_bytes();
            header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
            if entry_type == tar::EntryType::Symlink {
                header.set_size(0);
                let link = b"/etc/passwd";
                header.as_old_mut().linkname[..link.len()].copy_from_slice(link);
                header.set_cksum();
                tar.append(&header, std::io::empty()).unwrap();
            } else {
                header.set_size(data.len() as u64);
                header.set_cksum();
                tar.append(&header, *data).unwrap();
            }
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn exe(name: &str) -> String {
        format!("{name}{}", std::env::consts::EXE_SUFFIX)
    }

    fn target_key() -> &'static str {
        platform_key().unwrap()
    }

    #[test]
    fn parse_registry_skips_broken_and_filtered_entries() {
        let key = target_key();
        let good_sha = sha256_hex(b"hello");
        let cmd = exe("alpha");
        let doc = json!({
            "version": "1.0.0",
            "agents": [
                { "broken": true },
                { "id": "../bad", "name": "Bad", "version": "1.0.0", "distribution": {} },
                { "id": "gemini", "name": "Gemini CLI", "version": "1.0.0", "distribution": { "npx": { "package": "@google/gemini-cli@1.0.0" } } },
                { "id": "opencode-v2", "name": "OpenCode (legacy ID)", "version": "2.0.0", "distribution": { "npx": { "package": "opencode@2.0.0" } } },
                { "id": "kimi", "name": "Kimi CLI (Legacy)", "version": "1.0.0", "distribution": { "npx": { "package": "kimi@1.0.0" } } },
                { "id": "claude-acp", "name": "Claude", "version": "1.0.0", "distribution": { "npx": { "package": "@agentclientprotocol/claude-agent-acp@1.0.0" } } },
                { "id": "codex-acp", "name": "Codex", "version": "1.0.0", "distribution": { "npx": { "package": "@agentclientprotocol/codex-acp@1.0.0" } } },
                { "id": "antigravity-acp", "name": "Antigravity", "version": "1.0.0", "distribution": { "npx": { "package": "agy@1.0.0" } } },
                {
                    "id": "alpha",
                    "name": "Alpha",
                    "version": "1.2.3",
                    "description": "Alpha agent",
                    "authors": ["Alice", "Bob"],
                    "distribution": {
                        "binary": {
                            key: {
                                "archive": "https://example.com/alpha.zip",
                                "sha256": good_sha,
                                "cmd": format!("./{cmd}")
                            }
                        }
                    }
                },
                {
                    "id": "nocheck",
                    "name": "No Checksum",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            key: {
                                "archive": "https://example.com/nocheck.zip",
                                "cmd": "./nocheck.exe"
                            }
                        }
                    }
                },
                {
                    "id": "pyagent",
                    "name": "Py Agent",
                    "version": "1.0.0",
                    "distribution": { "uvx": { "package": "py-agent@1.0.0" } }
                },
                {
                    "id": "npmagent",
                    "name": "Npm Agent",
                    "version": "2.0.0",
                    "distribution": { "npx": { "package": "@acme/npmagent@2.0.0", "args": ["--acp"] } }
                },
                {
                    "id": "bzagent",
                    "name": "Bz2 Agent",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            key: {
                                "archive": "https://example.com/bz.tar.bz2",
                                "sha256": good_sha,
                                "cmd": "./bz"
                            }
                        }
                    }
                }
            ]
        });

        let mut http = FakeNpm::default();
        http.add_raw(REGISTRY_URL, doc.to_string().into_bytes());
        let entries = fetch(&http, &AtomicBool::new(false)).unwrap();
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "nocheck", "pyagent", "npmagent", "bzagent"]);
        assert_eq!(entries[0].publisher, "Alice, Bob");
        assert_eq!(entries[0].state, CatalogState::Available);
        assert_eq!(
            entries[1].state,
            CatalogState::Unavailable {
                reason: NO_CHECKSUM_REASON.to_owned()
            }
        );
        assert_eq!(
            entries[2].state,
            CatalogState::Unavailable {
                reason: UVX_REASON.to_owned()
            }
        );
        assert_eq!(entries[3].state, CatalogState::Available);
        assert_eq!(
            entries[4].state,
            CatalogState::Unavailable {
                reason: UNSUPPORTED_ARCHIVE_REASON.to_owned()
            }
        );
    }

    #[test]
    fn binary_zip_targz_and_raw_install_and_discover_and_remove() {
        let home = TempHome::new("binary-kinds");
        let mut http = FakeNpm::default();
        let cancel = AtomicBool::new(false);

        // 1. Zip archive with nested path (including Windows backslash like goose)
        let zip_cmd = exe("myzip");
        let zip_bytes = make_zip(&[(&format!("pkg/{zip_cmd}"), b"zip-bin", Some(0o755))]);
        let zip_url = "https://example.com/myzip.zip";
        http.add_raw(zip_url, zip_bytes.clone());
        let zip_entry = CatalogEntry {
            id: "myzip".to_owned(),
            name: "My Zip".to_owned(),
            description: "desc".to_owned(),
            publisher: "Acme".to_owned(),
            version: "1.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Binary {
                archive: zip_url.to_owned(),
                sha256: Some(sha256_hex(&zip_bytes)),
                cmd: format!("./pkg\\{zip_cmd}"),
                args: vec!["acp".to_owned()],
                env: BTreeMap::from([("FOO".to_owned(), "bar".to_owned())]),
            },
        };
        let plan = prepare_entry(&zip_entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.total_bytes(), Some(zip_bytes.len() as u64));
        install(&plan, &http, &cancel, &mut |_| {}).unwrap();
        plan.finish().unwrap();

        // 2. tar.gz archive
        let tgz_cmd = exe("mytgz");
        let tgz_bytes = make_tar_gz(&[(&format!("sub/{tgz_cmd}"), b"tgz-bin", None)]);
        let tgz_url = "https://example.com/mytgz.tar.gz";
        http.add_raw(tgz_url, tgz_bytes.clone());
        let tgz_entry = CatalogEntry {
            id: "mytgz".to_owned(),
            name: "My TarGz".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "2.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Binary {
                archive: tgz_url.to_owned(),
                sha256: Some(sha256_hex(&tgz_bytes)),
                cmd: format!("./sub/{tgz_cmd}"),
                args: vec![],
                env: BTreeMap::new(),
            },
        };
        let plan2 = prepare_entry(&tgz_entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        install(&plan2, &http, &cancel, &mut |_| {}).unwrap();
        plan2.finish().unwrap();

        // 3. Raw executable (with query string like muse-code)
        let raw_cmd = exe("myraw");
        let raw_bytes = b"raw-bin".to_vec();
        let raw_url = "https://example.com/dl/?channel=test&file=myraw.exe";
        http.add_raw(raw_url, raw_bytes.clone());
        let raw_entry = CatalogEntry {
            id: "myraw".to_owned(),
            name: "My Raw".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "3.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Binary {
                archive: raw_url.to_owned(),
                sha256: Some(sha256_hex(&raw_bytes)),
                cmd: format!("./{raw_cmd}"),
                args: vec!["--acp".to_owned()],
                env: BTreeMap::new(),
            },
        };
        let plan3 = prepare_entry(&raw_entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        install(&plan3, &http, &cancel, &mut |_| {}).unwrap();
        plan3.finish().unwrap();

        // Discovery returns them AFTER the 3 built-in KNOWN_AGENTS with registry_id = id.
        let report = discover_report_with_local_root(None, None, Some(&home.addons_dir()), &[]);
        assert_eq!(report.statuses.len(), KNOWN_AGENTS.len() + 3);
        let added: Vec<_> = report.statuses[KNOWN_AGENTS.len()..].iter().collect();
        assert_eq!(
            added.iter().map(|s| s.registry_id.as_deref()).collect::<Vec<_>>(),
            vec![Some("myraw"), Some("mytgz"), Some("myzip")]
        );
        assert!(added.iter().all(|s| s.is_ready()));
        let zip_status = added.iter().find(|s| s.registry_id.as_deref() == Some("myzip")).unwrap();
        let zip_command = zip_status.command().unwrap();
        assert_eq!(zip_command.args, vec!["acp"]);
        assert_eq!(zip_command.env.get("FOO").map(String::as_str), Some("bar"));

        // Delete the binary behind `mytgz`: discovery reports NotInstalled with "Install it again".
        fs::remove_file(plan2.command().executable.as_path()).unwrap();
        let report2 = discover_report_with_local_root(None, None, Some(&home.addons_dir()), &[]);
        let tgz_after = report2
            .statuses
            .iter()
            .find(|s| s.registry_id.as_deref() == Some("mytgz"))
            .unwrap();
        match &tgz_after.availability {
            AgentAvailability::NotInstalled { action, .. } => {
                assert_eq!(action, "Install it again");
            }
            other => panic!("expected NotInstalled, got {other:?}"),
        }

        // `remove` rejects unsafe IDs, built-ins, and `bun`, and deletes only the named folder.
        assert!(remove(&home.addons_dir(), "bun").is_err());
        assert!(remove(&home.addons_dir(), "claude-acp").is_err());
        assert!(remove(&home.addons_dir(), "../escape").is_err());
        assert!(remove(&home.addons_dir(), ".hidden").is_err());
        remove(&home.addons_dir(), "mytgz").unwrap();
        let report3 = discover_report_with_local_root(None, None, Some(&home.addons_dir()), &[]);
        assert_eq!(report3.statuses.len(), KNOWN_AGENTS.len() + 2);
        assert!(report3.statuses.iter().any(|s| s.registry_id.as_deref() == Some("myzip")));
        assert!(report3.statuses.iter().any(|s| s.registry_id.as_deref() == Some("myraw")));
    }

    /// What the public list leaves in the add-on folder.
    fn add_copy(home: &TempHome, id: &str) -> PathBuf {
        let dir = home.addons_dir().join(id).join("2.0.0");
        let program = home.write_exec(&dir, &exe("opencode"), b"copy");
        fs::write(
            dir.join("addon.json"),
            serde_json::to_vec(&json!({
                "version": "2.0.0", "entry": exe("opencode"), "catalog": true,
                "name": "OpenCode", "args": ["acp"]
            }))
            .unwrap(),
        )
        .unwrap();
        program
    }

    /// The statuses that are some OpenCode, as `(id, ready program)`.
    fn opencodes(
        home: &TempHome,
        path: Option<&OsStr>,
        custom: &[crate::CustomAgentConfig],
    ) -> Vec<(Option<String>, Option<AgentCommand>)> {
        discover_report_with_local_root(path, None, Some(&home.addons_dir()), custom)
            .statuses
            .into_iter()
            .filter(|s| s.name == "OpenCode")
            .map(|s| (s.registry_id.clone(), s.command().cloned()))
            .collect()
    }

    #[test]
    fn an_opencode_added_before_it_was_built_in_is_listed_once() {
        let home = TempHome::new("added-before");
        let copy = add_copy(&home, "opencode");
        let found = opencodes(&home, None, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.as_deref(), Some("opencode"));
        let command = found[0].1.as_ref().unwrap();
        assert_eq!(command.executable, copy);
        assert_eq!(command.args, ["acp"]);
        // The copy asks before it acts, like the one on PATH.
        assert!(crate::asks_first(command));

        // PATH comes first, under the same id.
        let own = home.write_exec(&home.bin_dir(), &exe("opencode"), b"own");
        let path = home.bin_dir().into_os_string();
        let found = opencodes(&home, Some(&path), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.as_ref().unwrap().executable, own);

        // The user's copy can still be removed, and the built-in one stays.
        remove(&home.addons_dir(), "opencode").unwrap();
        let found = opencodes(&home, Some(&path), &[]);
        assert_eq!(found[0].1.as_ref().unwrap().executable, own);
    }

    #[test]
    fn a_copy_under_the_old_id_or_an_own_command_stands_for_opencode() {
        let home = TempHome::new("legacy");
        let own = home.write_exec(&home.bin_dir(), &exe("opencode"), b"own");
        let path = home.bin_dir().into_os_string();
        let copy = add_copy(&home, "opencode-v2");
        let found = opencodes(&home, Some(&path), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.as_deref(), Some("opencode-v2"));
        let command = found[0].1.as_ref().unwrap();
        assert_eq!(command.executable, copy);
        assert!(crate::asks_first(command));

        remove(&home.addons_dir(), "opencode-v2").unwrap();
        let custom = [crate::CustomAgentConfig {
            name: "OpenCode".to_owned(),
            executable: own.clone(),
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
        }];
        let found = opencodes(&home, Some(&path), &custom);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, None);
        // The user's own command is started as the user wrote it.
        assert!(found[0].1.as_ref().unwrap().env.is_empty());
    }

    #[test]
    fn the_list_offers_opencode_to_those_who_do_not_have_it() {
        let home = TempHome::new("offer");
        let registry = serde_json::to_vec(&json!({ "agents": [
            { "id": "opencode", "name": "OpenCode", "version": "2.0.0",
              "distribution": { "binary": { target_key(): {
                  "archive": "https://example.com/o.zip", "sha256": "ab".repeat(32),
                  "cmd": "./opencode", "args": ["acp"] } } } },
            { "id": "claude-acp", "name": "Claude", "version": "1.0.0",
              "distribution": { "npx": { "package": "claude@1.0.0" } } }
        ] }))
        .unwrap();
        let states = |path: Option<&OsStr>| {
            let mut entries = parse_registry(&registry).unwrap();
            refresh_states(&mut entries, &home.addons_dir(), path, None);
            entries
                .into_iter()
                .map(|e| (e.id, e.state))
                .collect::<Vec<_>>()
        };
        assert_eq!(states(None), [("opencode".to_owned(), CatalogState::Available)]);

        home.write_exec(&home.bin_dir(), &exe("opencode"), b"own");
        let path = home.bin_dir().into_os_string();
        // It is listed with the assistants already.
        assert!(states(Some(&path)).is_empty());

        add_copy(&home, "opencode");
        assert_eq!(states(Some(&path)), [("opencode".to_owned(), CatalogState::Added)]);
    }

    #[test]
    fn wrong_sha256_and_cancel_leave_nothing() {
        let home = TempHome::new("bad-sha-cancel");
        let mut http = FakeNpm::default();
        let cancel = AtomicBool::new(false);
        let url = "https://example.com/bad.zip";
        let bytes = make_zip(&[(&exe("bad"), b"data", Some(0o755))]);
        http.add_raw(url, bytes);

        let entry = CatalogEntry {
            id: "bad".to_owned(),
            name: "Bad".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "1.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Binary {
                archive: url.to_owned(),
                sha256: Some("0".repeat(64)),
                cmd: exe("bad"),
                args: vec![],
                env: BTreeMap::new(),
            },
        };
        let plan = prepare_entry(&entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        let err = install(&plan, &http, &cancel, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
        assert!(home.leftovers().is_empty());

        let plan2 = prepare_entry(&entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        let err = install(&plan2, &http, &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed);
        })
        .unwrap_err();
        assert_eq!(err, AddonError::Cancelled);
        assert!(home.leftovers().is_empty());
    }

    #[test]
    fn zip_and_tar_reject_traversal_absolute_and_links() {
        let cancel = AtomicBool::new(false);
        // Zip traversal, absolute, and symlink
        for (label, entries) in [
            ("zip-dotdot", vec![("../evil.txt", b"x".as_slice(), None)]),
            ("zip-abs", vec![("/evil.txt", b"x".as_slice(), None)]),
            ("zip-link", vec![("link", b"/etc/passwd".as_slice(), Some(0o120777))]),
        ] {
            let home = TempHome::new(label);
            let mut http = FakeNpm::default();
            let bytes = make_zip(&entries);
            let url = "https://example.com/evil.zip";
            http.add_raw(url, bytes.clone());
            let entry = CatalogEntry {
                id: "evil".to_owned(),
                name: "Evil".to_owned(),
                description: String::new(),
                publisher: String::new(),
                version: "1.0.0".to_owned(),
                state: CatalogState::Available,
                distribution: CatalogDistribution::Binary {
                    archive: url.to_owned(),
                    sha256: Some(sha256_hex(&bytes)),
                    cmd: exe("evil"),
                    args: vec![],
                    env: BTreeMap::new(),
                },
            };
            let plan = prepare_entry(&entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
            assert!(install(&plan, &http, &cancel, &mut |_| {}).is_err(), "{label}");
            assert!(home.leftovers().is_empty(), "{label}");
        }

        // Tar traversal, absolute, and symlink
        for (label, entries) in [
            ("tar-dotdot", vec![("../evil.txt", b"x".as_slice(), None)]),
            ("tar-abs", vec![("/evil.txt", b"x".as_slice(), None)]),
            ("tar-link", vec![("link", b"".as_slice(), Some(tar::EntryType::Symlink))]),
        ] {
            let home = TempHome::new(label);
            let mut http = FakeNpm::default();
            let bytes = make_tar_gz(&entries);
            let url = "https://example.com/evil.tar.gz";
            http.add_raw(url, bytes.clone());
            let entry = CatalogEntry {
                id: "evil".to_owned(),
                name: "Evil".to_owned(),
                description: String::new(),
                publisher: String::new(),
                version: "1.0.0".to_owned(),
                state: CatalogState::Available,
                distribution: CatalogDistribution::Binary {
                    archive: url.to_owned(),
                    sha256: Some(sha256_hex(&bytes)),
                    cmd: exe("evil"),
                    args: vec![],
                    env: BTreeMap::new(),
                },
            };
            let plan = prepare_entry(&entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
            assert!(install(&plan, &http, &cancel, &mut |_| {}).is_err(), "{label}");
            assert!(home.leftovers().is_empty(), "{label}");
        }
    }

    #[test]
    fn found_binary_and_found_npm_need_no_download() {
        let home = TempHome::new("found");
        let cancel = AtomicBool::new(false);
        let mut http = FakeNpm::default();
        let path_env = home.bin_dir().into_os_string();

        // Binary on PATH
        let bin_name = exe("foundbin");
        let bin_path = home.write_exec(&home.bin_dir(), &bin_name, b"stub");
        let mut entries = vec![CatalogEntry {
            id: "foundbin".to_owned(),
            name: "Found Bin".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "1.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Binary {
                archive: "https://example.com/foundbin.zip".to_owned(),
                sha256: None,
                cmd: format!("./{bin_name}"),
                args: vec!["acp".to_owned()],
                env: BTreeMap::new(),
            },
        }];
        refresh_states(&mut entries, &home.addons_dir(), Some(&path_env), None);
        assert_eq!(entries[0].state, CatalogState::Found);

        let plan = prepare_entry(&entries[0], &home.addons_dir(), Some(&path_env), None, &http, &cancel).unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.total_bytes(), Some(0));
        assert_eq!(plan.command().executable, bin_path);
        install(&plan, &http, &cancel, &mut |_| {}).unwrap();
        plan.finish().unwrap();
        assert_eq!(http.downloads(), 0);

        refresh_states(&mut entries, &home.addons_dir(), Some(&path_env), None);
        assert_eq!(entries[0].state, CatalogState::Added);

        // npm package whose exact `bin` name is on PATH
        let npm_bin = exe("my-npm-cli");
        let npm_bin_path = home.write_exec(&home.bin_dir(), &npm_bin, b"stub");
        http.add(
            "@acme/tool",
            "1.2.3",
            json!({ "bin": { "my-npm-cli": "bin/cli.js" } }),
            &[("package/bin/cli.js", b"console.log('hi')")],
        );
        let npm_entry = CatalogEntry {
            id: "acme-tool".to_owned(),
            name: "Acme Tool".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "1.2.3".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Npx {
                package: "@acme/tool@1.2.3".to_owned(),
                args: vec!["--acp".to_owned()],
                env: BTreeMap::new(),
            },
        };
        let npm_plan = prepare_entry(&npm_entry, &home.addons_dir(), Some(&path_env), None, &http, &cancel).unwrap();
        assert!(npm_plan.files.is_empty());
        assert_eq!(npm_plan.command().executable, npm_bin_path);
        assert_eq!(http.downloads(), 0);
    }

    #[test]
    fn npx_plan_names_package_and_deps_with_unknown_size() {
        let home = TempHome::new("npx-plan");
        let cancel = AtomicBool::new(false);
        let mut http = FakeNpm::default();
        http.add(
            "@acme/chat",
            "1.0.0",
            json!({ "bin": { "acme-chat": "dist/cli.js" }, "dependencies": { "zod": "^4.0.0" } }),
            &[("package/dist/cli.js", b"js")],
        );
        http.add_bun("1.5.0", b"bun");
        let entry = CatalogEntry {
            id: "acme-chat".to_owned(),
            name: "Acme Chat".to_owned(),
            description: String::new(),
            publisher: String::new(),
            version: "1.0.0".to_owned(),
            state: CatalogState::Available,
            distribution: CatalogDistribution::Npx {
                package: "@acme/chat@1.0.0".to_owned(),
                args: vec!["--acp".to_owned()],
                env: BTreeMap::new(),
            },
        };
        let plan = prepare_entry(&entry, &home.addons_dir(), None, None, &http, &cancel).unwrap();
        assert!(plan.files.iter().any(|f| {
            f.name.contains("@acme/chat")
                && f.name.contains("and the packages it depends on")
                && f.version == "1.0.0"
                && f.bytes.is_none()
        }));
        assert_eq!(plan.total_bytes(), None);
        assert_eq!(http.downloads(), 0);
    }

    #[test]
    fn old_marker_without_catalog_fields_still_works() {
        let home = TempHome::new("old-marker");
        let bun_dir = home.addons_dir().join("bun/1.5.0");
        let bun_entry = format!("bin/bun{}", std::env::consts::EXE_SUFFIX);
        let bun_path = home.write_exec(&bun_dir.join("bin"), &exe("bun"), b"bun");
        fs::write(
            bun_dir.join("addon.json"),
            serde_json::to_vec(&json!({ "version": "1.5.0", "entry": bun_entry })).unwrap(),
        )
        .unwrap();

        let codex_dir = home.addons_dir().join("codex-acp/1.0.0");
        home.write_exec(&codex_dir.join("dist"), "index.js", b"codex");
        // Old marker format: only version, entry, runtime.
        fs::write(
            codex_dir.join("addon.json"),
            serde_json::to_vec(&json!({
                "version": "1.0.0",
                "entry": "dist/index.js",
                "runtime": bun_path
            }))
            .unwrap(),
        )
        .unwrap();

        let report = discover_report_with_local_root(None, None, Some(&home.addons_dir()), &[]);
        // Old marker works for built-in codex-acp and is NOT duplicated as a catalog entry.
        assert_eq!(report.statuses.len(), KNOWN_AGENTS.len());
        let codex = report.statuses.iter().find(|s| s.registry_id.as_deref() == Some("codex-acp")).unwrap();
        assert!(codex.is_ready());
    }
}
