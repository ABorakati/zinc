//! Opt-in, user-local adapter acquisition planning and validation.
//!
//! Design invariants:
//! - Never downloads archives, executes installers, or modifies global/system
//!   directories.
//! - Requires [`AcquireConsent::ExplicitUserOptIn`] before producing an
//!   acquisition plan; defaults to [`AcquireConsent::Denied`].
//! - Provides maintained upstream release URLs so users can browse and fetch
//!   official adapters manually when missing from `PATH`.
//! - Validates relative commands (preventing archive path traversal),
//!   canonical directory containment (preventing symlink escapes), SHA-256
//!   digests, and explicit `CLAUDE_CODE_EXECUTABLE` / `CODEX_PATH` overrides.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::AgentCommand;
use crate::error::{DiscoveryError, DiscoveryResult};
use crate::known::{AgentDescriptor, AgentId, descriptor_for};
use crate::path_probe::is_valid_executable_file;
use crate::registry::{OFFICIAL_REGISTRY_URL, RegistryAgent};

/// Maintained upstream distribution metadata for an official ACP adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamAdapterSource {
    pub agent_id: AgentId,
    pub registry_id: &'static str,
    pub npm_package: &'static str,
    pub releases_url: &'static str,
    pub registry_url: &'static str,
    pub cli_path_env_var: &'static str,
    pub cli_path_doc: &'static str,
}

/// Official maintained upstream sources for adapter-backed priority agents.
pub const UPSTREAM_ADAPTER_SOURCES: &[UpstreamAdapterSource] = &[
    UpstreamAdapterSource {
        agent_id: AgentId::ClaudeCode,
        registry_id: "claude-acp",
        npm_package: "@agentclientprotocol/claude-agent-acp",
        releases_url: "https://github.com/agentclientprotocol/claude-agent-acp/releases",
        registry_url: OFFICIAL_REGISTRY_URL,
        cli_path_env_var: "CLAUDE_CODE_EXECUTABLE",
        cli_path_doc: "Points claude-agent-acp at an existing local `claude` binary instead of its bundled SDK copy.",
    },
    UpstreamAdapterSource {
        agent_id: AgentId::Codex,
        registry_id: "codex-acp",
        npm_package: "@agentclientprotocol/codex-acp",
        releases_url: "https://github.com/agentclientprotocol/codex-acp/releases",
        registry_url: OFFICIAL_REGISTRY_URL,
        cli_path_env_var: "CODEX_PATH",
        cli_path_doc: "Optional override pointing codex-acp at an existing local `codex` binary. Upstream requires it to satisfy `minimumCodexVersion`.",
    },
];

/// Look up the maintained upstream adapter source for `agent_id`.
pub fn upstream_source_for(agent_id: AgentId) -> Option<&'static UpstreamAdapterSource> {
    UPSTREAM_ADAPTER_SOURCES
        .iter()
        .find(|s| s.agent_id == agent_id)
}

/// Explicit opt-in gate required before constructing an acquisition plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquireConsent {
    #[default]
    Denied,
    ExplicitUserOptIn,
}

/// Metadata-only plan for a user-initiated, user-local adapter download or
/// manual upstream browse flow. Never triggers network I/O or execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterInstallPlan {
    pub registry_id: String,
    pub version: String,
    pub platform: String,
    pub target_dir: PathBuf,
    pub browse_url: String,
    pub archive_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub expected_cmd: Option<String>,
    pub expected_executable_path: Option<PathBuf>,
    pub npm_package: Option<String>,
    pub cli_path_env_var: Option<String>,
    pub manual_browse_only: bool,
    pub requires_explicit_opt_in: bool,
    pub auto_execute_after_download: bool,
}

/// Build an opt-in, user-local adapter acquisition plan from validated ACP
/// Registry metadata. Fails closed if `consent` is not
/// [`AcquireConsent::ExplicitUserOptIn`], if `user_local_root` is relative or
/// points at a global/system directory, if the registry `cmd` traverses out of
/// the install directory, or if `require_sha256` is set and the binary target
/// lacks a checksum.
pub fn build_opt_in_plan(
    agent_id: AgentId,
    registry_agent: &RegistryAgent,
    platform: &str,
    user_local_root: &Path,
    consent: AcquireConsent,
    require_sha256: bool,
) -> DiscoveryResult<AdapterInstallPlan> {
    if consent != AcquireConsent::ExplicitUserOptIn {
        return Err(DiscoveryError::ConsentRequired {
            agent: descriptor_for(agent_id).display_name.to_owned(),
        });
    }

    let descriptor = descriptor_for(agent_id);
    if registry_agent.id != descriptor.registry_id {
        return Err(DiscoveryError::RegistrySchema(format!(
            "registry entry `{}` does not match expected id `{}`",
            registry_agent.id, descriptor.registry_id
        )));
    }

    validate_user_local_root(user_local_root)?;
    validate_version_segment(&registry_agent.version)?;

    let upstream = upstream_source_for(agent_id);
    let browse_url = upstream
        .map(|u| u.releases_url.to_owned())
        .or_else(|| registry_agent.repository.clone())
        .unwrap_or_else(|| OFFICIAL_REGISTRY_URL.to_owned());
    let target_dir = user_local_root
        .join(&registry_agent.id)
        .join(&registry_agent.version);
    let npm_package = registry_agent
        .distribution
        .npx
        .as_ref()
        .map(|n| n.package.clone())
        .or_else(|| upstream.map(|u| u.npm_package.to_owned()));
    let cli_path_env_var = descriptor.cli_path_env_var.map(str::to_owned);

    if let Some(target) = registry_agent.binary_for(platform) {
        if !target.archive.starts_with("https://") {
            return Err(DiscoveryError::RegistrySchema(format!(
                "archive URL for `{}` ({platform}) must use https://",
                registry_agent.id
            )));
        }
        if require_sha256 && target.sha256.is_none() {
            return Err(DiscoveryError::MissingSha256 {
                agent: registry_agent.id.clone(),
                platform: platform.to_owned(),
            });
        }
        if let Some(sha) = &target.sha256 {
            validate_sha256_hex(sha)?;
        }
        let rel_cmd = validate_relative_cmd(&target.cmd)?;
        let expected_executable_path = target_dir.join(&rel_cmd);

        Ok(AdapterInstallPlan {
            registry_id: registry_agent.id.clone(),
            version: registry_agent.version.clone(),
            platform: platform.to_owned(),
            target_dir,
            browse_url,
            archive_url: Some(target.archive.clone()),
            expected_sha256: target.sha256.clone(),
            expected_cmd: Some(target.cmd.clone()),
            expected_executable_path: Some(expected_executable_path),
            npm_package,
            cli_path_env_var,
            manual_browse_only: false,
            requires_explicit_opt_in: true,
            auto_execute_after_download: false,
        })
    } else {
        Ok(AdapterInstallPlan {
            registry_id: registry_agent.id.clone(),
            version: registry_agent.version.clone(),
            platform: platform.to_owned(),
            target_dir,
            browse_url,
            archive_url: None,
            expected_sha256: None,
            expected_cmd: None,
            expected_executable_path: None,
            npm_package,
            cli_path_env_var,
            manual_browse_only: true,
            requires_explicit_opt_in: true,
            auto_execute_after_download: false,
        })
    }
}

/// Validate that a user-local adapter binary acquired into `user_local_root`
/// matches the registry manifest, stays strictly within its versioned folder
/// (rejecting traversal and symlink escapes), and optionally binds an existing
/// local CLI via `CLAUDE_CODE_EXECUTABLE` or (opt-in) `CODEX_PATH`.
pub fn validate_local_adapter_install(
    agent_id: AgentId,
    registry_agent: &RegistryAgent,
    platform: &str,
    user_local_root: &Path,
    existing_cli: Option<&Path>,
    opt_in_codex_path: bool,
) -> DiscoveryResult<AgentCommand> {
    let descriptor = descriptor_for(agent_id);
    if registry_agent.id != descriptor.registry_id {
        return Err(DiscoveryError::RegistrySchema(format!(
            "registry entry `{}` does not match expected id `{}`",
            registry_agent.id, descriptor.registry_id
        )));
    }

    validate_user_local_root(user_local_root)?;
    validate_version_segment(&registry_agent.version)?;

    let target = registry_agent
        .binary_for(platform)
        .ok_or_else(|| DiscoveryError::UnsupportedPlatform {
            agent: registry_agent.id.clone(),
            platform: platform.to_owned(),
        })?;
    let rel_cmd = validate_relative_cmd(&target.cmd)?;
    let install_dir = user_local_root
        .join(&registry_agent.id)
        .join(&registry_agent.version);
    let executable = install_dir.join(rel_cmd);

    let meta = std::fs::metadata(&executable)
        .map_err(|_| DiscoveryError::MissingExecutable(executable.clone()))?;
    if !meta.is_file() {
        return Err(DiscoveryError::NotAFile(executable));
    }
    if !is_valid_executable_file(&executable, None) {
        return Err(DiscoveryError::NotExecutable(executable));
    }

    ensure_contained(&install_dir, &executable)?;

    let mut command = AgentCommand {
        name: descriptor.display_name.to_owned(),
        executable,
        args: target.args.clone(),
        env: BTreeMap::new(),
    };

    if let Some(cli_path) = existing_cli {
        match agent_id {
            AgentId::ClaudeCode => {
                command = with_claude_code_executable(command, cli_path)?;
            }
            AgentId::Codex if opt_in_codex_path => {
                command = with_codex_path(command, cli_path)?;
            }
            _ => {}
        }
    }

    Ok(command)
}

/// Attach a validated existing `claude` executable path via
/// `CLAUDE_CODE_EXECUTABLE`, as documented by
/// `@agentclientprotocol/claude-agent-acp`.
pub fn with_claude_code_executable(
    mut command: AgentCommand,
    claude_cli: &Path,
) -> DiscoveryResult<AgentCommand> {
    validate_existing_cli_override(claude_cli)?;
    command.env.insert(
        "CLAUDE_CODE_EXECUTABLE".to_owned(),
        claude_cli.display().to_string(),
    );
    Ok(command)
}

/// Attach a validated existing `codex` executable path via `CODEX_PATH`, as
/// documented by `@agentclientprotocol/codex-acp` (caller is responsible for
/// ensuring the binary meets the adapter's `minimumCodexVersion`).
pub fn with_codex_path(
    mut command: AgentCommand,
    codex_cli: &Path,
) -> DiscoveryResult<AgentCommand> {
    validate_existing_cli_override(codex_cli)?;
    command
        .env
        .insert("CODEX_PATH".to_owned(), codex_cli.display().to_string());
    Ok(command)
}

/// Compute SHA-256 over in-memory archive bytes and compare against an
/// expected 64-character hex digest.
pub fn verify_archive_sha256(bytes: &[u8], expected_hex: &str) -> DiscoveryResult<()> {
    validate_sha256_hex(expected_hex)?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = hex_lower(&hasher.finalize());
    compare_hex_digest(expected_hex, &actual)
}

/// Stream a user-downloaded archive file through SHA-256 and compare against
/// an expected 64-character hex digest.
pub fn verify_archive_file_sha256(archive_path: &Path, expected_hex: &str) -> DiscoveryResult<()> {
    validate_sha256_hex(expected_hex)?;
    let mut file = File::open(archive_path).map_err(|err| DiscoveryError::Io {
        path: archive_path.to_path_buf(),
        message: err.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|err| DiscoveryError::Io {
            path: archive_path.to_path_buf(),
            message: err.to_string(),
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex_lower(&hasher.finalize());
    compare_hex_digest(expected_hex, &actual)
}

/// Reject relative, traversal-containing, or global/system installation roots.
pub fn validate_user_local_root(root: &Path) -> DiscoveryResult<()> {
    if root.as_os_str().is_empty() {
        return Err(DiscoveryError::EmptyExecutable);
    }
    if root.to_string_lossy().contains('\0') {
        return Err(DiscoveryError::InvalidExecutablePath(root.to_path_buf()));
    }
    if !root.is_absolute() {
        return Err(DiscoveryError::RelativeExecutable(root.to_path_buf()));
    }
    if root.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(DiscoveryError::InvalidExecutablePath(root.to_path_buf()));
    }
    if is_global_system_dir(root) {
        return Err(DiscoveryError::GlobalInstallDirRejected(root.to_path_buf()));
    }
    Ok(())
}

/// Reject absolute paths, drive prefixes, NUL bytes, or `..` components in a
/// registry manifest's binary `cmd` field.
pub fn validate_relative_cmd(cmd: &str) -> DiscoveryResult<PathBuf> {
    if cmd.is_empty() || cmd.contains('\0') {
        return Err(DiscoveryError::InvalidRelativeCommand(cmd.to_owned()));
    }
    if cmd.starts_with('/') || cmd.starts_with('\\') {
        return Err(DiscoveryError::InvalidRelativeCommand(cmd.to_owned()));
    }
    let path = Path::new(cmd);
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DiscoveryError::InvalidRelativeCommand(cmd.to_owned()));
            }
        }
    }
    if !has_normal {
        return Err(DiscoveryError::InvalidRelativeCommand(cmd.to_owned()));
    }
    Ok(path.to_path_buf())
}

/// Non-executing probe for an already-placed user-local adapter binary under
/// an explicit caller-supplied `local_root`. Checks `<local_root>/<id>/` and
/// one level of `<local_root>/<id>/<version>/` subdirectories.
pub(crate) fn probe_local_adapter_root(
    descriptor: &AgentDescriptor,
    local_root: &Path,
) -> Option<PathBuf> {
    if validate_user_local_root(local_root).is_err() {
        return None;
    }
    let adapter_dir = local_root.join(descriptor.registry_id);
    if !adapter_dir.is_dir() {
        return None;
    }

    if let Some(found) = find_adapter_in_dir(&adapter_dir, &adapter_dir, descriptor) {
        return Some(found);
    }

    // Check versioned subdirectories in descending lexicographic order.
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&adapter_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs.reverse();

    for subdir in subdirs {
        if ensure_contained(&adapter_dir, &subdir).is_err() {
            continue;
        }
        if let Some(found) = find_adapter_in_dir(&adapter_dir, &subdir, descriptor) {
            return Some(found);
        }
    }
    None
}

fn find_adapter_in_dir(
    root_guard: &Path,
    dir: &Path,
    descriptor: &AgentDescriptor,
) -> Option<PathBuf> {
    #[cfg(windows)]
    let exts: &[&str] = &[".exe", ".com", ".bat", ".cmd"];
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    for adapter in descriptor.adapter_executables {
        for ext in exts {
            let candidate = dir.join(format!("{adapter}{ext}"));
            if is_valid_executable_file(&candidate, None)
                && ensure_contained(root_guard, &candidate).is_ok()
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn validate_existing_cli_override(path: &Path) -> DiscoveryResult<()> {
    if path.as_os_str().is_empty() {
        return Err(DiscoveryError::EmptyExecutable);
    }
    if path.to_string_lossy().contains('\0') {
        return Err(DiscoveryError::InvalidExecutablePath(path.to_path_buf()));
    }
    if !path.is_absolute() {
        return Err(DiscoveryError::RelativeExecutable(path.to_path_buf()));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(DiscoveryError::InvalidExecutablePath(path.to_path_buf()));
    }
    let meta = std::fs::metadata(path)
        .map_err(|_| DiscoveryError::MissingExecutable(path.to_path_buf()))?;
    if !meta.is_file() {
        return Err(DiscoveryError::NotAFile(path.to_path_buf()));
    }
    if !is_valid_executable_file(path, None) {
        return Err(DiscoveryError::NotExecutable(path.to_path_buf()));
    }
    Ok(())
}

fn validate_version_segment(version: &str) -> DiscoveryResult<()> {
    if version.is_empty()
        || version.contains('/')
        || version.contains('\\')
        || version.contains('\0')
        || version == "."
        || version == ".."
    {
        return Err(DiscoveryError::RegistrySchema(format!(
            "invalid version directory segment `{version}`"
        )));
    }
    Ok(())
}

fn ensure_contained(base: &Path, candidate: &Path) -> DiscoveryResult<()> {
    let canon_base = std::fs::canonicalize(base).map_err(|err| DiscoveryError::Io {
        path: base.to_path_buf(),
        message: err.to_string(),
    })?;
    let canon_candidate = std::fs::canonicalize(candidate).map_err(|err| DiscoveryError::Io {
        path: candidate.to_path_buf(),
        message: err.to_string(),
    })?;
    if !canon_candidate.starts_with(&canon_base) {
        return Err(DiscoveryError::PathEscape {
            base: canon_base,
            candidate: canon_candidate,
        });
    }
    Ok(())
}

fn is_global_system_dir(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let trimmed = normalized.trim_end_matches('/');

    if trimmed.is_empty() {
        return true;
    }

    // Unix global roots.
    for prefix in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/opt", "/etc", "/system", "/applications"] {
        if trimmed == prefix || trimmed.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }

    // Windows global roots (e.g. c:/windows, c:/program files, c:/programdata).
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        let rest = &trimmed[2..];
        if rest.is_empty() {
            return true;
        }
        for prefix in ["/windows", "/program files", "/program files (x86)", "/programdata"] {
            if rest == prefix || rest.starts_with(&format!("{prefix}/")) {
                return true;
            }
        }
    }
    false
}

fn validate_sha256_hex(hex: &str) -> DiscoveryResult<()> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DiscoveryError::InvalidSha256(hex.to_owned()));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compare_hex_digest(expected: &str, actual: &str) -> DiscoveryResult<()> {
    if !expected.eq_ignore_ascii_case(actual) {
        return Err(DiscoveryError::ChecksumMismatch {
            expected: expected.to_ascii_lowercase(),
            actual: actual.to_owned(),
        });
    }
    Ok(())
}
