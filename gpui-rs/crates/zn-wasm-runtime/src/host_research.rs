//! Host side of `zinc:plugin/research@0.1.0` (`plugin-api/wit/research.wit`).
//!
//! Provides a minimal, deny-by-default bridge between an explicitly authorized
//! WASM plugin and the app controller's trusted ACP research workflow runner
//! (which talks to installed, user-signed-in agents through supported ACP and
//! stages immutable save-as-note proposals through `zn-chat-broker`).
//!
//! Security guarantees enforced at this boundary:
//! - **Deny-by-default authorization**: arbitrary plugins receive
//!   `permission-denied("research.workflow")` unless the app controller called
//!   [`crate::PluginHostRuntime::authorize_research_plugin`] for their exact id.
//! - **No agent-launch surface**: requests carry no executable path, CLI flags,
//!   working directory, environment variables, profile dir, or endpoint URL.
//!   `preferred_agent` is validated as a short opaque slug (`[a-z0-9_-]{1,32}`).
//! - **No raw secrets**: tokens, credentials, and filesystem paths never cross
//!   this interface.
//! - **Proposals only, never direct writes**: `stage-note-proposal` accepts
//!   only `draft` proposals from the plugin and rejects any bridge response
//!   whose status is not `pending-approval`.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::sandbox::ComponentImportError;

/// Short WIT interface name (`zinc:plugin/research@0.1.0`).
pub const RESEARCH_IFACE: &str = "research";
/// Permission identifier reported in `permission-denied(...)` errors.
pub const RESEARCH_WORKFLOW_PERMISSION: &str = "research.workflow";

/// Default maximum number of source item keys allowed in one request.
pub const DEFAULT_MAX_RESEARCH_SOURCES: u32 = 32;
/// Hard upper bound enforced by the host even if a bridge advertises higher.
pub const HARD_MAX_RESEARCH_SOURCES: u32 = 64;
/// Default maximum UTF-8 byte length for a workflow prompt.
pub const DEFAULT_MAX_RESEARCH_PROMPT_BYTES: u32 = 16 * 1024;
/// Hard upper bound on prompt size.
pub const HARD_MAX_RESEARCH_PROMPT_BYTES: u32 = 64 * 1024;
/// Maximum comparison criteria strings per request.
pub const MAX_RESEARCH_CRITERIA: usize = 16;
/// Maximum UTF-8 byte length of a single comparison criterion.
pub const MAX_RESEARCH_CRITERION_BYTES: usize = 128;
/// Maximum UTF-8 byte length of an item key.
pub const MAX_RESEARCH_KEY_BYTES: usize = 64;
/// Maximum UTF-8 byte length of `summary-markdown` and `note-proposal.body-markdown`.
pub const MAX_RESEARCH_MARKDOWN_BYTES: usize = 128 * 1024;
/// Maximum UTF-8 byte length of `note-proposal.title`.
pub const MAX_RESEARCH_TITLE_BYTES: usize = 256;
/// Maximum UTF-8 byte length of `note-proposal.rationale`.
pub const MAX_RESEARCH_RATIONALE_BYTES: usize = 1024;
/// Maximum UTF-8 byte length of `preferred-agent` slug.
pub const MAX_PREFERRED_AGENT_BYTES: usize = 32;
/// Maximum UTF-8 byte length of sanitized `agent-label`.
pub const MAX_AGENT_LABEL_BYTES: usize = 64;
/// Maximum comparison rows accepted from a bridge response.
pub const MAX_COMPARISON_ROWS: usize = 32;
/// Maximum citations accepted in top-level or per-cell lists.
pub const MAX_RESEARCH_CITATIONS: usize = 128;

/// Kind of research workflow requested over explicitly selected library sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResearchWorkflowKind {
    CompareSources,
    SynthesizeSources,
    AskSources,
}

impl ResearchWorkflowKind {
    pub const fn as_wit_str(self) -> &'static str {
        match self {
            Self::CompareSources => "compare-sources",
            Self::SynthesizeSources => "synthesize-sources",
            Self::AskSources => "ask-sources",
        }
    }

    pub fn from_wit_str(s: &str) -> Option<Self> {
        match s {
            "compare-sources" => Some(Self::CompareSources),
            "synthesize-sources" => Some(Self::SynthesizeSources),
            "ask-sources" => Some(Self::AskSources),
            _ => None,
        }
    }
}

/// Lifecycle status of a save-as-note proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResearchProposalStatus {
    Draft,
    PendingApproval,
    Approved,
    Committed,
    Rejected,
    Stale,
}

impl ResearchProposalStatus {
    pub const fn as_wit_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingApproval => "pending-approval",
            Self::Approved => "approved",
            Self::Committed => "committed",
            Self::Rejected => "rejected",
            Self::Stale => "stale",
        }
    }

    pub fn from_wit_str(s: &str) -> Option<Self> {
        match s {
            "draft" => Some(Self::Draft),
            "pending-approval" => Some(Self::PendingApproval),
            "approved" => Some(Self::Approved),
            "committed" => Some(Self::Committed),
            "rejected" => Some(Self::Rejected),
            "stale" => Some(Self::Stale),
            _ => None,
        }
    }
}

/// Availability and bounds advertised by the installed [`ResearchWorkflowBridge`].
/// Contains no secrets, credentials, or filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchBridgeCapabilities {
    pub available: bool,
    pub authorized: bool,
    pub supported_workflows: Vec<ResearchWorkflowKind>,
    pub agent_labels: Vec<String>,
    pub max_sources: u32,
    pub max_prompt_bytes: u32,
}

impl ResearchBridgeCapabilities {
    pub fn unavailable(authorized: bool) -> Self {
        Self {
            available: false,
            authorized,
            supported_workflows: Vec::new(),
            agent_labels: Vec::new(),
            max_sources: 0,
            max_prompt_bytes: 0,
        }
    }

    pub fn to_wit_json(&self) -> Value {
        let workflows: Vec<Value> = self
            .supported_workflows
            .iter()
            .map(|w| Value::String(w.as_wit_str().to_owned()))
            .collect();
        let labels: Vec<Value> = self
            .agent_labels
            .iter()
            .filter_map(|l| sanitize_display_label(l).ok())
            .map(Value::String)
            .collect();
        json!({
            "available": self.available,
            "authorized": self.authorized,
            "supportedWorkflows": workflows,
            "agentLabels": labels,
            "maxSources": self.max_sources.min(HARD_MAX_RESEARCH_SOURCES),
            "maxPromptBytes": self.max_prompt_bytes.min(HARD_MAX_RESEARCH_PROMPT_BYTES),
        })
    }
}

/// Bounded workflow request from an authorized plugin to the host controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchWorkflowRequest {
    pub workflow: ResearchWorkflowKind,
    pub library: u32,
    pub sources: Vec<String>,
    pub prompt: String,
    #[serde(default)]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub propose_note: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_agent: Option<String>,
}

/// Verified citation referencing an in-scope source item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchCitationRef {
    pub item_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

impl ResearchCitationRef {
    fn to_wit_json(&self) -> Value {
        json!({
            "itemKey": self.item_key,
            "locator": self.locator,
            "excerpt": self.excerpt,
        })
    }
}

/// One cell of a structured comparison matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchComparisonCell {
    pub item_key: String,
    pub value: String,
    #[serde(default)]
    pub citations: Vec<ResearchCitationRef>,
}

impl ResearchComparisonCell {
    fn to_wit_json(&self) -> Value {
        json!({
            "itemKey": self.item_key,
            "value": self.value,
            "citations": self.citations.iter().map(ResearchCitationRef::to_wit_json).collect::<Vec<_>>(),
        })
    }
}

/// One dimension/row of a structured comparison matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchComparisonRow {
    pub criterion: String,
    #[serde(default)]
    pub cells: Vec<ResearchComparisonCell>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<String>,
}

impl ResearchComparisonRow {
    fn to_wit_json(&self) -> Value {
        json!({
            "criterion": self.criterion,
            "cells": self.cells.iter().map(ResearchComparisonCell::to_wit_json).collect::<Vec<_>>(),
            "synthesis": self.synthesis,
        })
    }
}

/// Immutable save-as-note proposal (never writes directly to the library).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchNoteProposal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<String>,
    pub target_item: String,
    pub title: String,
    pub body_markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub status: ResearchProposalStatus,
}

impl ResearchNoteProposal {
    pub fn to_wit_json(&self) -> Value {
        json!({
            "proposalId": self.proposal_id,
            "targetItem": self.target_item,
            "title": self.title,
            "bodyMarkdown": self.body_markdown,
            "rationale": self.rationale,
            "baseRevision": self.base_revision.map(|n| json!({ "$big": n.to_string() })),
            "digest": self.digest,
            "status": self.status.as_wit_str(),
        })
    }
}

/// Structured output returned from a host-mediated research workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchWorkflowResult {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    pub summary_markdown: String,
    #[serde(default)]
    pub comparison: Vec<ResearchComparisonRow>,
    #[serde(default)]
    pub citations: Vec<ResearchCitationRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_proposal: Option<ResearchNoteProposal>,
}

impl ResearchWorkflowResult {
    pub fn to_wit_json(&self) -> Value {
        json!({
            "requestId": self.request_id,
            "agentLabel": self.agent_label,
            "summaryMarkdown": self.summary_markdown,
            "comparison": self.comparison.iter().map(ResearchComparisonRow::to_wit_json).collect::<Vec<_>>(),
            "citations": self.citations.iter().map(ResearchCitationRef::to_wit_json).collect::<Vec<_>>(),
            "noteProposal": self.note_proposal.as_ref().map(ResearchNoteProposal::to_wit_json),
        })
    }
}

/// Typed error returned by a [`ResearchWorkflowBridge`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResearchBridgeError {
    InvalidArgument(String),
    NotFound(String),
    PermissionDenied(String),
    Conflict(String),
    LimitExceeded(String),
    Timeout,
    Cancelled,
    Unavailable(String),
    Internal(String),
}

impl ResearchBridgeError {
    pub fn into_import_error(self) -> ComponentImportError {
        match self {
            Self::InvalidArgument(m) => ComponentImportError::invalid_argument(m),
            Self::NotFound(m) => ComponentImportError::not_found(m),
            Self::PermissionDenied(m) => ComponentImportError::permission_denied(&m),
            Self::Conflict(m) => ComponentImportError::wit("conflict", m),
            Self::LimitExceeded(m) => ComponentImportError::limit_exceeded(m),
            Self::Timeout => ComponentImportError::Wit(json!({ "tag": "timeout" })),
            Self::Cancelled => ComponentImportError::Wit(json!({ "tag": "cancelled" })),
            Self::Unavailable(m) => ComponentImportError::unavailable(m),
            Self::Internal(m) => ComponentImportError::wit("internal", m),
        }
    }
}

/// App-controller-supplied host bridge for running research workflows over
/// installed ACP agents and staging immutable save-as-note proposals.
///
/// Implementations must:
/// - Run only official, user-signed-in ACP agent loops under host policy.
/// - Never pass raw secrets, credentials, tokens, or filesystem paths back.
/// - Enforce source scope inside the broker (`zn-chat-broker`) so only items
///   in `request.sources` are read or referenced.
/// - Never write directly to the library in `stage_note_proposal`: always
///   stage for explicit user approval and return `ResearchProposalStatus::PendingApproval`.
pub trait ResearchWorkflowBridge: Send + Sync {
    /// Return sanitized capabilities and bounds (no secrets or paths).
    fn capabilities(&self) -> ResearchBridgeCapabilities;

    /// Execute a bounded research workflow for an explicitly authorized plugin.
    fn run_workflow(
        &self,
        plugin_id: &str,
        request: &ResearchWorkflowRequest,
    ) -> Result<ResearchWorkflowResult, ResearchBridgeError>;

    /// Stage an immutable save-as-note proposal for explicit host approval.
    fn stage_note_proposal(
        &self,
        plugin_id: &str,
        library_id: u32,
        proposal: &ResearchNoteProposal,
    ) -> Result<ResearchNoteProposal, ResearchBridgeError>;
}

/// Host state storing the optional [`ResearchWorkflowBridge`] and the
/// deny-by-default allowlist of plugin ids authorized to invoke it.
#[derive(Clone, Default)]
pub struct ResearchHostState {
    inner: Arc<Mutex<ResearchHostInner>>,
}

#[derive(Default)]
struct ResearchHostInner {
    bridge: Option<Arc<dyn ResearchWorkflowBridge>>,
    authorized_plugins: BTreeSet<String>,
}

impl ResearchHostState {
    pub fn set_bridge(&self, bridge: Option<Arc<dyn ResearchWorkflowBridge>>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.bridge = bridge;
        }
    }

    pub fn bridge(&self) -> Option<Arc<dyn ResearchWorkflowBridge>> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.bridge.clone())
    }

    pub fn authorize_plugin(&self, plugin_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.authorized_plugins.insert(plugin_id.to_owned());
        }
    }

    pub fn revoke_plugin(&self, plugin_id: &str) -> bool {
        self.inner
            .lock()
            .map(|mut inner| inner.authorized_plugins.remove(plugin_id))
            .unwrap_or(false)
    }

    pub fn is_authorized(&self, plugin_id: &str) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.authorized_plugins.contains(plugin_id))
            .unwrap_or(false)
    }

    pub fn authorized_plugins(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|inner| inner.authorized_plugins.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn contains_nul(s: &str) -> bool {
    s.as_bytes().contains(&0)
}

fn validate_item_key(raw: &str, field: &str) -> Result<String, ComponentImportError> {
    if raw.is_empty() || raw.len() > MAX_RESEARCH_KEY_BYTES {
        return Err(ComponentImportError::invalid_argument(format!(
            "{field}: invalid item key length"
        )));
    }
    if raw == "." || raw == ".." || raw.contains("..") {
        return Err(ComponentImportError::invalid_argument(format!(
            "{field}: invalid item key"
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ComponentImportError::invalid_argument(format!(
            "{field}: item key contains disallowed characters"
        )));
    }
    Ok(raw.to_owned())
}

fn validate_preferred_agent(raw: &str) -> Result<String, ComponentImportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PREFERRED_AGENT_BYTES {
        return Err(ComponentImportError::invalid_argument(
            "preferredAgent: must be 1..=32 safe slug bytes",
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(ComponentImportError::invalid_argument(
            "preferredAgent: must match [a-z0-9_-]+ (no paths, flags, or commands)",
        ));
    }
    Ok(trimmed.to_owned())
}

fn sanitize_display_label(raw: &str) -> Result<String, ComponentImportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_AGENT_LABEL_BYTES || contains_nul(trimmed) {
        return Err(ComponentImportError::wit(
            "internal",
            "bridge returned invalid agent label",
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('=') {
        return Err(ComponentImportError::wit(
            "internal",
            "bridge returned unsafe agent label",
        ));
    }
    Ok(trimmed.to_owned())
}

fn parse_opt_string(obj: &Map<String, Value>, camel: &str, kebab: &str) -> Option<String> {
    obj.get(camel)
        .or_else(|| obj.get(kebab))
        .and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
}

fn parse_opt_u64(
    obj: &Map<String, Value>,
    camel: &str,
    kebab: &str,
) -> Result<Option<u64>, ComponentImportError> {
    let Some(v) = obj.get(camel).or_else(|| obj.get(kebab)) else {
        return Ok(None);
    };
    match v {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_u64().map(Some).ok_or_else(|| {
            ComponentImportError::invalid_argument(format!("{camel}: expected u64"))
        }),
        Value::Object(m) => m
            .get("$big")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ComponentImportError::invalid_argument(format!("{camel}: expected u64"))
            })?
            .parse::<u64>()
            .map(Some)
            .map_err(|_| ComponentImportError::invalid_argument(format!("{camel}: bad u64"))),
        _ => Err(ComponentImportError::invalid_argument(format!(
            "{camel}: expected u64"
        ))),
    }
}

fn parse_workflow_request(
    value: &Value,
    max_sources: u32,
    max_prompt_bytes: u32,
) -> Result<ResearchWorkflowRequest, ComponentImportError> {
    let obj = value
        .as_object()
        .ok_or_else(|| ComponentImportError::invalid_argument("request: expected object"))?;
    let wf_str = obj.get("workflow").and_then(Value::as_str).ok_or_else(|| {
        ComponentImportError::invalid_argument("request.workflow: missing string")
    })?;
    let workflow = ResearchWorkflowKind::from_wit_str(wf_str).ok_or_else(|| {
        ComponentImportError::invalid_argument(format!("request.workflow: unknown kind '{wf_str}'"))
    })?;

    let library = obj
        .get("library")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| ComponentImportError::invalid_argument("request.library: expected u32"))?;
    if library == 0 {
        return Err(ComponentImportError::invalid_argument(
            "request.library: must be >= 1",
        ));
    }

    let raw_sources = obj
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| ComponentImportError::invalid_argument("request.sources: expected list"))?;
    if raw_sources.is_empty() {
        return Err(ComponentImportError::invalid_argument(
            "request.sources: must contain at least one item key",
        ));
    }
    let effective_max_sources = max_sources.min(HARD_MAX_RESEARCH_SOURCES) as usize;
    if raw_sources.len() > effective_max_sources {
        return Err(ComponentImportError::limit_exceeded(format!(
            "request.sources: exceeds max {effective_max_sources}"
        )));
    }
    let mut sources = Vec::with_capacity(raw_sources.len());
    let mut seen = HashSet::with_capacity(raw_sources.len());
    for (idx, v) in raw_sources.iter().enumerate() {
        let s = v.as_str().ok_or_else(|| {
            ComponentImportError::invalid_argument(format!(
                "request.sources[{idx}]: expected string"
            ))
        })?;
        let key = validate_item_key(s, "request.sources")?;
        if seen.insert(key.clone()) {
            sources.push(key);
        }
    }

    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("request.prompt: expected string"))?;
    if prompt.trim().is_empty() || contains_nul(prompt) {
        return Err(ComponentImportError::invalid_argument(
            "request.prompt: must be non-empty and contain no NUL bytes",
        ));
    }
    let effective_max_prompt = max_prompt_bytes.min(HARD_MAX_RESEARCH_PROMPT_BYTES) as usize;
    if prompt.len() > effective_max_prompt {
        return Err(ComponentImportError::limit_exceeded(format!(
            "request.prompt: exceeds {effective_max_prompt} bytes"
        )));
    }

    let mut criteria = Vec::new();
    if let Some(raw_criteria) = obj.get("criteria") {
        let arr = raw_criteria.as_array().ok_or_else(|| {
            ComponentImportError::invalid_argument("request.criteria: expected list")
        })?;
        if arr.len() > MAX_RESEARCH_CRITERIA {
            return Err(ComponentImportError::limit_exceeded(format!(
                "request.criteria: exceeds max {MAX_RESEARCH_CRITERIA}"
            )));
        }
        for v in arr {
            let s = v.as_str().ok_or_else(|| {
                ComponentImportError::invalid_argument("request.criteria: expected string")
            })?;
            let t = s.trim();
            if t.is_empty() || contains_nul(t) || t.len() > MAX_RESEARCH_CRITERION_BYTES {
                return Err(ComponentImportError::invalid_argument(
                    "request.criteria: invalid entry",
                ));
            }
            criteria.push(t.to_owned());
        }
    }

    let propose_note = obj
        .get("proposeNote")
        .or_else(|| obj.get("propose-note"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let target_item = match parse_opt_string(obj, "targetItem", "target-item") {
        None => None,
        Some(raw) => {
            let key = validate_item_key(&raw, "request.targetItem")?;
            if !seen.contains(&key) {
                return Err(ComponentImportError::invalid_argument(
                    "request.targetItem: must be one of request.sources",
                ));
            }
            Some(key)
        }
    };

    let preferred_agent = match parse_opt_string(obj, "preferredAgent", "preferred-agent") {
        None => None,
        Some(raw) => Some(validate_preferred_agent(&raw)?),
    };

    Ok(ResearchWorkflowRequest {
        workflow,
        library,
        sources,
        prompt: prompt.to_owned(),
        criteria,
        propose_note,
        target_item,
        preferred_agent,
    })
}

fn parse_note_proposal(value: &Value) -> Result<ResearchNoteProposal, ComponentImportError> {
    let obj = value
        .as_object()
        .ok_or_else(|| ComponentImportError::invalid_argument("proposal: expected object"))?;
    let target_raw = obj
        .get("targetItem")
        .or_else(|| obj.get("target-item"))
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("proposal.targetItem: required"))?;
    let target_item = validate_item_key(target_raw, "proposal.targetItem")?;

    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("proposal.title: required"))?;
    if title.trim().is_empty() || contains_nul(title) || title.len() > MAX_RESEARCH_TITLE_BYTES {
        return Err(ComponentImportError::invalid_argument(
            "proposal.title: must be non-empty, NUL-free, and <= 256 bytes",
        ));
    }

    let body_markdown = obj
        .get("bodyMarkdown")
        .or_else(|| obj.get("body-markdown"))
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("proposal.bodyMarkdown: required"))?;
    if body_markdown.trim().is_empty() || contains_nul(body_markdown) {
        return Err(ComponentImportError::invalid_argument(
            "proposal.bodyMarkdown: must be non-empty and NUL-free",
        ));
    }
    if body_markdown.len() > MAX_RESEARCH_MARKDOWN_BYTES {
        return Err(ComponentImportError::limit_exceeded(format!(
            "proposal.bodyMarkdown: exceeds {MAX_RESEARCH_MARKDOWN_BYTES} bytes"
        )));
    }

    let rationale = parse_opt_string(obj, "rationale", "rationale");
    if let Some(r) = &rationale
        && (contains_nul(r) || r.len() > MAX_RESEARCH_RATIONALE_BYTES)
    {
        return Err(ComponentImportError::invalid_argument(
            "proposal.rationale: invalid value",
        ));
    }

    let status_str = obj
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("proposal.status: required"))?;
    let status = ResearchProposalStatus::from_wit_str(status_str).ok_or_else(|| {
        ComponentImportError::invalid_argument(format!("proposal.status: unknown '{status_str}'"))
    })?;
    if status != ResearchProposalStatus::Draft {
        return Err(ComponentImportError::invalid_argument(
            "proposal.status: plugins may only submit draft proposals for staging",
        ));
    }

    let base_revision = parse_opt_u64(obj, "baseRevision", "base-revision")?;

    Ok(ResearchNoteProposal {
        // Ignore any plugin-supplied id/digest; the trusted host broker assigns them.
        proposal_id: None,
        target_item,
        title: title.trim().to_owned(),
        body_markdown: body_markdown.to_owned(),
        rationale,
        base_revision,
        digest: None,
        status,
    })
}

fn validate_citations(
    citations: &[ResearchCitationRef],
    allowed: &HashSet<&str>,
) -> Result<(), ComponentImportError> {
    if citations.len() > MAX_RESEARCH_CITATIONS {
        return Err(ComponentImportError::wit(
            "limit-exceeded",
            "bridge returned too many citations",
        ));
    }
    for c in citations {
        if !allowed.contains(c.item_key.as_str()) {
            return Err(ComponentImportError::wit(
                "internal",
                "bridge returned citation outside requested sources",
            ));
        }
        if c.locator.as_deref().is_some_and(contains_nul)
            || c.excerpt.as_deref().is_some_and(contains_nul)
        {
            return Err(ComponentImportError::wit(
                "internal",
                "bridge returned NUL byte in citation",
            ));
        }
    }
    Ok(())
}

fn validate_workflow_result(
    request: &ResearchWorkflowRequest,
    mut result: ResearchWorkflowResult,
) -> Result<ResearchWorkflowResult, ComponentImportError> {
    if result.request_id.trim().is_empty() || contains_nul(&result.request_id) {
        return Err(ComponentImportError::wit(
            "internal",
            "bridge returned empty or invalid request id",
        ));
    }
    if let Some(label) = result.agent_label.take() {
        result.agent_label = Some(sanitize_display_label(&label)?);
    }
    if contains_nul(&result.summary_markdown)
        || result.summary_markdown.len() > MAX_RESEARCH_MARKDOWN_BYTES
    {
        return Err(ComponentImportError::wit(
            "limit-exceeded",
            "bridge returned invalid or oversized summary",
        ));
    }
    if result.comparison.len() > MAX_COMPARISON_ROWS {
        return Err(ComponentImportError::wit(
            "limit-exceeded",
            "bridge returned too many comparison rows",
        ));
    }

    let allowed: HashSet<&str> = request.sources.iter().map(String::as_str).collect();
    validate_citations(&result.citations, &allowed)?;
    for row in &result.comparison {
        if contains_nul(&row.criterion) || row.synthesis.as_deref().is_some_and(contains_nul) {
            return Err(ComponentImportError::wit(
                "internal",
                "bridge returned NUL byte in comparison row",
            ));
        }
        for cell in &row.cells {
            if !allowed.contains(cell.item_key.as_str()) {
                return Err(ComponentImportError::wit(
                    "internal",
                    "bridge returned comparison cell outside requested sources",
                ));
            }
            if contains_nul(&cell.value) {
                return Err(ComponentImportError::wit(
                    "internal",
                    "bridge returned NUL byte in comparison cell",
                ));
            }
            validate_citations(&cell.citations, &allowed)?;
        }
    }
    if let Some(prop) = &result.note_proposal {
        if !allowed.contains(prop.target_item.as_str()) {
            return Err(ComponentImportError::wit(
                "internal",
                "bridge returned note proposal outside requested sources",
            ));
        }
        if prop.status == ResearchProposalStatus::Committed {
            return Err(ComponentImportError::wit(
                "internal",
                "workflow bridge must not auto-commit note proposals",
            ));
        }
        if contains_nul(&prop.title)
            || contains_nul(&prop.body_markdown)
            || prop.body_markdown.len() > MAX_RESEARCH_MARKDOWN_BYTES
            || prop.title.len() > MAX_RESEARCH_TITLE_BYTES
        {
            return Err(ComponentImportError::wit(
                "internal",
                "bridge returned invalid note proposal",
            ));
        }
    }
    Ok(result)
}

/// Dispatch an import call on `zinc:plugin/research@0.1.0`.
///
/// Returns `Ok(None)` if `func` is not part of `interface research`.
pub fn dispatch_research_import(
    state: &ResearchHostState,
    plugin_id: &str,
    func: &str,
    args: &[Value],
) -> Result<Option<Value>, ComponentImportError> {
    match func {
        "capabilities" => {
            let authorized = state.is_authorized(plugin_id);
            let Some(bridge) = state.bridge() else {
                return Ok(Some(
                    ResearchBridgeCapabilities::unavailable(authorized).to_wit_json(),
                ));
            };
            let mut caps = bridge.capabilities();
            caps.authorized = authorized;
            if !authorized {
                caps.agent_labels.clear();
                caps.supported_workflows.clear();
                caps.max_sources = 0;
                caps.max_prompt_bytes = 0;
            }
            Ok(Some(caps.to_wit_json()))
        }
        "run-workflow" => {
            if !state.is_authorized(plugin_id) {
                return Err(ComponentImportError::permission_denied(
                    RESEARCH_WORKFLOW_PERMISSION,
                ));
            }
            let Some(bridge) = state.bridge() else {
                return Err(ComponentImportError::unavailable(
                    "research workflow bridge is not configured",
                ));
            };
            let caps = bridge.capabilities();
            if !caps.available {
                return Err(ComponentImportError::unavailable(
                    "research workflow bridge is currently unavailable",
                ));
            }
            let raw_req = args.first().ok_or_else(|| {
                ComponentImportError::invalid_argument("run-workflow requires a request")
            })?;
            let max_sources = if caps.max_sources == 0 {
                DEFAULT_MAX_RESEARCH_SOURCES
            } else {
                caps.max_sources
            };
            let max_prompt = if caps.max_prompt_bytes == 0 {
                DEFAULT_MAX_RESEARCH_PROMPT_BYTES
            } else {
                caps.max_prompt_bytes
            };
            let request = parse_workflow_request(raw_req, max_sources, max_prompt)?;
            if !caps.supported_workflows.is_empty()
                && !caps.supported_workflows.contains(&request.workflow)
            {
                return Err(ComponentImportError::unavailable(format!(
                    "workflow '{}' is not supported by the installed bridge",
                    request.workflow.as_wit_str()
                )));
            }
            let result = bridge
                .run_workflow(plugin_id, &request)
                .map_err(ResearchBridgeError::into_import_error)?;
            let validated = validate_workflow_result(&request, result)?;
            Ok(Some(validated.to_wit_json()))
        }
        "stage-note-proposal" => {
            if !state.is_authorized(plugin_id) {
                return Err(ComponentImportError::permission_denied(
                    RESEARCH_WORKFLOW_PERMISSION,
                ));
            }
            let Some(bridge) = state.bridge() else {
                return Err(ComponentImportError::unavailable(
                    "research workflow bridge is not configured",
                ));
            };
            let library_id = args
                .first()
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| {
                    ComponentImportError::invalid_argument("library: expected u32 >= 1")
                })?;
            if library_id == 0 {
                return Err(ComponentImportError::invalid_argument(
                    "library: must be >= 1",
                ));
            }
            let raw_prop = args.get(1).ok_or_else(|| {
                ComponentImportError::invalid_argument("stage-note-proposal requires a proposal")
            })?;
            let proposal = parse_note_proposal(raw_prop)?;
            let staged = bridge
                .stage_note_proposal(plugin_id, library_id, &proposal)
                .map_err(ResearchBridgeError::into_import_error)?;
            if staged.status != ResearchProposalStatus::PendingApproval {
                return Err(ComponentImportError::wit(
                    "internal",
                    "bridge must stage note proposals with status pending-approval",
                ));
            }
            if staged
                .proposal_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
            {
                return Err(ComponentImportError::wit(
                    "internal",
                    "bridge returned staged proposal without proposal-id",
                ));
            }
            if staged.target_item != proposal.target_item {
                return Err(ComponentImportError::wit(
                    "internal",
                    "bridge altered note proposal target-item",
                ));
            }
            Ok(Some(staged.to_wit_json()))
        }
        _ => Ok(None),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::path::Path;

    struct StubBridge {
        auto_commit: bool,
        leak_out_of_scope_citation: bool,
    }

    impl ResearchWorkflowBridge for StubBridge {
        fn capabilities(&self) -> ResearchBridgeCapabilities {
            ResearchBridgeCapabilities {
                available: true,
                authorized: false,
                supported_workflows: vec![
                    ResearchWorkflowKind::CompareSources,
                    ResearchWorkflowKind::SynthesizeSources,
                    ResearchWorkflowKind::AskSources,
                ],
                agent_labels: vec!["Claude Code".to_owned(), "Codex".to_owned()],
                max_sources: 10,
                max_prompt_bytes: 8192,
            }
        }

        fn run_workflow(
            &self,
            _plugin_id: &str,
            request: &ResearchWorkflowRequest,
        ) -> Result<ResearchWorkflowResult, ResearchBridgeError> {
            let cited = if self.leak_out_of_scope_citation {
                "LEAKED99".to_owned()
            } else {
                request.sources[0].clone()
            };
            Ok(ResearchWorkflowResult {
                request_id: "req_test_1".to_owned(),
                agent_label: Some("Claude Code".to_owned()),
                summary_markdown: format!("Compared {} sources.", request.sources.len()),
                comparison: vec![ResearchComparisonRow {
                    criterion: "Method".to_owned(),
                    cells: request
                        .sources
                        .iter()
                        .map(|k| ResearchComparisonCell {
                            item_key: k.clone(),
                            value: format!("Method for {k}"),
                            citations: vec![ResearchCitationRef {
                                item_key: cited.clone(),
                                locator: Some("p=2".to_owned()),
                                excerpt: Some("sample excerpt".to_owned()),
                            }],
                        })
                        .collect(),
                    synthesis: Some("Both use empirical evaluation.".to_owned()),
                }],
                citations: vec![ResearchCitationRef {
                    item_key: cited,
                    locator: Some("p=2".to_owned()),
                    excerpt: None,
                }],
                note_proposal: request.propose_note.then(|| ResearchNoteProposal {
                    proposal_id: Some("prop_draft_1".to_owned()),
                    target_item: request
                        .target_item
                        .clone()
                        .unwrap_or_else(|| request.sources[0].clone()),
                    title: "Comparison Note".to_owned(),
                    body_markdown: "## Comparison\n\n- Finding".to_owned(),
                    rationale: Some("Save comparison for review".to_owned()),
                    base_revision: Some(3),
                    digest: Some("abc123".to_owned()),
                    status: if self.auto_commit {
                        ResearchProposalStatus::Committed
                    } else {
                        ResearchProposalStatus::PendingApproval
                    },
                }),
            })
        }

        fn stage_note_proposal(
            &self,
            _plugin_id: &str,
            _library_id: u32,
            proposal: &ResearchNoteProposal,
        ) -> Result<ResearchNoteProposal, ResearchBridgeError> {
            Ok(ResearchNoteProposal {
                proposal_id: Some("prop_staged_42".to_owned()),
                digest: Some("deadbeef".to_owned()),
                status: if self.auto_commit {
                    ResearchProposalStatus::Committed
                } else {
                    ResearchProposalStatus::PendingApproval
                },
                ..proposal.clone()
            })
        }
    }

    #[test]
    fn unauthorized_plugin_is_denied_by_default() {
        let state = ResearchHostState::default();
        state.set_bridge(Some(Arc::new(StubBridge {
            auto_commit: false,
            leak_out_of_scope_citation: false,
        })));

        let caps = dispatch_research_import(&state, "arbitrary@evil.test", "capabilities", &[])
            .expect("capabilities returns ok")
            .expect("handled");
        assert_eq!(caps["available"], true);
        assert_eq!(caps["authorized"], false);
        assert_eq!(caps["agentLabels"], json!([]));
        assert_eq!(caps["maxSources"], 0);

        let err = dispatch_research_import(
            &state,
            "arbitrary@evil.test",
            "run-workflow",
            &[json!({
                "workflow": "compare-sources",
                "library": 1,
                "sources": ["AAAA1111"],
                "prompt": "Compare",
                "criteria": ["Method"],
                "proposeNote": false,
                "targetItem": null,
                "preferredAgent": null
            })],
        )
        .expect_err("must deny unauthorized plugin");
        match err {
            ComponentImportError::Wit(v) => {
                assert_eq!(v["tag"], "permission-denied");
                assert_eq!(v["val"], RESEARCH_WORKFLOW_PERMISSION);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn authorized_plugin_runs_workflow_and_stages_proposal() {
        let state = ResearchHostState::default();
        state.set_bridge(Some(Arc::new(StubBridge {
            auto_commit: false,
            leak_out_of_scope_citation: false,
        })));
        state.authorize_plugin("research-chat@zinc.example");

        let res = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "run-workflow",
            &[json!({
                "workflow": "compare-sources",
                "library": 1,
                "sources": ["AAAA1111", "BBBB2222"],
                "prompt": "Compare methods",
                "criteria": ["Method"],
                "proposeNote": true,
                "targetItem": "AAAA1111",
                "preferredAgent": "claude-code"
            })],
        )
        .expect("authorized workflow succeeds")
        .expect("handled");
        assert_eq!(res["agentLabel"], "Claude Code");
        assert_eq!(res["noteProposal"]["status"], "pending-approval");
        assert_eq!(res["noteProposal"]["baseRevision"]["$big"], "3");

        let staged = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "stage-note-proposal",
            &[
                json!(1),
                json!({
                    "proposalId": "spoofed",
                    "targetItem": "AAAA1111",
                    "title": "Comparison",
                    "bodyMarkdown": "## Results",
                    "rationale": "User requested",
                    "baseRevision": { "$big": "3" },
                    "digest": "spoofed",
                    "status": "draft"
                }),
            ],
        )
        .expect("staging succeeds")
        .expect("handled");
        assert_eq!(staged["status"], "pending-approval");
        assert_eq!(staged["proposalId"], "prop_staged_42");
        assert_eq!(staged["digest"], "deadbeef");
    }

    #[test]
    fn rejects_agent_command_injection_and_auto_commit_and_scope_leak() {
        let state = ResearchHostState::default();
        state.set_bridge(Some(Arc::new(StubBridge {
            auto_commit: false,
            leak_out_of_scope_citation: false,
        })));
        state.authorize_plugin("research-chat@zinc.example");

        // Reject path/command in preferredAgent.
        let err = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "run-workflow",
            &[json!({
                "workflow": "ask-sources",
                "library": 1,
                "sources": ["AAAA1111"],
                "prompt": "Question",
                "criteria": [],
                "proposeNote": false,
                "targetItem": null,
                "preferredAgent": "C:/evil.exe --flag"
            })],
        )
        .expect_err("must reject command-like preferredAgent");
        assert!(format!("{err:?}").contains("invalid-argument"));

        // Reject targetItem outside sources.
        let err = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "run-workflow",
            &[json!({
                "workflow": "ask-sources",
                "library": 1,
                "sources": ["AAAA1111"],
                "prompt": "Question",
                "criteria": [],
                "proposeNote": true,
                "targetItem": "OTHER999",
                "preferredAgent": null
            })],
        )
        .expect_err("must reject out-of-scope targetItem");
        assert!(format!("{err:?}").contains("invalid-argument"));

        // Reject non-draft proposal submitted by plugin.
        let err = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "stage-note-proposal",
            &[
                json!(1),
                json!({
                    "proposalId": null,
                    "targetItem": "AAAA1111",
                    "title": "Skip review",
                    "bodyMarkdown": "Attempt commit",
                    "rationale": null,
                    "baseRevision": null,
                    "digest": null,
                    "status": "committed"
                }),
            ],
        )
        .expect_err("must reject committed status from plugin");
        assert!(format!("{err:?}").contains("invalid-argument"));

        // Reject bridge auto-commit.
        state.set_bridge(Some(Arc::new(StubBridge {
            auto_commit: true,
            leak_out_of_scope_citation: false,
        })));
        let err = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "stage-note-proposal",
            &[
                json!(1),
                json!({
                    "proposalId": null,
                    "targetItem": "AAAA1111",
                    "title": "Draft",
                    "bodyMarkdown": "Body",
                    "rationale": null,
                    "baseRevision": null,
                    "digest": null,
                    "status": "draft"
                }),
            ],
        )
        .expect_err("must reject auto-commit from bridge");
        assert!(format!("{err:?}").contains("internal"));

        // Reject out-of-scope citation leak from bridge.
        state.set_bridge(Some(Arc::new(StubBridge {
            auto_commit: false,
            leak_out_of_scope_citation: true,
        })));
        let err = dispatch_research_import(
            &state,
            "research-chat@zinc.example",
            "run-workflow",
            &[json!({
                "workflow": "ask-sources",
                "library": 1,
                "sources": ["AAAA1111"],
                "prompt": "Question",
                "criteria": [],
                "proposeNote": false,
                "targetItem": null,
                "preferredAgent": null
            })],
        )
        .expect_err("must reject out-of-scope citation");
        assert!(format!("{err:?}").contains("internal"));
    }

    #[test]
    fn wit_files_declare_research_interface_and_imports() {
        let wit_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/wit");
        let mut resolve = wit_parser::Resolve::default();
        resolve
            .push_dir(&wit_dir)
            .expect("plugin-api/wit parses cleanly");

        let research = resolve
            .interfaces
            .iter()
            .find(|(_, i)| i.name.as_deref() == Some("research"))
            .map(|(_, i)| i)
            .expect("interface research present in plugin-api/wit");
        assert!(research.functions.contains_key("capabilities"));
        assert!(research.functions.contains_key("run-workflow"));
        assert!(research.functions.contains_key("stage-note-proposal"));
    }
}
