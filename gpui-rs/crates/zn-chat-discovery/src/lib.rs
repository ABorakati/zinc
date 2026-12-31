//! Finds installed assistants that speak ACP (Agent Client Protocol), and installs the official
//! add-on of those that need one.
//!
//! - Discovery looks at `PATH` (see [`search_path`] for what Zinc adds to it), the user's custom command and Zinc's own add-on folder. It never
//!   starts a program and never reads profiles, credentials or libraries.
//! - An assistant without its add-on is reported with what is missing and is never launched.
//! - [`addon`] is the only part that uses the network, and only after the user asked for it.
//! - [`own_servers`] keeps an assistant in the chat off the servers of Zinc its user added to it.

#![forbid(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::dbg_macro)]

pub mod addon;
pub mod catalog;
pub mod custom;
pub mod error;
pub mod known;
pub mod own_servers;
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
pub use own_servers::without_own_zinc_servers;
pub use path_probe::{
    find_executable, find_first_executable, is_script_shim, is_valid_executable_file,
};
pub use search_path::add_path;

/// Command specification for launching an already-installed ACP-speaking agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCommand {
    pub name: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Whether `command` starts an assistant in the way that makes it ask before it writes files or
/// runs commands, which is not its default.
pub fn asks_first(command: &AgentCommand) -> bool {
    KNOWN_AGENTS.iter().any(|known| match known.id {
        AgentId::OpenCode => known
            .native_env
            .iter()
            .all(|(key, value)| command.env.get(*key).is_some_and(|set| set == value)),
        AgentId::OhMyPi => known
            .native_acp_args
            .iter()
            .all(|arg| command.args.iter().any(|set| set == arg)),
        _ => false,
    })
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
///
/// A built-in assistant that the user set up before it was built in, from the public list or as
/// their own command, is reported once, and keeps the id it had.
pub fn discover_report_with_local_root(
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    local_adapters_root: Option<&Path>,
    custom: &[CustomAgentConfig],
) -> DiscoveryReport {
    let mut statuses = Vec::with_capacity(KNOWN_AGENTS.len() + custom.len());
    let mut added = local_adapters_root
        .map(catalog::discover_catalog_assistants)
        .unwrap_or_default();
    let custom: Vec<_> = custom
        .iter()
        .map(|entry| (entry, validate_custom_agent(entry)))
        .collect();

    for descriptor in KNOWN_AGENTS {
        let mut status = known::probe_known_agent(descriptor, path, pathext, local_adapters_root);
        // These two could be set up before they were built in.
        if matches!(descriptor.id, AgentId::OpenCode | AgentId::OhMyPi) {
            let copy = added
                .iter()
                .position(|s| s.registry_id.as_deref() == Some(descriptor.registry_id));
            if let Some(ix) = copy {
                let copy = added.remove(ix);
                status.added = copy.is_ready();
                if !status.is_ready() && copy.is_ready() {
                    status.availability = copy.availability;
                    set_env(&mut status, descriptor);
                }
            } else if added.iter().any(|s| is_legacy(descriptor, s))
                || custom
                    .iter()
                    .flat_map(|(_, command)| command)
                    .any(|command| runs(&command.executable, &status, descriptor))
            {
                continue;
            }
        }
        statuses.push(status);
    }

    for mut status in added {
        if let Some(descriptor) = KNOWN_AGENTS.iter().find(|d| is_legacy(d, &status)) {
            set_env(&mut status, descriptor);
        }
        statuses.push(status);
    }

    for (entry, command) in custom {
        match command {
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
                    added: false,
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
                    added: false,
                });
            }
        }
    }

    DiscoveryReport { statuses }
}

fn is_legacy(descriptor: &AgentDescriptor, status: &AgentStatus) -> bool {
    status.is_ready()
        && status
            .registry_id
            .as_deref()
            .is_some_and(|id| descriptor.legacy_ids.contains(&id))
}

/// A copy of a built-in assistant starts the way Zinc starts the one on `PATH`.
fn set_env(status: &mut AgentStatus, descriptor: &AgentDescriptor) {
    if let AgentAvailability::Ready { command, .. } = &mut status.availability {
        command.env.extend(descriptor.env());
    }
}

/// Whether `program` is the built-in assistant's own program, under its name or through a link.
fn runs(program: &Path, status: &AgentStatus, descriptor: &AgentDescriptor) -> bool {
    let named = program
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| {
            descriptor
                .cli_executables
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
        });
    named
        || status.command().is_some_and(|found| {
            matches!(
                (program.canonicalize(), found.executable.canonicalize()),
                (Ok(a), Ok(b)) if a == b
            )
        })
}
