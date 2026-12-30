//! Finds installed assistants that speak ACP (Agent Client Protocol), and installs the official
//! add-on of those that need one.
//!
//! - Discovery looks at `PATH` (see [`search_path`] for what Zinc adds to it), the user's custom command and Zinc's own add-on folder. It never
//!   starts a program and never reads profiles, credentials or libraries.
//! - An assistant without its add-on is reported with what is missing and is never launched.
//! - [`addon`] is the only part that uses the network, and only after the user asked for it.

#![forbid(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::dbg_macro)]

pub mod addon;
pub mod catalog;
pub mod custom;
pub mod error;
pub mod known;
pub mod path_probe;
pub mod search_path;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use addon::{
    AddonError, AddonFile, AddonHttp, AddonPlan, AddonRequest, NPM_REGISTRY, NpmHttp,
};
pub use catalog::{CatalogDistribution, CatalogEntry, CatalogState, REGISTRY_URL};

pub use custom::{CustomAgentConfig, validate_custom_agent};
pub use error::{DiscoveryError, DiscoveryResult};
pub use known::{
    AgentAvailability, AgentDescriptor, AgentId, AgentStatus, DiscoveryReport, KNOWN_AGENTS,
    descriptor_for,
};
pub use path_probe::{
    find_executable, find_first_executable, is_script_shim, is_valid_executable_file,
};
pub use search_path::add_path;

/// Command specification for launching an already-installed ACP-speaking agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCommand {
    pub name: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Discover runnable, already-installed ACP agents on the current process `PATH`.
///
/// Agents whose CLI is installed without an official ACP adapter are omitted
/// (fail closed). Use [`discover_report`] to inspect missing-adapter guidance.
pub fn discover() -> Vec<AgentCommand> {
    discover_report().commands()
}

/// Discover runnable, already-installed ACP agents using explicit `PATH` and
/// `PATHEXT` values without mutating process environment variables.
pub fn discover_with_env(path: Option<&OsStr>, pathext: Option<&OsStr>) -> Vec<AgentCommand> {
    discover_report_with_env(path, pathext).commands()
}

/// Return full discovery status for all known priority agents on the current
/// process `PATH`, including actionable missing-adapter statuses.
pub fn discover_report() -> DiscoveryReport {
    let path = std::env::var_os("PATH");
    let pathext = std::env::var_os("PATHEXT");
    discover_report_with_env(path.as_deref(), pathext.as_deref())
}

/// Return full discovery status using explicit `PATH` and `PATHEXT` values.
pub fn discover_report_with_env(path: Option<&OsStr>, pathext: Option<&OsStr>) -> DiscoveryReport {
    discover_report_with_custom(path, pathext, &[])
}

/// Return full discovery status for known agents plus validated user custom
/// agent entries. Invalid custom entries fail closed and appear as
/// [`AgentAvailability::InvalidCustomConfig`].
pub fn discover_report_with_custom(
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    custom: &[CustomAgentConfig],
) -> DiscoveryReport {
    discover_report_with_local_root(path, pathext, None, custom)
}

/// Like [`discover_report_with_custom`], and also finds add-ons that [`addon`] installed in
/// `local_adapters_root`. `PATH` comes first.
pub fn discover_report_with_local_root(
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    local_adapters_root: Option<&Path>,
    custom: &[CustomAgentConfig],
) -> DiscoveryReport {
    let mut statuses = Vec::with_capacity(KNOWN_AGENTS.len() + custom.len());

    for descriptor in KNOWN_AGENTS {
        statuses.push(known::probe_known_agent(
            descriptor,
            path,
            pathext,
            local_adapters_root,
        ));
    }

    if let Some(root) = local_adapters_root {
        statuses.extend(catalog::discover_catalog_assistants(root));
    }

    for entry in custom {
        match validate_custom_agent(entry) {
            Ok(command) => {
                let is_shim = is_script_shim(&command.executable);
                statuses.push(AgentStatus {
                    name: command.name.clone(),
                    registry_id: None,
                    availability: AgentAvailability::Ready {
                        command,
                        underlying_cli: None,
                        is_script_shim: is_shim,
                        env_override_used: None,
                    },
                    login_workflow: None,
                    tos_note: Some(
                        "User-configured custom ACP command. Verify it uses an official unmodified agent loop and complies with its Terms of Service."
                            .to_owned(),
                    ),
                });
            }
            Err(err) => {
                statuses.push(AgentStatus {
                    name: if entry.name.trim().is_empty() {
                        "<unnamed custom agent>".to_owned()
                    } else {
                        entry.name.trim().to_owned()
                    },
                    registry_id: None,
                    availability: AgentAvailability::InvalidCustomConfig {
                        reason: err.to_string(),
                    },
                    login_workflow: None,
                    tos_note: None,
                });
            }
        }
    }

    DiscoveryReport { statuses }
}
