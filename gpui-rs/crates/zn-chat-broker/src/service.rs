//! High-level app-integration facade combining [`ChatBroker`],
//! [`ZincHostAdapter`], and [`LoopbackMcpServer`].
//!
//! Intended as the single entry point for Zinc's desktop app:
//! - Accepts the app's existing single [`LibraryExecutor`] (never opens a
//!   second writable connection to the live library).
//! - Binds one ephemeral authenticated loopback MCP endpoint (`127.0.0.1:0`).
//! - Keeps [`HostAuthority`] strictly internal to the host service.
//! - Issues per-session scoped tokens and ACP `mcpServers` config descriptors
//!   with immediate revocation and honest version-checked proposal commits.

use std::sync::Arc;

use serde_json::Value;

use crate::adapter::{
    LibraryExecutor, PdfBackend, QueryEmbedder, ZincAdapterConfig, ZincHostAdapter,
};
use crate::broker::{
    BrokerConfig, ChatBroker, CommitResult, RevocationReport, SessionState,
};
use crate::error::BrokerError;
use crate::proposal::{ProposalDigest, ProposalId, ProposalSnapshot};
use crate::scope::SessionScope;
use crate::token::{HostAuthority, SessionId, SessionToken};
use crate::transport::{LoopbackMcpServer, LoopbackTransportConfig};

/// Credentials and ACP endpoint descriptor for a newly opened broker session.
pub struct ActiveChatSession {
    pub session_id: SessionId,
    pub endpoint_url: String,
    pub token: SessionToken,
    /// Ready-to-pass ACP HTTP `mcpServers` entry carrying the session-scoped
    /// bearer token (never the general Zinc connector token).
    pub acp_mcp_server: Value,
}

impl std::fmt::Debug for ActiveChatSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveChatSession")
            .field("session_id", &self.session_id)
            .field("endpoint_url", &self.endpoint_url)
            .field("token", &self.token)
            .field("acp_mcp_server", &"<redacted>")
            .finish()
    }
}

/// Integrated Wave 2 chat broker service owned by the trusted Zinc host app.
pub struct ZincChatBrokerService {
    broker: Arc<ChatBroker>,
    authority: HostAuthority,
    adapter: Arc<ZincHostAdapter>,
    server: LoopbackMcpServer,
}

impl ZincChatBrokerService {
    /// Start the integrated broker service over the host's single live [`LibraryExecutor`].
    pub fn start(
        executor: Arc<dyn LibraryExecutor>,
        adapter_config: ZincAdapterConfig,
        broker_config: BrokerConfig,
        transport_config: LoopbackTransportConfig,
        pdf_backend: Option<Arc<dyn PdfBackend>>,
    ) -> Result<Self, BrokerError> {
        Self::start_with_embedder(
            executor,
            adapter_config,
            broker_config,
            transport_config,
            pdf_backend,
            None,
        )
    }

    /// Start the integrated broker service with an optional [`QueryEmbedder`] for semantic passage search.
    pub fn start_with_embedder(
        executor: Arc<dyn LibraryExecutor>,
        adapter_config: ZincAdapterConfig,
        broker_config: BrokerConfig,
        transport_config: LoopbackTransportConfig,
        pdf_backend: Option<Arc<dyn PdfBackend>>,
        embedder: Option<Arc<dyn QueryEmbedder>>,
    ) -> Result<Self, BrokerError> {
        let adapter = Arc::new(ZincHostAdapter::new_with_embedder(
            executor,
            adapter_config,
            pdf_backend,
            embedder,
        ));
        let (broker, authority) = ChatBroker::new(
            Arc::clone(&adapter) as Arc<dyn crate::host::HostReadPort>,
            Arc::clone(&adapter) as Arc<dyn crate::host::HostCommitPort>,
            broker_config,
        )?;
        let broker = Arc::new(broker);
        let server = LoopbackMcpServer::start(Arc::clone(&broker), transport_config)?;
        Ok(Self {
            broker,
            authority,
            adapter,
            server,
        })
    }

    /// Ephemeral loopback MCP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    pub fn endpoint_url(&self) -> String {
        self.server.endpoint_url()
    }

    /// Underlying [`ChatBroker`] handle (e.g. for [`crate::StdioSessionBridge`]).
    pub fn broker(&self) -> &Arc<ChatBroker> {
        &self.broker
    }

    /// Underlying [`ZincHostAdapter`] handle.
    pub fn adapter(&self) -> &Arc<ZincHostAdapter> {
        &self.adapter
    }

    /// Open and immediately activate a session-scoped ACP chat session.
    pub fn open_session(
        &self,
        scope: SessionScope,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<ActiveChatSession, BrokerError> {
        let handle = self.broker.create_session(&self.authority, scope, ttl_ms, now_ms)?;
        let acp_mcp_server = self.server.acp_mcp_server_config(&handle.token);
        Ok(ActiveChatSession {
            session_id: handle.session_id,
            endpoint_url: self.server.endpoint_url(),
            token: handle.token,
            acp_mcp_server,
        })
    }

    /// Register a pending session prior to spawning/connecting the ACP agent.
    pub fn register_pending_session(
        &self,
        scope: SessionScope,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<ActiveChatSession, BrokerError> {
        let handle = self
            .broker
            .register_pending_session(&self.authority, scope, ttl_ms, now_ms)?;
        let acp_mcp_server = self.server.acp_mcp_server_config(&handle.token);
        Ok(ActiveChatSession {
            session_id: handle.session_id,
            endpoint_url: self.server.endpoint_url(),
            token: handle.token,
            acp_mcp_server,
        })
    }

    /// Activate a pending session.
    pub fn activate_session(
        &self,
        session_id: &SessionId,
        now_ms: u64,
    ) -> Result<(), BrokerError> {
        self.broker
            .activate_session(&self.authority, session_id, now_ms)
    }

    /// Inspect a session's lifecycle state.
    pub fn session_state(&self, session_id: &SessionId) -> Result<SessionState, BrokerError> {
        self.broker.session_state(&self.authority, session_id)
    }

    /// Revoke a session (pending or active) and invalidate its revocable proposals.
    pub fn revoke_session(
        &self,
        session_id: &SessionId,
        reason: &str,
        now_ms: u64,
    ) -> Result<RevocationReport, BrokerError> {
        self.broker
            .revoke_session(&self.authority, session_id, reason, now_ms)
    }

    /// Revoke every session and all revocable proposals.
    pub fn revoke_all_sessions(
        &self,
        reason: &str,
        now_ms: u64,
    ) -> Result<RevocationReport, BrokerError> {
        self.broker
            .revoke_all_sessions(&self.authority, reason, now_ms)
    }

    /// Close a session gracefully.
    pub fn close_session(&self, session_id: &SessionId) -> Result<(), BrokerError> {
        self.broker.close_session(&self.authority, session_id)
    }

    /// The changes that wait for the user's answer.
    pub fn changes(&self) -> &Arc<crate::ChangeQueue> {
        self.broker.changes()
    }

    /// What each conversation may still do with papers.
    pub fn papers(&self) -> &Arc<crate::PaperSessions> {
        self.broker.papers()
    }

    /// List staged proposals for host approval UI.
    pub fn list_proposals(
        &self,
        session_id: Option<&SessionId>,
    ) -> Result<Vec<ProposalSnapshot>, BrokerError> {
        self.broker.list_proposals(&self.authority, session_id)
    }

    /// Retrieve one proposal snapshot for host approval UI.
    pub fn get_proposal(&self, proposal_id: &ProposalId) -> Result<ProposalSnapshot, BrokerError> {
        self.broker.get_proposal(&self.authority, proposal_id)
    }

    /// Approve a pending proposal after re-verifying version and scope.
    pub fn approve_proposal(
        &self,
        proposal_id: &ProposalId,
        now_ms: u64,
    ) -> Result<ProposalSnapshot, BrokerError> {
        self.broker
            .approve_proposal(&self.authority, proposal_id, now_ms)
    }

    /// Reject a pending or approved proposal.
    pub fn reject_proposal(
        &self,
        proposal_id: &ProposalId,
        reason: &str,
        now_ms: u64,
    ) -> Result<ProposalSnapshot, BrokerError> {
        self.broker
            .reject_proposal(&self.authority, proposal_id, reason, now_ms)
    }

    /// Commit an approved proposal at most once through Zinc's `zn-ops`/`zn-db` paths.
    pub fn commit_proposal(
        &self,
        proposal_id: &ProposalId,
        expected_digest: &ProposalDigest,
        now_ms: u64,
    ) -> Result<CommitResult, BrokerError> {
        self.broker
            .commit_proposal(&self.authority, proposal_id, expected_digest, now_ms)
    }

    /// Revoke all sessions and stop the loopback MCP listener cleanly.
    pub fn shutdown(&self, now_ms: u64) {
        let _ = self.revoke_all_sessions("service shutdown", now_ms);
        self.server.shutdown();
    }
}
