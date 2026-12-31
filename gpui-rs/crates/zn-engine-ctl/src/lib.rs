//! Setting up and steering the Zinc engine on the user's computer: the Word add-in and browser
//! connector, Zotero's ports and settings, start at login and on request, the sockets the OS hands
//! over, and the per-user access token.

#[cfg(not(target_arch = "wasm32"))]
pub mod ai_apps;
pub mod ai_skill;
#[cfg(not(target_arch = "wasm32"))]
pub mod assistant_command;
#[cfg(not(target_arch = "wasm32"))]
pub mod browser_extension;
#[cfg(not(target_arch = "wasm32"))]
pub mod engine_activity;
pub mod integrations;
#[cfg(not(target_arch = "wasm32"))]
pub mod listen_sockets;
#[cfg(not(target_arch = "wasm32"))]
pub mod local_api_keys;
pub mod local_auth;
mod prompts;
pub mod terminal_command;
#[cfg(not(target_arch = "wasm32"))]
pub mod word_addin;
pub mod zotero_compat;

pub use prompts::{
    PendingAssistantCommand, PendingClientPairing, PendingIntegrationDialog, PendingLibraryChange,
    PendingProgramOpen, PendingPrompt, PromptAnswer, clean_claim,
};

/// Standard Zotero / Zinc local connector port.
pub const DEFAULT_CONNECTOR_PORT: u16 = 23119;

/// Standard Zinc local API port (Word COM add-in, Office.js add-in, connector native host).
pub const DEFAULT_API_PORT: u16 = 23120;

/// Resolve the preferred API port from `ZN_PORT`, defaulting to [`DEFAULT_API_PORT`].
pub fn configured_api_port() -> u16 {
    std::env::var("ZN_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_API_PORT)
}

/// Default loopback TCP port for Zotero's Word Processor Integration socket server
/// (LibreOffice Zotero extension and WordCraft).
pub const DEFAULT_WORD_PROCESSOR_PORT: u16 = 23116;
