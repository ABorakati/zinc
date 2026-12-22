//! The questions and dialogs the desktop app shows for the engine.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A question waiting for the person's answer.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PendingPrompt {
    ProgramOpen(PendingProgramOpen),
    ClientPairing(PendingClientPairing),
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingPrompt {
    pub fn id(&self) -> &str {
        match self {
            Self::ProgramOpen(prompt) => &prompt.id,
            Self::ClientPairing(prompt) => &prompt.id,
        }
    }
}

/// An in-app confirmation request emitted when a local API caller asks to open an executable or
/// script attachment (`POST /api/attachments/:key/open-external`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingProgramOpen {
    pub id: String,
    pub attachment_key: String,
    pub title: String,
    pub path: String,
}

/// An in-app one-time pairing prompt emitted when an extension or local client calls
/// `POST /api/auth/pair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingClientPairing {
    pub id: String,
    pub client_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// An interactive dialog requested by a connected word processor (Word, LibreOffice, WordCraft).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIntegrationDialog {
    pub id: String,
    pub secret: String,
    /// `"citation"`, `"prefs"`, or `"bibliography"`.
    pub kind: String,
    pub payload: Value,
}
