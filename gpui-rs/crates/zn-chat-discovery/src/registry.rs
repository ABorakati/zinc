//! Typed, metadata-only parser for the official Agent Client Protocol (ACP)
//! Registry (`registry.json` and `agent.json`).
//!
//! This module performs zero network requests, downloads no archives, and
//! executes no packages. Callers may inspect metadata and display available
//! distribution info to the user, who chooses whether to install externally.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DiscoveryError, DiscoveryResult};
use crate::known::KNOWN_AGENTS;

/// Official ACP Registry master index URL (informational metadata only).
pub const OFFICIAL_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Official ACP Registry agent manifest schema URL (informational metadata only).
pub const AGENT_SCHEMA_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/agent.schema.json";

/// Top-level `registry.json` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub version: String,
    pub agents: Vec<RegistryAgent>,
    #[serde(default)]
    pub extensions: Vec<serde_json::Value>,
}

impl RegistryIndex {
    /// Look up an agent entry by its registry ID (e.g. `"claude-acp"`).
    pub fn find(&self, id: &str) -> Option<&RegistryAgent> {
        self.agents.iter().find(|a| a.id == id)
    }

    /// Return entries matching Zinc's priority-ordered known agents that exist
    /// in this registry snapshot.
    pub fn priority_agents(&self) -> Vec<&RegistryAgent> {
        KNOWN_AGENTS
            .iter()
            .filter_map(|d| self.find(d.registry_id))
            .collect()
    }
}

/// Single agent manifest (`agent.json` or an element of `registry.json`'s `agents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub website: Option<String>,
    pub distribution: RegistryDistribution,
}

impl RegistryAgent {
    /// Return binary distribution metadata for a specific platform key
    /// (such as `"windows-x86_64"` or `"darwin-aarch64"`), if published.
    pub fn binary_for(&self, platform: &str) -> Option<&BinaryTarget> {
        self.distribution.binary.get(platform)
    }

    /// Return binary distribution metadata for the current compile target.
    pub fn current_binary(&self) -> Option<&BinaryTarget> {
        current_platform_key().and_then(|key| self.binary_for(key))
    }

    /// Return a pure-metadata summary of distribution options without
    /// downloading or executing anything.
    pub fn describe_distributions(&self, platform: Option<&str>) -> Vec<DistributionSummary> {
        let mut out = Vec::new();
        if let Some(target_platform) = platform
            && let Some(bin) = self.binary_for(target_platform)
        {
            out.push(DistributionSummary::BinaryArchive {
                platform: target_platform.to_owned(),
                archive_url: bin.archive.clone(),
                sha256: bin.sha256.clone(),
                cmd: bin.cmd.clone(),
                args: bin.args.clone(),
            });
        }
        if let Some(npx) = &self.distribution.npx {
            out.push(DistributionSummary::NpxPackage {
                package: npx.package.clone(),
                args: npx.args.clone(),
            });
        }
        if let Some(uvx) = &self.distribution.uvx {
            out.push(DistributionSummary::UvxPackage {
                package: uvx.package.clone(),
                args: uvx.args.clone(),
            });
        }
        out
    }
}

/// Supported distribution metadata variants defined by `agent.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RegistryDistribution {
    #[serde(default)]
    pub binary: BTreeMap<String, BinaryTarget>,
    #[serde(default)]
    pub npx: Option<PackageDistribution>,
    #[serde(default)]
    pub uvx: Option<PackageDistribution>,
}

/// Platform-specific binary archive entry (metadata only; never fetched).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryTarget {
    pub archive: String,
    #[serde(default)]
    pub sha256: Option<String>,
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// npm (`npx`) or PyPI (`uvx`) package entry (metadata only; never executed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDistribution {
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Display-oriented metadata summary of a registry agent's distributions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DistributionSummary {
    BinaryArchive {
        platform: String,
        archive_url: String,
        sha256: Option<String>,
        cmd: String,
        args: Vec<String>,
    },
    NpxPackage {
        package: String,
        args: Vec<String>,
    },
    UvxPackage {
        package: String,
        args: Vec<String>,
    },
}

/// Return the ACP Registry binary platform key for the current compile target.
pub fn current_platform_key() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x86_64")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some("windows-aarch64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("darwin-aarch64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-x86_64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("linux-aarch64")
    } else {
        None
    }
}

/// Parse and validate an ACP `registry.json` index strictly as metadata.
pub fn parse_registry_json(input: &str) -> DiscoveryResult<RegistryIndex> {
    let index: RegistryIndex = serde_json::from_str(input)?;
    validate_registry_version(&index.version)?;

    let mut seen_ids = BTreeSet::new();
    for agent in &index.agents {
        validate_agent(agent)?;
        if !seen_ids.insert(agent.id.as_str()) {
            return Err(DiscoveryError::RegistrySchema(format!(
                "duplicate agent id `{}`",
                agent.id
            )));
        }
    }

    Ok(index)
}

/// Parse and validate a single ACP `agent.json` manifest strictly as metadata.
pub fn parse_agent_manifest_json(input: &str) -> DiscoveryResult<RegistryAgent> {
    let agent: RegistryAgent = serde_json::from_str(input)?;
    validate_agent(&agent)?;
    Ok(agent)
}

fn validate_registry_version(version: &str) -> DiscoveryResult<()> {
    let major = version
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DiscoveryError::UnsupportedRegistryVersion(version.to_owned()))?;
    if major != "1" {
        return Err(DiscoveryError::UnsupportedRegistryVersion(
            version.to_owned(),
        ));
    }
    Ok(())
}

fn validate_agent(agent: &RegistryAgent) -> DiscoveryResult<()> {
    if !is_valid_agent_id(&agent.id) {
        return Err(DiscoveryError::InvalidAgentId(agent.id.clone()));
    }
    if agent.name.trim().is_empty() {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` has empty name",
            agent.id
        )));
    }
    if agent.version.trim().is_empty() {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` has empty version",
            agent.id
        )));
    }
    if agent.description.trim().is_empty() {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` has empty description",
            agent.id
        )));
    }

    let has_binary = !agent.distribution.binary.is_empty();
    let has_npx = agent.distribution.npx.is_some();
    let has_uvx = agent.distribution.uvx.is_some();
    if !has_binary && !has_npx && !has_uvx {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` must specify at least one distribution entry",
            agent.id
        )));
    }

    for (platform, target) in &agent.distribution.binary {
        if platform.trim().is_empty() {
            return Err(DiscoveryError::RegistrySchema(format!(
                "agent `{}` has empty binary platform key",
                agent.id
            )));
        }
        if !target.archive.starts_with("https://") {
            return Err(DiscoveryError::RegistrySchema(format!(
                "agent `{}` binary `{platform}` archive must use https://",
                agent.id
            )));
        }
        if target.cmd.trim().is_empty() {
            return Err(DiscoveryError::RegistrySchema(format!(
                "agent `{}` binary `{platform}` has empty cmd",
                agent.id
            )));
        }
        if let Some(sha) = &target.sha256
            && !is_valid_sha256(sha)
        {
            return Err(DiscoveryError::InvalidSha256(sha.clone()));
        }
    }

    if let Some(npx) = &agent.distribution.npx
        && npx.package.trim().is_empty()
    {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` has empty npx package name",
            agent.id
        )));
    }

    if let Some(uvx) = &agent.distribution.uvx
        && uvx.package.trim().is_empty()
    {
        return Err(DiscoveryError::RegistrySchema(format!(
            "agent `{}` has empty uvx package name",
            agent.id
        )));
    }

    Ok(())
}

/// Official `agent.schema.json` constraint: `^[a-z][a-z0-9-]*$`.
fn is_valid_agent_id(id: &str) -> bool {
    let mut chars = id.bytes();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_valid_sha256(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}
