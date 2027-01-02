//! Sole-authority source-scoped MCP session broker.
//!
//! Security model:
//! - Untrusted callers (agents, plugins) only interact via
//!   [`ChatBroker::handle_mcp_jsonrpc`] or [`ChatBroker::serve_session_reader_writer`]
//!   with a [`SessionToken`].
//! - All session creation, activation, revocation (including pending sessions),
//!   proposal approval, rejection, and one-shot commit require the unforgeable
//!   [`HostAuthority`] handle bound to this broker instance.
//! - Internal mutex locks are never held across host port calls.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::error::BrokerError;
use crate::host::{
    CommitOutcome, CommitRequest, HostCommitPort, HostReadPort, PlaceRequest, ResolvedResource,
    ResourceLookup, ScopedReadRequest,
};
use crate::library_tools::{
    AgentFileQuestion,
    self, ChangeQueue, DEFAULT_APPROVAL_WAIT, LibraryTools, WAIT_TOOL, text_result,
};
use crate::paper_tools::{self, Looking, PAGES_PER_CALL, PaperSessions, Pictures};
use crate::plugin_tools::{self, Asked, PluginTools};
use crate::policy::{
    ParsedProposalCall, ParsedReadCall, ReadTool, ToolId, list_tools_for_scope,
    parse_proposal_call, parse_read_call, parse_tool_name,
};
use crate::proposal::{
    ImmutableProposal, ProposalDigest, ProposalId, ProposalSnapshot, ProposalStatus,
};
use crate::sanitize::{ProjectedToolOutput, project_read_output, untrusted_meta};
use crate::scope::{LibraryAccess, ResourceTarget, ResourceVersion, SessionScope};
use crate::token::{HostAuthority, SessionId, SessionToken, constant_time_eq, random_hex};

/// MCP server name advertised on `initialize`.
pub const BROKER_SERVER_NAME: &str = "zinc-chat-broker";
/// Broker protocol version advertised on `initialize`.
pub const BROKER_SERVER_VERSION: &str = "0.1.0";
/// Supported MCP protocol versions.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// Hard limits and sanitizer configuration for a [`ChatBroker`].
#[derive(Debug, Clone)]
pub struct BrokerConfig {
    /// Maximum live (pending + active) sessions allowed simultaneously.
    pub max_sessions: usize,
    /// Maximum proposals retained per session.
    pub max_proposals_per_session: usize,
    /// Maximum raw JSON-RPC request size accepted from an untrusted caller.
    pub max_request_bytes: usize,
    /// Host-registered secrets (e.g. general connector/API tokens) forbidden in
    /// arguments and scrubbed from outputs.
    pub forbidden_secrets: Vec<String>,
    /// Zinc's own tools, for sessions about the whole library.
    pub library_tools: Option<Arc<dyn LibraryTools>>,
    /// Tools of plugins, for sessions about the whole library that may make changes.
    pub plugin_tools: Option<Arc<dyn PluginTools>>,
    /// How long one tool call waits for the user's answer.
    pub approval_wait: Duration,
}

impl Default for BrokerConfig {
    fn default() -> Self {
        Self {
            max_sessions: 128,
            max_proposals_per_session: 256,
            max_request_bytes: 512 * 1024,
            forbidden_secrets: Vec::new(),
            library_tools: None,
            plugin_tools: None,
            approval_wait: DEFAULT_APPROVAL_WAIT,
        }
    }
}

/// The MCP answer for a projected read: its text, and its picture if it has one.
fn tool_result(projected: ProjectedToolOutput, library: u64) -> Result<Value, BrokerError> {
    let text = serde_json::to_string_pretty(&projected.structured_content)
        .map_err(|_| BrokerError::HostFailed("failed to encode projected result".to_owned()))?;
    let mut content = vec![json!({ "type": "text", "text": text })];
    if let Some((mime_type, data_base64)) = projected.image {
        content.push(json!({
            "type": "image",
            "mimeType": mime_type,
            "data": data_base64,
        }));
    }
    Ok(json!({
        "content": content,
        "structuredContent": projected.structured_content,
        "_meta": untrusted_meta(library),
    }))
}

/// Lifecycle state of a broker session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// Registered by host, not yet activated. Untrusted MCP calls are denied.
    Pending,
    /// Live and authorized within its immutable [`SessionScope`].
    Active,
    /// Revoked by host (covers pending and active sessions; permanent).
    Revoked { reason: String },
    /// Gracefully closed by host (permanent).
    Closed,
}

/// Credentials returned to the host when registering a session.
#[derive(Debug)]
pub struct SessionHandle {
    pub session_id: SessionId,
    pub token: SessionToken,
}

/// Summary of a revocation call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationReport {
    pub sessions_revoked: usize,
    pub pending_sessions_revoked: usize,
    pub proposals_revoked: usize,
}

/// Honest result of a host-initiated one-shot commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitResult {
    pub proposal_id: ProposalId,
    pub digest: ProposalDigest,
    pub new_version: ResourceVersion,
    pub committed_at_ms: u64,
}

struct SessionRecord {
    id: SessionId,
    raw_token_for_redaction: Zeroizing<String>,
    scope: SessionScope,
    state: SessionState,
    expires_at_ms: u64,
    proposal_count: usize,
}

struct BrokerState {
    sessions: HashMap<SessionId, SessionRecord>,
    token_index: HashMap<String, SessionId>,
    proposals: HashMap<ProposalId, ImmutableProposal>,
}

/// Source-scoped MCP session broker and sole authority for reads and proposals.
pub struct ChatBroker {
    broker_id: String,
    authority_hash: [u8; 32],
    authority_secret_hex: Zeroizing<String>,
    config: BrokerConfig,
    read_port: Arc<dyn HostReadPort>,
    commit_port: Arc<dyn HostCommitPort>,
    state: Mutex<BrokerState>,
    changes: Arc<ChangeQueue>,
    papers: Arc<PaperSessions>,
    /// The definitions Zinc's tools had when the assistant last listed them.
    library_defs: Mutex<Arc<Vec<Value>>>,
}

impl ChatBroker {
    /// Construct a new broker and mint its unique unforgeable [`HostAuthority`].
    pub fn new(
        read_port: Arc<dyn HostReadPort>,
        commit_port: Arc<dyn HostCommitPort>,
        config: BrokerConfig,
    ) -> Result<(Self, HostAuthority), BrokerError> {
        let (authority, authority_hash) = HostAuthority::generate()?;
        let authority_secret_hex = Zeroizing::new(authority.secret_hex_for_sanitizer());
        let broker_id = random_hex("brk_", 8)?;
        let broker = Self {
            broker_id,
            authority_hash,
            authority_secret_hex,
            config,
            read_port,
            commit_port,
            state: Mutex::new(BrokerState {
                sessions: HashMap::new(),
                token_index: HashMap::new(),
                proposals: HashMap::new(),
            }),
            changes: Arc::default(),
            papers: Arc::default(),
            library_defs: Mutex::default(),
        };
        Ok((broker, authority))
    }

    /// The changes that wait for the user's answer.
    pub fn changes(&self) -> &Arc<ChangeQueue> {
        &self.changes
    }

    /// What each conversation may still do with papers.
    pub fn papers(&self) -> &Arc<PaperSessions> {
        &self.papers
    }

    fn verify_authority(&self, auth: &HostAuthority) -> Result<(), BrokerError> {
        auth.verify(&self.authority_hash)
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, BrokerState>, BrokerError> {
        self.state.lock().map_err(|_| BrokerError::LockPoisoned)
    }

    fn collect_forbidden_secrets(
        &self,
        session_token: &str,
        extra_tokens: &[String],
    ) -> Vec<String> {
        let mut secrets =
            Vec::with_capacity(self.config.forbidden_secrets.len() + 2 + extra_tokens.len());
        secrets.extend(self.config.forbidden_secrets.iter().cloned());
        secrets.push((*self.authority_secret_hex).clone());
        secrets.push(session_token.to_owned());
        secrets.extend(extra_tokens.iter().cloned());
        secrets
    }

    fn validate_scope_no_secrets(&self, scope: &SessionScope) -> Result<(), BrokerError> {
        scope.validate()?;
        for secret in &self.config.forbidden_secrets {
            if secret.is_empty() {
                continue;
            }
            if scope
                .allowed_items
                .iter()
                .any(|k| k.as_str().contains(secret))
                || scope
                    .allowed_attachments
                    .iter()
                    .any(|k| k.as_str().contains(secret))
            {
                return Err(BrokerError::InvalidConfig(
                    "scope contains forbidden secret material",
                ));
            }
        }
        Ok(())
    }

    /// Register a new session in [`SessionState::Pending`] (host-only).
    ///
    /// Untrusted calls using its token fail closed until [`Self::activate_session`]
    /// succeeds. Revoking a pending session permanently prevents activation.
    pub fn register_pending_session(
        &self,
        auth: &HostAuthority,
        scope: SessionScope,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<SessionHandle, BrokerError> {
        self.verify_authority(auth)?;
        if ttl_ms == 0 {
            return Err(BrokerError::InvalidConfig("ttl_ms must be >= 1"));
        }
        self.validate_scope_no_secrets(&scope)?;
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(BrokerError::InvalidConfig("session TTL overflow"))?;

        let session_id = SessionId::generate()?;
        let token = SessionToken::generate()?;
        let token_digest = token.digest();
        let raw_token_for_redaction = Zeroizing::new(token.expose_secret().to_owned());

        let mut state = self.lock_state()?;
        let live_count = state
            .sessions
            .values()
            .filter(|s| matches!(s.state, SessionState::Pending | SessionState::Active))
            .count();
        if live_count >= self.config.max_sessions {
            return Err(BrokerError::LimitExceeded("maximum sessions reached"));
        }
        state.token_index.insert(token_digest, session_id.clone());
        state.sessions.insert(
            session_id.clone(),
            SessionRecord {
                id: session_id.clone(),
                raw_token_for_redaction,
                scope,
                state: SessionState::Pending,
                expires_at_ms,
                proposal_count: 0,
            },
        );
        Ok(SessionHandle { session_id, token })
    }

    /// Activate a pending session (host-only).
    ///
    /// Fails if the session was revoked while pending, expired, or closed.
    pub fn activate_session(
        &self,
        auth: &HostAuthority,
        session_id: &SessionId,
        now_ms: u64,
    ) -> Result<(), BrokerError> {
        self.verify_authority(auth)?;
        let mut state = self.lock_state()?;
        let rec = state
            .sessions
            .get_mut(session_id)
            .ok_or(BrokerError::Unauthorized)?;
        match rec.state {
            SessionState::Pending => {
                if now_ms >= rec.expires_at_ms {
                    return Err(BrokerError::SessionExpired);
                }
                rec.state = SessionState::Active;
                Ok(())
            }
            SessionState::Active => Ok(()),
            SessionState::Revoked { .. } => Err(BrokerError::SessionRevoked),
            SessionState::Closed => Err(BrokerError::SessionClosed),
        }
    }

    /// Register and immediately activate a session (host-only convenience).
    pub fn create_session(
        &self,
        auth: &HostAuthority,
        scope: SessionScope,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<SessionHandle, BrokerError> {
        let handle = self.register_pending_session(auth, scope, ttl_ms, now_ms)?;
        self.activate_session(auth, &handle.session_id, now_ms)?;
        Ok(handle)
    }

    /// Inspect a session's lifecycle state (host-only).
    pub fn session_state(
        &self,
        auth: &HostAuthority,
        session_id: &SessionId,
    ) -> Result<SessionState, BrokerError> {
        self.verify_authority(auth)?;
        let state = self.lock_state()?;
        state
            .sessions
            .get(session_id)
            .map(|s| s.state.clone())
            .ok_or(BrokerError::Unauthorized)
    }

    /// Revoke a session (pending or active) and invalidate all its pending or
    /// approved proposals (host-only).
    pub fn revoke_session(
        &self,
        auth: &HostAuthority,
        session_id: &SessionId,
        reason: &str,
        now_ms: u64,
    ) -> Result<RevocationReport, BrokerError> {
        self.verify_authority(auth)?;
        let safe_reason = sanitize_reason(reason);
        let mut state = self.lock_state()?;
        let rec = state
            .sessions
            .get_mut(session_id)
            .ok_or(BrokerError::Unauthorized)?;
        let mut sessions_revoked = 0usize;
        let mut pending_sessions_revoked = 0usize;
        match rec.state {
            SessionState::Pending => {
                rec.state = SessionState::Revoked {
                    reason: safe_reason.clone(),
                };
                sessions_revoked = 1;
                pending_sessions_revoked = 1;
            }
            SessionState::Active => {
                rec.state = SessionState::Revoked {
                    reason: safe_reason.clone(),
                };
                sessions_revoked = 1;
            }
            SessionState::Revoked { .. } | SessionState::Closed => {}
        }

        let mut proposals_revoked = 0usize;
        self.changes.refuse_waiting(session_id);
        self.papers.forget(session_id);
        for prop in state.proposals.values_mut() {
            if prop.session_id() == session_id && prop.status().is_revocable() {
                prop.set_status(ProposalStatus::Revoked {
                    revoked_at_ms: now_ms,
                    reason: safe_reason.clone(),
                });
                proposals_revoked += 1;
            }
        }
        Ok(RevocationReport {
            sessions_revoked,
            pending_sessions_revoked,
            proposals_revoked,
        })
    }

    /// Revoke every pending and active session and all revocable proposals (host-only).
    pub fn revoke_all_sessions(
        &self,
        auth: &HostAuthority,
        reason: &str,
        now_ms: u64,
    ) -> Result<RevocationReport, BrokerError> {
        self.verify_authority(auth)?;
        let safe_reason = sanitize_reason(reason);
        let mut state = self.lock_state()?;
        let mut sessions_revoked = 0usize;
        let mut pending_sessions_revoked = 0usize;
        for rec in state.sessions.values_mut() {
            match rec.state {
                SessionState::Pending => {
                    rec.state = SessionState::Revoked {
                        reason: safe_reason.clone(),
                    };
                    sessions_revoked += 1;
                    pending_sessions_revoked += 1;
                }
                SessionState::Active => {
                    rec.state = SessionState::Revoked {
                        reason: safe_reason.clone(),
                    };
                    sessions_revoked += 1;
                }
                SessionState::Revoked { .. } | SessionState::Closed => {}
            }
            self.changes.refuse_waiting(&rec.id);
            self.papers.forget(&rec.id);
        }
        let mut proposals_revoked = 0usize;
        for prop in state.proposals.values_mut() {
            if prop.status().is_revocable() {
                prop.set_status(ProposalStatus::Revoked {
                    revoked_at_ms: now_ms,
                    reason: safe_reason.clone(),
                });
                proposals_revoked += 1;
            }
        }
        Ok(RevocationReport {
            sessions_revoked,
            pending_sessions_revoked,
            proposals_revoked,
        })
    }

    /// Close a session gracefully (host-only). Pending/approved proposals remain
    /// non-committable once the session is closed.
    pub fn close_session(
        &self,
        auth: &HostAuthority,
        session_id: &SessionId,
    ) -> Result<(), BrokerError> {
        self.verify_authority(auth)?;
        let mut state = self.lock_state()?;
        let rec = state
            .sessions
            .get_mut(session_id)
            .ok_or(BrokerError::Unauthorized)?;
        match rec.state {
            SessionState::Revoked { .. } => Err(BrokerError::SessionRevoked),
            _ => {
                rec.state = SessionState::Closed;
                self.changes.refuse_waiting(session_id);
                self.papers.forget(session_id);
                Ok(())
            }
        }
    }

    /// Authenticate a bearer token and verify the session is active and unexpired.
    fn authenticate_active(
        &self,
        token: &SessionToken,
        now_ms: u64,
    ) -> Result<(SessionId, SessionScope, Vec<String>), BrokerError> {
        let candidate_digest = token.digest();
        let state = self.lock_state()?;
        let mut matched_id: Option<SessionId> = None;
        for (stored_digest, sid) in &state.token_index {
            if constant_time_eq(stored_digest.as_bytes(), candidate_digest.as_bytes()) {
                matched_id = Some(sid.clone());
            }
        }
        let sid = matched_id.ok_or(BrokerError::Unauthorized)?;
        let rec = state.sessions.get(&sid).ok_or(BrokerError::Unauthorized)?;
        match rec.state {
            SessionState::Pending => return Err(BrokerError::SessionPending),
            SessionState::Revoked { .. } => return Err(BrokerError::SessionRevoked),
            SessionState::Closed => return Err(BrokerError::SessionClosed),
            SessionState::Active => {}
        }
        if now_ms >= rec.expires_at_ms {
            return Err(BrokerError::SessionExpired);
        }
        let extra = vec![(*rec.raw_token_for_redaction).clone()];
        let secrets = self.collect_forbidden_secrets(token.expose_secret(), &extra);
        Ok((rec.id.clone(), rec.scope.clone(), secrets))
    }

    /// Lightweight pre-flight authentication check used by transport layers
    /// (e.g. loopback HTTP) to reject missing/revoked/expired tokens before
    /// reading or parsing a JSON-RPC body.
    pub(crate) fn authenticate_active_check(
        &self,
        token: &SessionToken,
        now_ms: u64,
    ) -> Result<(), BrokerError> {
        self.authenticate_active(token, now_ms).map(|_| ())
    }

    /// Current broker-side `max_request_bytes` limit.
    pub fn max_request_bytes(&self) -> usize {
        self.config.max_request_bytes
    }

    fn verify_still_active(&self, session_id: &SessionId, now_ms: u64) -> Result<(), BrokerError> {
        let state = self.lock_state()?;
        let rec = state
            .sessions
            .get(session_id)
            .ok_or(BrokerError::Unauthorized)?;
        match rec.state {
            SessionState::Pending => Err(BrokerError::SessionPending),
            SessionState::Revoked { .. } => Err(BrokerError::SessionRevoked),
            SessionState::Closed => Err(BrokerError::SessionClosed),
            SessionState::Active => {
                if now_ms >= rec.expires_at_ms {
                    Err(BrokerError::SessionExpired)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// List proposals for trusted host review (host-only).
    pub fn list_proposals(
        &self,
        auth: &HostAuthority,
        session_id: Option<&SessionId>,
    ) -> Result<Vec<ProposalSnapshot>, BrokerError> {
        self.verify_authority(auth)?;
        let state = self.lock_state()?;
        let mut out: Vec<ProposalSnapshot> = state
            .proposals
            .values()
            .filter(|p| session_id.is_none_or(|sid| p.session_id() == sid))
            .map(ImmutableProposal::snapshot)
            .collect();
        out.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    /// Retrieve one proposal snapshot for trusted host review (host-only).
    pub fn get_proposal(
        &self,
        auth: &HostAuthority,
        proposal_id: &ProposalId,
    ) -> Result<ProposalSnapshot, BrokerError> {
        self.verify_authority(auth)?;
        let state = self.lock_state()?;
        state
            .proposals
            .get(proposal_id)
            .map(ImmutableProposal::snapshot)
            .ok_or(BrokerError::ProposalNotFound)
    }

    /// Approve a pending proposal after rechecking session status, scope, and
    /// current resource version (host-only).
    pub fn approve_proposal(
        &self,
        auth: &HostAuthority,
        proposal_id: &ProposalId,
        now_ms: u64,
    ) -> Result<ProposalSnapshot, BrokerError> {
        self.verify_authority(auth)?;

        // Phase 1: snapshot under lock (do not hold lock across host call).
        let (session_id, scope, target, base_version, expected_digest) = {
            let state = self.lock_state()?;
            let prop = state
                .proposals
                .get(proposal_id)
                .ok_or(BrokerError::ProposalNotFound)?;
            match prop.status() {
                ProposalStatus::Pending => {}
                ProposalStatus::Revoked { .. } => return Err(BrokerError::SessionRevoked),
                ProposalStatus::Committed { .. } | ProposalStatus::Committing => {
                    return Err(BrokerError::ProposalAlreadyCommitted);
                }
                ProposalStatus::Stale { .. } => return Err(BrokerError::StaleVersion),
                _ => return Err(BrokerError::InvalidProposalTransition),
            }
            let rec = state
                .sessions
                .get(prop.session_id())
                .ok_or(BrokerError::Unauthorized)?;
            match rec.state {
                SessionState::Pending => return Err(BrokerError::SessionPending),
                SessionState::Revoked { .. } => return Err(BrokerError::SessionRevoked),
                SessionState::Closed => return Err(BrokerError::SessionClosed),
                SessionState::Active => {}
            }
            if now_ms >= rec.expires_at_ms {
                return Err(BrokerError::SessionExpired);
            }
            rec.scope.check_target(prop.target())?;
            (
                prop.session_id().clone(),
                rec.scope.clone(),
                prop.target().clone(),
                prop.base_version().clone(),
                prop.digest().clone(),
            )
        };

        // Phase 2: re-resolve resource and check live version outside lock.
        let resolved = self
            .read_port
            .resolve_resource(&ResourceLookup {
                expected_library_id: scope.library_id,
                key: target.primary_key().to_owned(),
            })
            .map_err(|e| e.into_broker_error())?;
        verify_resolved_matches_target(&scope, &target, &resolved)?;

        let current_version = self
            .commit_port
            .current_version(&target)
            .map_err(|e| e.into_broker_error())?;

        // Phase 3: recheck session + proposal state atomically under lock.
        let mut state = self.lock_state()?;
        let rec = state
            .sessions
            .get(&session_id)
            .ok_or(BrokerError::Unauthorized)?;
        match rec.state {
            SessionState::Revoked { .. } => return Err(BrokerError::SessionRevoked),
            SessionState::Closed => return Err(BrokerError::SessionClosed),
            SessionState::Pending => return Err(BrokerError::SessionPending),
            SessionState::Active => {}
        }
        if now_ms >= rec.expires_at_ms {
            return Err(BrokerError::SessionExpired);
        }

        let prop = state
            .proposals
            .get_mut(proposal_id)
            .ok_or(BrokerError::ProposalNotFound)?;
        if prop.digest() != &expected_digest {
            return Err(BrokerError::DigestMismatch);
        }
        match prop.status() {
            ProposalStatus::Pending => {}
            ProposalStatus::Revoked { .. } => return Err(BrokerError::SessionRevoked),
            ProposalStatus::Committed { .. } | ProposalStatus::Committing => {
                return Err(BrokerError::ProposalAlreadyCommitted);
            }
            ProposalStatus::Stale { .. } => return Err(BrokerError::StaleVersion),
            _ => return Err(BrokerError::InvalidProposalTransition),
        }

        if resolved.version != base_version || current_version != base_version {
            let actual = if current_version != base_version {
                current_version
            } else {
                resolved.version
            };
            prop.set_status(ProposalStatus::Stale {
                expected: base_version,
                actual,
            });
            return Err(BrokerError::StaleVersion);
        }

        prop.set_status(ProposalStatus::Approved {
            approved_at_ms: now_ms,
            approved_version: current_version,
        });
        Ok(prop.snapshot())
    }

    /// Reject a pending or approved proposal (host-only).
    pub fn reject_proposal(
        &self,
        auth: &HostAuthority,
        proposal_id: &ProposalId,
        reason: &str,
        now_ms: u64,
    ) -> Result<ProposalSnapshot, BrokerError> {
        self.verify_authority(auth)?;
        let safe_reason = sanitize_reason(reason);
        let mut state = self.lock_state()?;
        let prop = state
            .proposals
            .get_mut(proposal_id)
            .ok_or(BrokerError::ProposalNotFound)?;
        match prop.status() {
            ProposalStatus::Pending | ProposalStatus::Approved { .. } => {
                prop.set_status(ProposalStatus::Rejected {
                    rejected_at_ms: now_ms,
                    reason: safe_reason,
                });
                Ok(prop.snapshot())
            }
            ProposalStatus::Committed { .. } | ProposalStatus::Committing => {
                Err(BrokerError::ProposalAlreadyCommitted)
            }
            ProposalStatus::Revoked { .. } => Err(BrokerError::SessionRevoked),
            _ => Err(BrokerError::InvalidProposalTransition),
        }
    }

    /// Commit an approved proposal **at most once** after verifying digest,
    /// session liveliness, scope, and current version (host-only).
    pub fn commit_proposal(
        &self,
        auth: &HostAuthority,
        proposal_id: &ProposalId,
        expected_digest: &ProposalDigest,
        now_ms: u64,
    ) -> Result<CommitResult, BrokerError> {
        self.verify_authority(auth)?;

        // Phase 1: atomically claim one-shot `Committing` guard under lock.
        let (session_id, scope, commit_req, approved_version) = {
            let mut state = self.lock_state()?;
            let prop = state
                .proposals
                .get(proposal_id)
                .ok_or(BrokerError::ProposalNotFound)?;
            if !constant_time_eq(
                prop.digest().as_str().as_bytes(),
                expected_digest.as_str().as_bytes(),
            ) {
                return Err(BrokerError::DigestMismatch);
            }
            let approved_version = match prop.status() {
                ProposalStatus::Approved {
                    approved_version, ..
                } => approved_version.clone(),
                ProposalStatus::Pending => return Err(BrokerError::ApprovalRequired),
                ProposalStatus::Committing | ProposalStatus::Committed { .. } => {
                    return Err(BrokerError::ProposalAlreadyCommitted);
                }
                ProposalStatus::Revoked { .. } => return Err(BrokerError::SessionRevoked),
                ProposalStatus::Stale { .. } => return Err(BrokerError::StaleVersion),
                _ => return Err(BrokerError::InvalidProposalTransition),
            };
            let sid = prop.session_id().clone();
            let scope = {
                let rec = state.sessions.get(&sid).ok_or(BrokerError::Unauthorized)?;
                match rec.state {
                    SessionState::Revoked { .. } => return Err(BrokerError::SessionRevoked),
                    SessionState::Closed => return Err(BrokerError::SessionClosed),
                    SessionState::Pending => return Err(BrokerError::SessionPending),
                    SessionState::Active => {}
                }
                if now_ms >= rec.expires_at_ms {
                    return Err(BrokerError::SessionExpired);
                }
                rec.scope.check_target(prop.target())?;
                rec.scope.clone()
            };

            let req = CommitRequest {
                proposal_id: prop.id().clone(),
                digest: prop.digest().clone(),
                target: prop.target().clone(),
                expected_version: approved_version.clone(),
                action: prop.action().clone(),
            };

            let prop_mut = state
                .proposals
                .get_mut(proposal_id)
                .ok_or(BrokerError::ProposalNotFound)?;
            prop_mut.set_status(ProposalStatus::Committing);
            (sid, scope, req, approved_version)
        };

        // Phase 2: re-resolve resource and check current version outside lock.
        let resolved = match self.read_port.resolve_resource(&ResourceLookup {
            expected_library_id: scope.library_id,
            key: commit_req.target.primary_key().to_owned(),
        }) {
            Ok(r) => r,
            Err(e) => {
                self.mark_commit_failed(proposal_id, "resource resolution failed");
                return Err(e.into_broker_error());
            }
        };
        if let Err(err) = verify_resolved_matches_target(&scope, &commit_req.target, &resolved) {
            self.mark_commit_failed(proposal_id, "scope verification failed");
            return Err(err);
        }

        let current_version = match self.commit_port.current_version(&commit_req.target) {
            Ok(v) => v,
            Err(e) => {
                self.mark_commit_failed(proposal_id, "version check failed");
                return Err(e.into_broker_error());
            }
        };

        if resolved.version != approved_version || current_version != approved_version {
            let actual = if current_version != approved_version {
                current_version
            } else {
                resolved.version
            };
            if let Ok(mut state) = self.lock_state()
                && let Some(prop) = state.proposals.get_mut(proposal_id)
            {
                prop.set_status(ProposalStatus::Stale {
                    expected: approved_version,
                    actual,
                });
            }
            return Err(BrokerError::StaleVersion);
        }

        // Phase 3: final revocation check immediately before mutating host.
        if let Err(err) = self.verify_still_active(&session_id, now_ms) {
            if let Ok(mut state) = self.lock_state()
                && let Some(prop) = state.proposals.get_mut(proposal_id)
            {
                prop.set_status(ProposalStatus::Revoked {
                    revoked_at_ms: now_ms,
                    reason: "session no longer active".to_owned(),
                });
            }
            return Err(err);
        }

        // Phase 4: invoke host atomic compare-and-swap commit.
        match self.commit_port.commit_proposal(&commit_req) {
            Ok(CommitOutcome::Committed { new_version }) => {
                let mut state = self.lock_state()?;
                let prop = state
                    .proposals
                    .get_mut(proposal_id)
                    .ok_or(BrokerError::ProposalNotFound)?;
                prop.set_status(ProposalStatus::Committed {
                    committed_at_ms: now_ms,
                    resulting_version: new_version.clone(),
                });
                Ok(CommitResult {
                    proposal_id: proposal_id.clone(),
                    digest: expected_digest.clone(),
                    new_version,
                    committed_at_ms: now_ms,
                })
            }
            Ok(CommitOutcome::Stale { actual_version }) => {
                if let Ok(mut state) = self.lock_state()
                    && let Some(prop) = state.proposals.get_mut(proposal_id)
                {
                    prop.set_status(ProposalStatus::Stale {
                        expected: approved_version,
                        actual: actual_version,
                    });
                }
                Err(BrokerError::StaleVersion)
            }
            Ok(CommitOutcome::Denied(reason)) => {
                let safe = sanitize_reason(&reason);
                self.mark_commit_failed(proposal_id, &safe);
                Err(BrokerError::HostFailed(safe))
            }
            Err(e) => {
                self.mark_commit_failed(proposal_id, "host commit failed");
                Err(e.into_broker_error())
            }
        }
    }

    fn mark_commit_failed(&self, proposal_id: &ProposalId, reason: &str) {
        if let Ok(mut state) = self.lock_state()
            && let Some(prop) = state.proposals.get_mut(proposal_id)
            && matches!(prop.status(), ProposalStatus::Committing)
        {
            prop.set_status(ProposalStatus::CommitFailed {
                reason: sanitize_reason(reason),
            });
        }
    }

    /// Handle one untrusted MCP JSON-RPC 2.0 message line.
    ///
    /// Returns `None` for notifications or blank lines; otherwise returns a
    /// serialized JSON-RPC 2.0 response string.
    pub fn handle_mcp_jsonrpc(
        &self,
        token: &SessionToken,
        raw_json: &str,
        now_ms: u64,
    ) -> Option<String> {
        let trimmed = raw_json.trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            return None;
        }
        if trimmed.len() > self.config.max_request_bytes {
            return Some(jsonrpc_error(
                Value::Null,
                BrokerError::LimitExceeded("request exceeds max_request_bytes").jsonrpc_code(),
                "input limit exceeded: request exceeds max_request_bytes",
            ));
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                return Some(jsonrpc_error(Value::Null, -32700, "parse error"));
            }
        };
        let Some(obj) = msg.as_object() else {
            return Some(jsonrpc_error(Value::Null, -32600, "invalid request"));
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(jsonrpc_error(Value::Null, -32600, "invalid request"));
        }

        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return id.map(|req_id| jsonrpc_error(req_id, -32600, "invalid request"));
        };

        // Notifications produce no response.
        let req_id = id?;
        let params = obj
            .get("params")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));

        match self.dispatch_mcp_method(token, method, &params, now_ms) {
            Ok(result) => Some(
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result,
                })
                .to_string(),
            ),
            Err(err) => Some(jsonrpc_error(req_id, err.jsonrpc_code(), &err.to_string())),
        }
    }

    /// Serve newline-delimited MCP JSON-RPC frames over any `BufRead`/`Write` pair.
    pub fn serve_session_reader_writer<R: BufRead, W: Write>(
        &self,
        token: &SessionToken,
        mut reader: R,
        mut writer: W,
        now_ms_fn: impl Fn() -> u64,
    ) -> Result<(), BrokerError> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| BrokerError::Transport(e.to_string()))?;
            if n == 0 {
                break;
            }
            if let Some(reply) = self.handle_mcp_jsonrpc(token, &line, now_ms_fn()) {
                writer
                    .write_all(reply.as_bytes())
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
                writer
                    .write_all(b"\n")
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
                writer
                    .flush()
                    .map_err(|e| BrokerError::Transport(e.to_string()))?;
            }
        }
        Ok(())
    }

    fn dispatch_mcp_method(
        &self,
        token: &SessionToken,
        method: &str,
        params: &Value,
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        // Authenticate BEFORE disclosing any capability, tool list, or method status.
        let (session_id, scope, forbidden_secrets) = self.authenticate_active(token, now_ms)?;

        match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_PROTOCOL_VERSION);
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                    requested
                } else {
                    DEFAULT_PROTOCOL_VERSION
                };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": BROKER_SERVER_NAME,
                        "version": BROKER_SERVER_VERSION
                    },
                    "instructions": if scope.is_whole_library() {
                        "The user's Zinc library. Zinc asks the user before it changes anything."
                    } else {
                        "Papers the user chose from their Zinc library. Suggested edits wait for the user's approval."
                    }
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                if let Some(obj) = params.as_object() {
                    for k in obj.keys() {
                        if k != "cursor" && k != "_meta" {
                            return Err(BrokerError::InvalidArgument(
                                "unknown tools/list parameter",
                            ));
                        }
                    }
                }
                Ok(json!({
                    "tools": self.list_tools(&scope)
                }))
            }
            "tools/call" => {
                let obj = params
                    .as_object()
                    .ok_or(BrokerError::InvalidArgument("params must be an object"))?;
                for k in obj.keys() {
                    if k != "name" && k != "arguments" && k != "_meta" {
                        return Err(BrokerError::InvalidArgument("unknown tools/call parameter"));
                    }
                }
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or(BrokerError::InvalidArgument("missing tool name"))?;
                let args = obj.get("arguments").cloned().unwrap_or_else(|| json!({}));

                self.call_tool(&session_id, &scope, name, args, &forbidden_secrets, now_ms)
                    .or_else(|err| match err {
                        // Assistants get to read the result of a tool, but not always a protocol error.
                        BrokerError::InvalidArgument(_)
                        | BrokerError::LimitExceeded(_)
                        | BrokerError::ResourceNotFound
                        | BrokerError::HostFailed(_) => Ok(text_result(&err.to_string(), true)),
                        err => Err(err),
                    })
            }
            // All other methods (including resources/*, prompts/*, broker/*, approval/*) are denied.
            _ => Err(BrokerError::MethodDenied),
        }
    }

    fn call_tool(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        name: &str,
        args: Value,
        forbidden_secrets: &[String],
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        if name == WAIT_TOOL {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing id"))?;
            let wait = self.config.approval_wait;
            let result = self.changes.result(session_id, id, wait)?;
            self.verify_still_active(session_id, now_ms)?;
            return Ok(result);
        }
        // Zinc's own page pictures, which are counted, stand for the MCP server's.
        if scope.is_whole_library()
            && name != ReadTool::PdfRenderPage.as_str()
            && let Some(result) = self.call_library_tool(session_id, scope, name, &args)?
        {
            self.verify_still_active(session_id, now_ms)?;
            return Ok(result);
        }
        if let Some(result) =
            self.call_plugin_tool(session_id, scope, name, &args, forbidden_secrets)?
        {
            self.verify_still_active(session_id, now_ms)?;
            return Ok(result);
        }
        let tool_id = parse_tool_name(name)?;
        match tool_id {
            ToolId::Read(tool) => {
                if !scope.is_read_tool_allowed(tool) {
                    return Err(BrokerError::ToolDenied);
                }
                self.exec_scoped_read(
                    session_id,
                    scope,
                    tool,
                    &args,
                    forbidden_secrets,
                    now_ms,
                )
            }
            ToolId::Proposal(kind) => {
                if !scope.is_proposal_kind_allowed(kind) {
                    return Err(BrokerError::ToolDenied);
                }
                self.exec_stage_proposal(
                    session_id,
                    scope,
                    kind,
                    &args,
                    forbidden_secrets,
                    now_ms,
                )
            }
        }
    }

    /// The tools of a session. For the whole library these are all of Zinc's own, and the ones
    /// for reading a paper line by line. When Zinc's MCP server does not answer, the chat still
    /// has its own smaller set.
    fn list_tools(&self, scope: &SessionScope) -> Vec<Value> {
        let mut own = list_tools_for_scope(scope);
        // These can ask the user, and then the assistant has to ask for the answer.
        let asks_itself = [ReadTool::LookAtPages, ReadTool::ReadAloud]
            .iter()
            .any(|tool| scope.is_read_tool_allowed(*tool));
        let defs = scope
            .is_whole_library()
            .then(|| self.fetch_library_defs())
            .flatten();
        let Some(defs) = defs else {
            if asks_itself {
                own.push(library_tools::wait_tool_def());
            }
            return own;
        };
        let asks = scope.library_access == LibraryAccess::AskBeforeChanges;
        let mut tools: Vec<Value> = own
            .into_iter()
            .filter(|own| {
                let name = library_tools::def_name(own);
                !name.is_some_and(|n| n.starts_with("propose_"))
                    && (name == Some(ReadTool::PdfRenderPage.as_str())
                        || !defs.iter().any(|d| library_tools::def_name(d) == name))
            })
            .collect();
        let replaced = tools
            .iter()
            .any(|t| library_tools::def_name(t) == Some(ReadTool::PdfRenderPage.as_str()));
        tools.extend(
            defs.iter()
                .filter(|def| asks || library_tools::can_read(def))
                .filter(|def| {
                    !replaced
                        || library_tools::def_name(def) != Some(ReadTool::PdfRenderPage.as_str())
                })
                .cloned(),
        );
        if asks || asks_itself {
            if let Some(plugins) = self.config.plugin_tools.as_ref().filter(|_| asks) {
                tools.extend(plugin_tools::definitions(plugins.as_ref()));
            }
            tools.push(library_tools::wait_tool_def());
        }
        tools
    }

    /// Asks the user and runs a tool of a plugin, or `None` when `name` is not one of them.
    fn call_plugin_tool(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        name: &str,
        args: &Value,
        forbidden_secrets: &[String],
    ) -> Result<Option<Value>, BrokerError> {
        let Some(plugins) = self
            .config
            .plugin_tools
            .as_ref()
            .filter(|_| scope.library_access == LibraryAccess::AskBeforeChanges)
        else {
            return Ok(None);
        };
        let library = scope.library_id.get();
        let asked = plugin_tools::ask(
            plugins.as_ref(),
            &self.changes,
            session_id,
            library,
            name,
            args,
            forbidden_secrets,
        )?;
        match asked {
            None => Ok(None),
            Some(Asked::Refused(answer)) => Ok(Some(answer)),
            Some(Asked::Waits(id)) => self
                .changes
                .result(session_id, &id, self.config.approval_wait)
                .map(Some),
        }
    }

    fn fetch_library_defs(&self) -> Option<Arc<Vec<Value>>> {
        let defs = Arc::new(self.config.library_tools.as_ref()?.list().ok()?);
        *self.library_defs.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&defs);
        Some(defs)
    }

    /// Runs one of Zinc's own tools, or `None` when `name` is not one of them.
    fn call_library_tool(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        name: &str,
        args: &Value,
    ) -> Result<Option<Value>, BrokerError> {
        let wait = self.config.approval_wait;
        let Some(tools) = self.config.library_tools.as_ref() else {
            return Ok(None);
        };
        let find = |defs: &[Value]| {
            defs.iter()
                .find(|d| library_tools::def_name(d) == Some(name))
                .cloned()
        };
        let known = Arc::clone(&self.library_defs.lock().unwrap_or_else(|e| e.into_inner()));
        let Some(def) = find(&known).or_else(|| find(&self.fetch_library_defs()?)) else {
            return Ok(None);
        };
        let read_only = scope.library_access != LibraryAccess::AskBeforeChanges;
        // Everyone in a group gets the file, so the user decides. Also when Zinc cannot find out.
        let of_agent_file = library_tools::changes_agent_file(name, args);
        let question = if of_agent_file {
            self.read_port.agent_file_question(name.to_owned(), args.clone()).unwrap_or(Some(AgentFileQuestion::Group))
        } else {
            None
        };
        if !library_tools::needs_approval(&def, args) && question.is_none() && !(read_only && of_agent_file)
        {
            let mut result = tools
                .call(name, args)
                .unwrap_or_else(|e| text_result(&library_tools::host_message(&e), true));
            if scope.is_read_tool_allowed(ReadTool::LookAtPages) {
                paper_tools::note_missing_text(name, &mut result);
            }
            return Ok(Some(result));
        }
        if read_only {
            return Ok(Some(text_result(
                "The user set this conversation to read only, so nothing was changed.",
                true,
            )));
        }
        // A missing name is no reason to refuse: the question then shows the key.
        let names = self
            .read_port
            .names(library_tools::keys_in(args))
            .unwrap_or_default();
        let mut details = library_tools::details(&def, args, &names);
        if question == Some(AgentFileQuestion::Group) {
            library_tools::describe_shared_file(name, &mut details);
        }
        let id = self.changes.add(
            session_id,
            name,
            args.clone(),
            library_tools::title(&def, args),
            details,
            library_tools::is_destructive(&def, args),
        )?;
        self.changes.result(session_id, &id, wait).map(Some)
    }

    /// Resolve `key` and check it against the session scope.
    fn resolve_in_scope(
        &self,
        scope: &SessionScope,
        key: String,
    ) -> Result<ResourceTarget, BrokerError> {
        let resolved = self
            .read_port
            .resolve_resource(&ResourceLookup {
                expected_library_id: scope.library_id,
                key,
            })
            .map_err(|e| e.into_broker_error())?;
        scope.check_library(resolved.library_id)?;
        scope.check_target(&resolved.target)?;
        Ok(resolved.target)
    }

    /// Like [`Self::resolve_in_scope`], but also permits read-only note keys in `scope.allowed_notes`.
    fn resolve_readable_in_scope(
        &self,
        scope: &SessionScope,
        key: String,
    ) -> Result<ResourceTarget, BrokerError> {
        let resolved = self
            .read_port
            .resolve_resource(&ResourceLookup {
                expected_library_id: scope.library_id,
                key,
            })
            .map_err(|e| e.into_broker_error())?;
        scope.check_library(resolved.library_id)?;
        match &resolved.target {
            ResourceTarget::Item {
                library_id,
                item_key,
            } => scope.check_item_or_note(*library_id, item_key)?,
            ResourceTarget::Attachment {
                library_id,
                attachment_key,
                parent_item_key,
            } => scope.check_attachment(*library_id, attachment_key, parent_item_key.as_ref())?,
        }
        Ok(resolved.target)
    }

    /// Like [`Self::resolve_in_scope`], but a paper's own key stands for its PDF.
    /// Only attachments the scope binds to that paper are considered.
    fn resolve_pdf_in_scope(
        &self,
        scope: &SessionScope,
        key: String,
    ) -> Result<ResourceTarget, BrokerError> {
        let target = self.resolve_in_scope(scope, key)?;
        let ResourceTarget::Item { item_key, .. } = &target else {
            return Ok(target);
        };
        let all_files = || {
            self.read_port
                .attachments_of(item_key)
                .map_err(|e| e.into_broker_error())
        };
        let candidates = if scope.is_whole_library() {
            all_files()?
        } else {
            scope.files_of(item_key)
        };
        let found = self
            .read_port
            .paper_attachment(&candidates)
            .map_err(|e| e.into_broker_error())?;
        let Some(attachment) = found else {
            if candidates.is_empty() && !all_files()?.is_empty() {
                return Err(BrokerError::InvalidArgument(
                    "the files of this paper are not part of this conversation. Ask the user to start a new chat with it",
                ));
            }
            let why = self.read_port.why_no_pdf(&candidates).map_err(|e| e.into_broker_error())?;
            return Err(BrokerError::InvalidArgument(why));
        };
        self.resolve_in_scope(scope, attachment.as_str().to_owned())
    }

    fn exec_scoped_read(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        tool: ReadTool,
        args: &Value,
        forbidden_secrets: &[String],
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        let parsed = parse_read_call(tool, args, scope, forbidden_secrets)?;
        let req = match parsed {
            ParsedReadCall::LookAtPages { key, first, last } => {
                return self.look_at_pages(session_id, scope, key, first, last, now_ms);
            }
            ParsedReadCall::ReadAloud { key, at } => {
                return self.read_aloud(session_id, scope, key, &at, now_ms);
            }
            ParsedReadCall::ByKey {
                tool,
                key,
                max_chars,
                offset,
                page,
                mode,
            } => {
                match tool {
                    ReadTool::GetItem => ScopedReadRequest::GetItem {
                        target: self.resolve_readable_in_scope(scope, key)?,
                    },
                    ReadTool::GetFulltext => {
                        let target = self.resolve_readable_in_scope(scope, key)?;
                        let files = match &target {
                            ResourceTarget::Item { item_key, .. } if !scope.is_whole_library() => {
                                Some(scope.files_of(item_key))
                            }
                            _ => None,
                        };
                        ScopedReadRequest::GetFulltext {
                            target,
                            files,
                            max_chars: max_chars.unwrap_or(20_000),
                            offset: offset.unwrap_or(0),
                        }
                    }
                    ReadTool::GetAnnotations => ScopedReadRequest::GetAnnotations {
                        target: self.resolve_in_scope(scope, key)?,
                    },
                    ReadTool::PdfInspect => ScopedReadRequest::PdfInspect {
                        target: self.resolve_pdf_in_scope(scope, key)?,
                        page,
                        mode,
                    },
                    ReadTool::PdfRenderPage => ScopedReadRequest::PdfRenderPage {
                        target: self.resolve_pdf_in_scope(scope, key)?,
                        page: page.ok_or(BrokerError::InvalidArgument("missing page"))?,
                    },
                    ReadTool::LookAtPages
                    | ReadTool::ReadAloud
                    | ReadTool::SearchLibrary
                    | ReadTool::ReadPaper
                    | ReadTool::FindInPaper
                    | ReadTool::GetFigure
                    | ReadTool::SearchPassages => return Err(BrokerError::ToolDenied),
                }
            }
            ParsedReadCall::ReadPaper {
                key,
                from_line,
                to_line,
                section,
                page,
            } => ScopedReadRequest::ReadPaper {
                target: self.resolve_pdf_in_scope(scope, key)?,
                from_line,
                to_line,
                section,
                page,
            },
            ParsedReadCall::FindInPaper { key, query, limit } => ScopedReadRequest::FindInPaper {
                target: self.resolve_pdf_in_scope(scope, key)?,
                query,
                limit,
            },
            ParsedReadCall::GetFigure { key, label } => ScopedReadRequest::GetFigure {
                target: self.resolve_pdf_in_scope(scope, key)?,
                label,
            },
            ParsedReadCall::Search {
                library_id,
                query,
                limit,
                offset,
            } => ScopedReadRequest::SearchLibrary {
                library_id,
                query,
                limit,
                offset,
            },
            ParsedReadCall::SearchPassages {
                library_id,
                query,
                limit,
                keys,
            } => {
                if let Some(ref requested) = keys {
                    for k in requested {
                        if !scope.contains_any_key(k) {
                            return Err(BrokerError::ScopeDenied);
                        }
                    }
                }
                ScopedReadRequest::SearchPassages {
                    library_id,
                    query,
                    limit,
                    keys,
                }
            }
        };

        if let ScopedReadRequest::PdfRenderPage { target, page } = &req {
            // One page is counted like the pages of `look_at_pages`.
            let (port, scope_now, req_now) =
                (Arc::clone(&self.read_port), scope.clone(), req.clone());
            let secrets = forbidden_secrets.to_vec();
            let picture: Pictures = Box::new(move || {
                port.execute_read(&req_now)
                    .map_err(|e| e.into_broker_error())
                    .and_then(|out| project_read_output(&req_now, out, &scope_now, &secrets))
                    .and_then(|projected| tool_result(projected, scope_now.library_id.get()))
            });
            let result = self.looking(session_id, scope).show(
                target,
                *page,
                *page,
                1,
                0,
                self.config.approval_wait,
                picture,
            )?;
            self.verify_still_active(session_id, now_ms)?;
            return Ok(result);
        }

        let output = match &req {
            ScopedReadRequest::SearchLibrary { .. }
            | ScopedReadRequest::SearchPassages { .. }
                if scope.is_whole_library() =>
            {
                let keys = self
                    .read_port
                    .library_keys(scope.library_id)
                    .map_err(|e| e.into_broker_error())?;
                self.read_port
                    .execute_scoped_search_with_notes(
                        &req,
                        &keys.items,
                        &keys.attachments,
                        &keys.notes,
                    )
                    .map_err(|e| e.into_broker_error())?
            }
            ScopedReadRequest::SearchLibrary { .. }
            | ScopedReadRequest::SearchPassages { .. } => self
                .read_port
                .execute_scoped_search_with_notes(
                    &req,
                    &scope.allowed_items,
                    &scope.allowed_attachments,
                    &scope.allowed_notes,
                )
                .map_err(|e| e.into_broker_error())?,
            _ => self
                .read_port
                .execute_read(&req)
                .map_err(|e| e.into_broker_error())?,
        };

        let mut projected = project_read_output(&req, output, scope, forbidden_secrets)?;
        if !self.papers.pictures(session_id) {
            projected.image = None;
        }

        // Guard against revocation racing with a slow host read.
        self.verify_still_active(session_id, now_ms)?;

        tool_result(projected, scope.library_id.get())
    }

    fn looking(&self, session_id: &SessionId, scope: &SessionScope) -> Looking {
        Looking {
            read_port: Arc::clone(&self.read_port),
            changes: Arc::clone(&self.changes),
            papers: Arc::clone(&self.papers),
            session: session_id.clone(),
            library_id: scope.library_id,
        }
    }

    fn look_at_pages(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        key: String,
        first: u32,
        last: Option<u32>,
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        let target = self.resolve_pdf_in_scope(scope, key)?;
        let looking = self.looking(session_id, scope);
        let total = looking
            .pages_of(&target)
            .map_err(|e| e.into_broker_error())?;
        if first > total {
            return Ok(text_result(&format!("The PDF has {total} pages."), true));
        }
        let last = last.unwrap_or(first + PAGES_PER_CALL - 1).min(total);
        let batch = PAGES_PER_CALL.min(last - first + 1);
        let pictures = looking.page_pictures(&target, first, last, batch, total);
        let result = looking.show(
            &target,
            first,
            last,
            batch,
            total,
            self.config.approval_wait,
            pictures,
        )?;
        self.verify_still_active(session_id, now_ms)?;
        Ok(result)
    }

    fn read_aloud(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        key: String,
        at: &PlaceRequest,
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        let target = self.resolve_pdf_in_scope(scope, key)?;
        let result = self.looking(session_id, scope).read_aloud(
            &target,
            at,
            self.config.approval_wait,
        )?;
        self.verify_still_active(session_id, now_ms)?;
        Ok(result)
    }

    fn exec_stage_proposal(
        &self,
        session_id: &SessionId,
        scope: &SessionScope,
        kind: crate::policy::ProposalKind,
        args: &Value,
        forbidden_secrets: &[String],
        now_ms: u64,
    ) -> Result<Value, BrokerError> {
        let ParsedProposalCall {
            key,
            action,
            expected_version,
            rationale,
        } = parse_proposal_call(kind, args, forbidden_secrets)?;

        let resolved = self
            .read_port
            .resolve_resource(&ResourceLookup {
                expected_library_id: scope.library_id,
                key,
            })
            .map_err(|e| e.into_broker_error())?;
        scope.check_library(resolved.library_id)?;
        scope.check_target(&resolved.target)?;

        // Enforce strict target-kind compatibility to prevent item/attachment confusion.
        match (kind, &resolved.target) {
            (crate::policy::ProposalKind::CreateAnnotation, ResourceTarget::Item { .. }) => {
                return Err(BrokerError::InvalidArgument(
                    "annotation proposal requires an attachment target",
                ));
            }
            (
                crate::policy::ProposalKind::UpdateItem | crate::policy::ProposalKind::AddNote,
                ResourceTarget::Attachment { .. },
            ) => {
                return Err(BrokerError::InvalidArgument(
                    "proposal requires an item target",
                ));
            }
            _ => {}
        }

        if let Some(ref expected) = expected_version
            && expected != &resolved.version
        {
            return Err(BrokerError::StaleVersion);
        }

        let prop = ImmutableProposal::new(
            &self.broker_id,
            session_id.clone(),
            resolved.target.clone(),
            action,
            resolved.version.clone(),
            rationale,
            now_ms,
        )?;
        let prop_id = prop.id().clone();
        let digest = prop.digest().clone();

        // Store atomically while rechecking session liveliness & proposal quota.
        {
            let mut state = self.lock_state()?;
            let rec = state
                .sessions
                .get_mut(session_id)
                .ok_or(BrokerError::Unauthorized)?;
            match rec.state {
                SessionState::Pending => return Err(BrokerError::SessionPending),
                SessionState::Revoked { .. } => return Err(BrokerError::SessionRevoked),
                SessionState::Closed => return Err(BrokerError::SessionClosed),
                SessionState::Active => {}
            }
            if now_ms >= rec.expires_at_ms {
                return Err(BrokerError::SessionExpired);
            }
            if rec.proposal_count >= self.config.max_proposals_per_session {
                return Err(BrokerError::LimitExceeded(
                    "max proposals per session reached",
                ));
            }
            rec.proposal_count += 1;
            state.proposals.insert(prop_id.clone(), prop);
        }

        let payload = json!({
            "proposalId": prop_id.as_str(),
            "digest": digest.as_str(),
            "status": "pending",
            "kind": kind.as_str(),
            "target": resolved.target,
            "baseVersion": resolved.version,
            "requiresHostApproval": true,
        });
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|_| BrokerError::HostFailed("failed to encode proposal receipt".to_owned()))?;
        Ok(json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": payload,
        }))
    }
}

fn verify_resolved_matches_target(
    scope: &SessionScope,
    expected: &ResourceTarget,
    resolved: &ResolvedResource,
) -> Result<(), BrokerError> {
    scope.check_library(resolved.library_id)?;
    scope.check_target(&resolved.target)?;
    if &resolved.target != expected {
        return Err(BrokerError::ScopeDenied);
    }
    Ok(())
}

fn sanitize_reason(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unspecified".to_owned();
    }
    trimmed.chars().take(256).collect()
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
    .to_string()
}
