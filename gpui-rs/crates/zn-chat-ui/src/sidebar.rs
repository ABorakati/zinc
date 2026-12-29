//! Ely GPUI desktop chat sidebar widget (`ChatSidebarView`).
//! Built from Ely GPUI Components over Zinc's patched GPUI 0.3.0.
//!
//! Layout:
//! - One-line header: "AI Chat", status dot with tooltip, New chat, Settings, Close.
//! - Settings overlay (`absolute().inset_0()`) never pushes or resizes the transcript
//!   and closes automatically once connected.
//! - Transcript built on Ely's `MessageList`: user messages in a soft bubble
//!   (`MessageBubble::new(Role::User)`), assistant answers as plain full-width
//!   Markdown (`MarkdownRenderer` with fail-closed sanitizer & `CodeBlock`),
//!   tool calls as quiet `ToolCallCard` / collapsed `ToolCallGroup` lines.
//! - Empty state: short heading and suggestion buttons that fill the composer
//!   without sending ("Compare the selected papers" shown only with 2+ papers).
//! - Pending library edits appear as a compact chip above the composer ("1 edit to review")
//!   that opens the review overlay (Approve / Reject / Apply edit).
//! - Composer: one rounded box with Ely's `TextInput` on top; inside below it,
//!   "+" (scope/papers) and edit permission toggle on the left, compact assistant/model
//!   menu (`DropdownMenu`) and round up-arrow `SendButton` (turns into Stop while busy)
//!   on the right. At narrow widths (280px), the model label shortens first, then the
//!   permission text hides; nothing wraps to a second row or overflows.
//! - Under the box, small and muted: the scope chip ("1 paper", "Collection: 329 papers")
//!   opening the scope menu (4 scope choices, "Send titles" switch, Clear, trusted papers).
//! - Privacy notice shown once per assistant (remembered in prefs) and re-openable from
//!   Settings. No permanent "Runs with your permissions" row, no "Untrusted agent output"
//!   footer, no duplicate "You" label, no "Policy:"/"Auth:"/"Ultracode:" jargon.

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use ely_agent::{ToolCallCard, ToolCallGroup};
use ely_chat::{
    CodeBlock, MessageBubble, MessageList, Role, SendButton, StepState, StreamingCursor,
};
use ely_core::{
    buttons::{Button, ButtonVariant, IconButton},
    data_display::{Badge, Tone},
    feedback::Alert,
    forms::{Enter, Input, InputEvent, Switch, TextInput},
    menus::{Menu, MenuItem, menu_under},
    motion::{ProgressBar, Spinner},
    primitives::{Icon, IconName, Severity, Tooltip},
    theme::{ActiveTheme, ControlSize, IconSize, Radius, TextSize},
};
use ely_documents::MarkdownRenderer;
use gpui::{
    AppContext as _, Bounds, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas, div,
    prelude::FluentBuilder as _, px,
};

use crate::contract::{
    ActiveTurnState, AddonSetupPhase, AddonSetupView, AgentAuthStatus, AgentConnectionState,
    AgentDescriptor, ChatControllerEnvelope, ChatLimits, ChatMessageSpec, ChatPolicyError,
    ChatQuoteItem, ChatRole, ChatScopeMode, ChatSidebarEvent, ChatSidebarSnapshot, ChatSourceSpec,
    ChatStreamStatus, CitationPreview, DynamicConfigKindView, DynamicConfigOptionView,
    PendingPermissionRequest, PermissionPosture, ProposalActionView, ProposalReviewItem,
    ProposalReviewStatus, SidebarLimits, ToolCallView, TrustWarningState, TrustedCitations,
    contains_nul,
};
use crate::rich_markdown::{
    RichRenderCtx, ast_has_citations, parse_safe_markdown_ast, render_safe_markdown_ast,
    trim_incomplete_streaming_cite,
};
use crate::security::{
    BlockedImageLog, parse_trusted_citation_uri, sanitize_display_text,
    sanitize_untrusted_markdown, validate_trusted_source,
};

/// Callback sink for sequenced Wave 2 sidebar events routed to the chat controller.
pub type SidebarEventSink = Arc<dyn Fn(ChatControllerEnvelope) + Send + Sync>;

/// Configuration for constructing a [`ChatSidebarView`].
#[derive(Clone, Default)]
pub struct ChatSidebarConfig {
    pub chat_limits: ChatLimits,
    pub sidebar_limits: SidebarLimits,
    pub initial_snapshot: ChatSidebarSnapshot,
    pub event_sink: Option<SidebarEventSink>,
}

/// One transcript row owned by [`ChatSidebarView`].
struct SidebarMessageRow {
    id: SharedString,
    role: ChatRole,
    status: ChatStreamStatus,
    markdown: String,
    tool_calls: Vec<ToolCallView>,
    quotes: Vec<ChatQuoteItem>,
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn papers_phrase(n: usize) -> String {
    if n == 1 {
        "1 paper".to_owned()
    } else {
        format!("{} papers", format_count(n))
    }
}

fn shorten_label(s: &str, max_chars: usize) -> String {
    let clean = sanitize_display_text(s, max_chars.saturating_mul(4).max(16), false);
    if clean.chars().count() <= max_chars {
        return clean;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = clean.chars().take(keep).collect();
    out.push('…');
    out
}

fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        let mb = b / MB;
        if mb >= 10.0 || (mb.fract() < 0.05) {
            format!("{mb:.0} MB")
        } else {
            format!("{mb:.1} MB")
        }
    } else if b >= KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else {
        format!("{bytes} B")
    }
}

fn format_download_progress(received: u64, total: Option<u64>) -> String {
    match total {
        Some(t) if t > 0 => {
            const MB: f64 = 1024.0 * 1024.0;
            if t >= 1024 * 1024 {
                let r_mb = received as f64 / MB;
                let t_mb = t as f64 / MB;
                if t_mb >= 10.0 {
                    format!("{r_mb:.0} of {t_mb:.0} MB")
                } else {
                    format!("{r_mb:.1} of {t_mb:.1} MB")
                }
            } else {
                format!(
                    "{} of {}",
                    format_bytes_human(received),
                    format_bytes_human(t)
                )
            }
        }
        _ => format_bytes_human(received),
    }
}

pub fn truncate_middle_path(path: &str, max_chars: usize) -> String {
    let clean = sanitize_display_text(path, 1024, false);
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= max_chars || max_chars < 6 {
        return clean;
    }
    let head_len = (max_chars - 1) / 2;
    let tail_len = max_chars - 1 - head_len;
    let mut out = String::with_capacity(max_chars + 3);
    out.extend(&chars[..head_len]);
    out.push('…');
    out.extend(&chars[chars.len() - tail_len..]);
    out
}

/// Optional desktop Ely GPUI sidebar widget for Zinc's ACP chat integration.
pub struct ChatSidebarView {
    rev: u64,
    next_seq: Arc<AtomicU64>,
    chat_limits: ChatLimits,
    sidebar_limits: SidebarLimits,
    controller_attached: bool,
    ai_chat_enabled: bool,
    agents: Vec<AgentDescriptor>,
    selected_agent_id: Option<String>,
    selected_model_id: Option<String>,
    current_mode: Option<String>,
    config_options: Vec<DynamicConfigOptionView>,
    pending_permissions: Vec<PendingPermissionRequest>,
    custom_agent_summary: Option<String>,
    addon_setup: Option<AddonSetupView>,
    addon_list_expanded: bool,
    /// Scroll area of the choose-an-assistant screen: the heading, then one child per assistant.
    choose_scroll: ScrollHandle,
    permission_posture: PermissionPosture,
    scope_mode: ChatScopeMode,
    scope_item_count: usize,
    selected_item_count: usize,
    active_collection_name: Option<String>,
    sources_total_count: usize,
    trust_warning: TrustWarningState,
    connection: AgentConnectionState,
    active_turn: Option<ActiveTurnState>,
    context: crate::contract::ChatContextSnapshot,
    trusted_citations: Arc<TrustedCitations>,
    citation_previews: Arc<BTreeMap<String, CitationPreview>>,
    sources: Vec<ChatSourceSpec>,
    proposals: Vec<ProposalReviewItem>,
    status_banner: Option<String>,
    settings_open: bool,
    scope_menu_open: bool,
    proposals_open: bool,
    show_privacy_notice: bool,
    expanded_setup_agent_id: Option<String>,
    custom_form_open: bool,
    custom_name_input: Entity<TextInput>,
    custom_exe_input: Entity<TextInput>,
    custom_args_input: Entity<TextInput>,
    sidebar_width: Pixels,
    last_transcript_bounds: Option<Bounds<Pixels>>,
    last_composer_box_bounds: Option<Bounds<Pixels>>,
    last_composer_footer_bounds: Option<Bounds<Pixels>>,
    last_composer_send_bounds: Option<Bounds<Pixels>>,
    messages: Vec<SidebarMessageRow>,
    message_index: HashMap<String, usize>,
    composer: Entity<TextInput>,
    composer_quotes: Vec<ChatQuoteItem>,
    event_sink: Option<SidebarEventSink>,
    queued_events: Arc<Mutex<Vec<ChatControllerEnvelope>>>,
    blocked_images: BlockedImageLog,
    rejected_clicks: Arc<AtomicUsize>,
    _subscriptions: Vec<Subscription>,
}

impl ChatSidebarView {
    /// Creates a new sidebar view with fail-closed defaults.
    pub fn new(window: &mut Window, cx: &mut Context<Self>, config: ChatSidebarConfig) -> Self {
        let composer = cx.new(|cx| {
            TextInput::new(window, cx)
                .multi_line(1, 4)
                .placeholder("Ask about your papers…")
        });
        let custom_name_input =
            cx.new(|cx| TextInput::new(window, cx).placeholder("Name (e.g. My Assistant)"));
        let custom_exe_input =
            cx.new(|cx| TextInput::new(window, cx).placeholder("Command (e.g. node)"));
        let custom_args_input =
            cx.new(|cx| TextInput::new(window, cx).placeholder("Arguments (optional)"));

        let sub_composer =
            cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
                if *ev == InputEvent::Submit {
                    let _ = this.submit_composer(window, cx);
                }
            });

        let blocked_images = BlockedImageLog::new(config.chat_limits.max_blocked_uris);
        let mut view = Self {
            rev: 1,
            next_seq: Arc::new(AtomicU64::new(1)),
            chat_limits: config.chat_limits,
            sidebar_limits: config.sidebar_limits,
            controller_attached: false,
            ai_chat_enabled: false,
            agents: Vec::new(),
            selected_agent_id: None,
            selected_model_id: None,
            current_mode: None,
            config_options: Vec::new(),
            pending_permissions: Vec::new(),
            custom_agent_summary: None,
            addon_setup: None,
            addon_list_expanded: false,
            choose_scroll: ScrollHandle::new(),
            permission_posture: PermissionPosture::ReadAndProposals,
            scope_mode: ChatScopeMode::SelectedItems,
            scope_item_count: 0,
            selected_item_count: 0,
            active_collection_name: None,
            sources_total_count: 0,
            trust_warning: TrustWarningState::default(),
            connection: AgentConnectionState::Disconnected,
            active_turn: None,
            context: crate::contract::ChatContextSnapshot::default(),
            trusted_citations: Arc::new(TrustedCitations::empty()),
            citation_previews: Arc::new(BTreeMap::new()),
            sources: Vec::new(),
            proposals: Vec::new(),
            status_banner: None,
            settings_open: false,
            scope_menu_open: false,
            proposals_open: false,
            show_privacy_notice: false,
            expanded_setup_agent_id: None,
            custom_form_open: false,
            custom_name_input,
            custom_exe_input,
            custom_args_input,
            sidebar_width: px(360.),
            last_transcript_bounds: None,
            last_composer_box_bounds: None,
            last_composer_footer_bounds: None,
            last_composer_send_bounds: None,
            messages: Vec::new(),
            message_index: HashMap::new(),
            composer,
            composer_quotes: Vec::new(),
            event_sink: config.event_sink,
            queued_events: Arc::new(Mutex::new(Vec::new())),
            blocked_images,
            rejected_clicks: Arc::new(AtomicUsize::new(0)),
            _subscriptions: vec![sub_composer],
        };

        let _ = view.apply_snapshot(config.initial_snapshot, window, cx);
        view
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn proposal_count(&self) -> usize {
        self.proposals.len()
    }

    pub fn trusted_source_count(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| validate_trusted_source(s, &self.trusted_citations).is_some())
            .count()
    }

    pub fn is_controller_attached(&self) -> bool {
        self.controller_attached
    }

    pub fn is_settings_open(&self) -> bool {
        self.settings_open
    }

    pub fn is_scope_menu_open(&self) -> bool {
        self.scope_menu_open
    }

    pub fn is_proposals_open(&self) -> bool {
        self.proposals_open
    }

    pub fn addon_setup(&self) -> Option<&AddonSetupView> {
        self.addon_setup.as_ref()
    }

    pub fn is_addon_install_active(&self) -> bool {
        self.addon_setup.as_ref().is_some_and(|s| {
            matches!(
                s.phase,
                AddonSetupPhase::Checking
                    | AddonSetupPhase::Downloading { .. }
                    | AddonSetupPhase::Starting
            )
        })
    }

    /// Returns `true` when "Install add-on" should be disabled for `agent_id`
    /// (because another install is running, or this agent already has one running/open).
    pub fn is_addon_install_disabled_for(&self, agent_id: &str) -> bool {
        let Some(setup) = self.addon_setup.as_ref() else {
            return false;
        };
        if setup.agent_id == agent_id {
            !matches!(setup.phase, AddonSetupPhase::Failed { .. })
        } else {
            matches!(
                setup.phase,
                AddonSetupPhase::Checking
                    | AddonSetupPhase::Downloading { .. }
                    | AddonSetupPhase::Starting
            )
        }
    }

    pub fn set_settings_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.scope_menu_open = false;
        self.proposals_open = false;
        self.settings_open = open;
        self.emit_event(ChatSidebarEvent::ToggleSettings { open });
        cx.notify();
    }

    pub fn set_scope_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.proposals_open = false;
        self.scope_menu_open = open;
        cx.notify();
    }

    pub fn set_proposals_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.scope_menu_open = false;
        self.proposals_open = open;
        cx.notify();
    }

    pub fn fill_composer(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.composer.update(cx, |input, cx| {
            input.set_text(text, cx);
        });
        cx.notify();
    }

    pub fn is_trust_gate_blocking(&self) -> bool {
        !self
            .trust_warning
            .can_send_to_agent(self.selected_agent_id.as_deref())
    }

    /// Sending is allowed whenever AI Chat is on, an assistant is chosen, the
    /// one-time notice is acknowledged, and no turn or connect is already running.
    /// Sending while disconnected auto-connects the assistant.
    pub fn can_submit_now(&self) -> bool {
        self.controller_attached
            && self.ai_chat_enabled
            && self.selected_agent_id.is_some()
            && !self.is_trust_gate_blocking()
            && self.active_turn.is_none()
            && !matches!(self.connection, AgentConnectionState::Connecting)
    }

    pub fn active_turn(&self) -> Option<&ActiveTurnState> {
        self.active_turn.as_ref()
    }

    pub fn composer(&self) -> &Entity<TextInput> {
        &self.composer
    }

    pub fn composer_quotes(&self) -> &[ChatQuoteItem] {
        &self.composer_quotes
    }

    /// Focuses the composer text input so the user can type immediately after "Ask AI".
    pub fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.composer.read(cx).focus().clone();
        window.focus(&handle, cx);
    }

    /// Adds reader quotes as chips above the composer without sending.
    /// Duplicates for the same `cite_uri` are ignored. Focuses the composer.
    pub fn add_composer_quotes(
        &mut self,
        quotes: Vec<ChatQuoteItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        const MAX_COMPOSER_QUOTES: usize = 12;
        let mut added = 0usize;
        for q in quotes {
            if q.validate().is_err() {
                continue;
            }
            if self.composer_quotes.len() >= MAX_COMPOSER_QUOTES {
                break;
            }
            if self
                .composer_quotes
                .iter()
                .any(|existing| existing.cite_uri == q.cite_uri)
            {
                continue;
            }
            self.composer_quotes.push(q);
            added += 1;
        }
        self.focus_composer(window, cx);
        cx.notify();
        added
    }

    /// Removes one attached quote chip from the composer by canonical `cite_uri`.
    pub fn remove_composer_quote(&mut self, cite_uri: &str, cx: &mut Context<Self>) -> bool {
        let before = self.composer_quotes.len();
        self.composer_quotes.retain(|q| q.cite_uri != cite_uri);
        let removed = self.composer_quotes.len() != before;
        if removed {
            cx.notify();
        }
        removed
    }

    /// Updates `out_of_scope` flags on attached composer quotes (e.g. after adding a paper).
    pub fn set_composer_quote_scope_membership(
        &mut self,
        is_connected: bool,
        in_scope: impl Fn(&str) -> bool,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for q in &mut self.composer_quotes {
            let next = is_connected && !in_scope(&q.item_key);
            if q.out_of_scope != next {
                q.out_of_scope = next;
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub fn blocked_image_count(&self) -> usize {
        self.blocked_images.total_blocked()
    }

    pub fn blocked_image_samples(&self) -> Vec<String> {
        self.blocked_images.samples()
    }

    pub fn rejected_click_count(&self) -> usize {
        self.rejected_clicks.load(Ordering::SeqCst)
    }

    pub fn last_transcript_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_transcript_bounds
    }

    pub fn last_composer_box_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_composer_box_bounds
    }

    pub fn last_composer_footer_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_composer_footer_bounds
    }

    pub fn last_composer_send_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_composer_send_bounds
    }

    pub fn waiting_proposal_count(&self) -> usize {
        self.proposals
            .iter()
            .filter(|p| p.is_waiting() || p.is_stale())
            .count()
    }

    /// Number of papers currently in scope (used to show/hide "Compare the selected papers").
    pub fn current_paper_count(&self) -> usize {
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let selected_count = self
            .selected_item_count
            .max(self.context.selected_items.len());
        match self.scope_mode {
            ChatScopeMode::SelectedItems => {
                if is_connected {
                    self.scope_item_count
                } else if selected_count > 0 {
                    selected_count
                } else if self.context.active_reader.is_some() {
                    1
                } else {
                    0
                }
            }
            ChatScopeMode::OpenPdf => {
                usize::from(is_connected || self.context.active_reader.is_some())
            }
            ChatScopeMode::CurrentCollection | ChatScopeMode::WholeLibrary => self.scope_item_count,
        }
    }

    /// Returns the empty-state suggestion prompts for the current scope.
    pub fn suggestion_prompts(&self) -> Vec<&'static str> {
        let mut items = vec!["Summarise this paper"];
        if self.current_paper_count() >= 2 {
            items.push("Compare the selected papers");
        }
        items.push("Suggest tags");
        items
    }

    pub fn drain_events(&self) -> Vec<ChatControllerEnvelope> {
        let mut guard = self.queued_events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Surfaces an explicit host error banner when applying a snapshot fails.
    pub fn set_status_banner(&mut self, banner: Option<String>, cx: &mut Context<Self>) {
        self.status_banner = banner;
        self.rev = self.rev.saturating_add(1);
        cx.notify();
    }

    /// Emits a sidebar event directly (useful in controller/integration tests).
    pub fn emit_sidebar_event(&self, event: ChatSidebarEvent) -> ChatControllerEnvelope {
        self.emit_event(event)
    }

    /// Atomically validates and applies a complete controller snapshot.
    /// Existing state stays untouched if validation fails.
    pub fn apply_snapshot(
        &mut self,
        snapshot: ChatSidebarSnapshot,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        snapshot.validate(&self.chat_limits, &self.sidebar_limits)?;

        let was_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let now_connected = matches!(snapshot.connection, AgentConnectionState::Connected { .. });

        let mut new_messages = Vec::with_capacity(snapshot.messages.len());
        let mut new_index = HashMap::with_capacity(snapshot.messages.len());
        for (ix, msg) in snapshot.messages.into_iter().enumerate() {
            new_index.insert(msg.id.clone(), ix);
            new_messages.push(SidebarMessageRow {
                id: msg.id.into(),
                role: msg.role,
                status: msg.status,
                markdown: msg.markdown,
                tool_calls: msg.tool_calls,
                quotes: msg.quotes,
            });
        }

        self.rev = snapshot.rev;
        self.controller_attached = snapshot.controller_attached;
        self.ai_chat_enabled = snapshot.ai_chat_enabled;
        self.agents = snapshot.agents;
        self.selected_agent_id = snapshot.selected_agent_id;
        self.selected_model_id = snapshot.selected_model_id;
        self.current_mode = snapshot.current_mode;
        self.config_options = snapshot.config_options;
        self.pending_permissions = snapshot.pending_permissions;
        self.custom_agent_summary = snapshot.custom_agent_summary;
        let prev_setup_agent = self.addon_setup.as_ref().map(|s| s.agent_id.as_str());
        let next_setup_agent = snapshot.addon_setup.as_ref().map(|s| s.agent_id.as_str());
        if prev_setup_agent != next_setup_agent {
            self.addon_list_expanded = false;
        }
        let asks = |setup: &Option<AddonSetupView>| {
            setup
                .as_ref()
                .is_some_and(|s| matches!(s.phase, AddonSetupPhase::Consent { .. }))
        };
        let asks_now = asks(&snapshot.addon_setup) && !asks(&self.addon_setup);
        self.addon_setup = snapshot.addon_setup;
        if asks_now && let Some(ix) = self.addon_row_index() {
            // The question ends in two buttons that can be below the visible part.
            self.choose_scroll.scroll_to_item(ix);
        }
        self.permission_posture = snapshot.permission_posture;
        self.scope_mode = snapshot.scope_mode;
        self.scope_item_count = snapshot.scope_item_count;
        self.selected_item_count = snapshot.selected_item_count;
        self.active_collection_name = snapshot.active_collection_name;
        self.sources_total_count = snapshot.sources_total_count;
        self.trust_warning = snapshot.trust_warning;
        self.connection = snapshot.connection;
        self.active_turn = snapshot.active_turn;
        self.context = snapshot.context;
        self.trusted_citations = Arc::new(snapshot.trusted_citations);
        self.citation_previews = Arc::new(snapshot.citation_previews);
        self.sources = snapshot.sources;
        self.proposals = snapshot.proposals;
        self.status_banner = snapshot.status_banner;
        self.messages = new_messages;
        self.message_index = new_index;

        // Close settings automatically once connected.
        if !was_connected && now_connected {
            self.settings_open = false;
        }
        if self.is_trust_gate_blocking() {
            self.show_privacy_notice = false;
        }
        if self.proposals.is_empty() {
            self.proposals_open = false;
        }

        let disabled =
            !self.controller_attached || !self.ai_chat_enabled || self.is_trust_gate_blocking();
        self.composer.update(cx, |input, cx| {
            input.set_disabled(disabled, cx);
        });
        cx.notify();
        Ok(())
    }

    /// Updates only the read-only host selection/reader context snapshot.
    pub fn set_context(
        &mut self,
        context: crate::contract::ChatContextSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.context = context;
        self.rev = self.rev.saturating_add(1);
        cx.notify();
    }

    /// Replaces the broker-authoritative trusted citation allowlist and redraws.
    pub fn set_trusted_citations(&mut self, trusted: TrustedCitations, cx: &mut Context<Self>) {
        self.trusted_citations = Arc::new(trusted);
        cx.notify();
    }

    /// Replaces the staged edit proposals after validating bounds and digests.
    pub fn set_proposals(
        &mut self,
        proposals: Vec<ProposalReviewItem>,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        if proposals.len() > self.sidebar_limits.max_proposals {
            return Err(ChatPolicyError::ProposalLimitExceeded {
                max: self.sidebar_limits.max_proposals,
            });
        }
        let mut seen = std::collections::BTreeSet::new();
        for p in &proposals {
            p.validate(&self.sidebar_limits)?;
            if !seen.insert(p.proposal_id.as_str()) {
                return Err(ChatPolicyError::DuplicateMessageId {
                    id: p.proposal_id.clone(),
                });
            }
        }
        self.proposals = proposals;
        if self.proposals.is_empty() {
            self.proposals_open = false;
        }
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(())
    }

    /// Appends one controller-accepted message to the transcript.
    pub fn push_message(
        &mut self,
        spec: ChatMessageSpec,
        cx: &mut Context<Self>,
    ) -> Result<usize, ChatPolicyError> {
        if self.messages.len() >= self.chat_limits.max_messages {
            return Err(ChatPolicyError::MessageLimitExceeded {
                max: self.chat_limits.max_messages,
            });
        }
        spec.validate(&self.chat_limits)?;
        if self.message_index.contains_key(&spec.id) {
            return Err(ChatPolicyError::DuplicateMessageId { id: spec.id });
        }
        let idx = self.messages.len();
        self.message_index.insert(spec.id.clone(), idx);
        self.messages.push(SidebarMessageRow {
            id: spec.id.into(),
            role: spec.role,
            status: spec.status,
            markdown: spec.markdown,
            tool_calls: spec.tool_calls,
            quotes: spec.quotes,
        });
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(idx)
    }

    /// Appends a streamed Markdown chunk to an existing streaming message.
    pub fn append_stream_chunk(
        &mut self,
        message_id: &str,
        chunk: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        if contains_nul(chunk) {
            return Err(ChatPolicyError::ContainsNulByte {
                field: "stream.chunk",
            });
        }
        if chunk.len() > self.chat_limits.max_stream_chunk_bytes {
            return Err(ChatPolicyError::StreamChunkTooLarge {
                len: chunk.len(),
                max: self.chat_limits.max_stream_chunk_bytes,
            });
        }
        let Some(&idx) = self.message_index.get(message_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: message_id.to_owned(),
            });
        };
        let row = &mut self.messages[idx];
        if row.status != ChatStreamStatus::Streaming {
            return Err(ChatPolicyError::MessageNotStreaming {
                id: message_id.to_owned(),
            });
        }
        let next_len = row.markdown.len().checked_add(chunk.len()).ok_or(
            ChatPolicyError::MessageTooLarge {
                len: usize::MAX,
                max: self.chat_limits.max_message_bytes,
            },
        )?;
        if next_len > self.chat_limits.max_message_bytes {
            return Err(ChatPolicyError::MessageTooLarge {
                len: next_len,
                max: self.chat_limits.max_message_bytes,
            });
        }
        if chunk.is_empty() {
            return Ok(());
        }
        row.markdown.push_str(chunk);
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(())
    }

    /// Transitions a message status.
    pub fn set_message_status(
        &mut self,
        message_id: &str,
        status: ChatStreamStatus,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        if let ChatStreamStatus::Error { message } = &status
            && contains_nul(message)
        {
            return Err(ChatPolicyError::ContainsNulByte {
                field: "message.status.message",
            });
        }
        let Some(&idx) = self.message_index.get(message_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: message_id.to_owned(),
            });
        };
        self.messages[idx].status = status;
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(())
    }

    /// Updates active turn streaming/cancel state.
    pub fn set_active_turn(
        &mut self,
        active_turn: Option<ActiveTurnState>,
        cx: &mut Context<Self>,
    ) {
        self.active_turn = active_turn;
        self.rev = self.rev.saturating_add(1);
        cx.notify();
    }

    /// Validates and emits `SubmitPrompt` without fabricating a user message.
    /// When disconnected, the controller auto-connects and sends the prompt.
    pub fn submit_composer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<ChatControllerEnvelope>, ChatPolicyError> {
        if !self.controller_attached
            || !self.ai_chat_enabled
            || self.selected_agent_id.is_none()
            || matches!(self.connection, AgentConnectionState::Connecting)
        {
            return Err(ChatPolicyError::ComposerDisabled);
        }
        if self.is_trust_gate_blocking() {
            return Err(ChatPolicyError::TrustNotAcknowledged);
        }
        if let Some(turn) = &self.active_turn {
            return Err(ChatPolicyError::TurnAlreadyActive {
                turn_id: turn.turn_id.clone(),
            });
        }
        let raw = self.composer.read(cx).text().to_owned();
        if contains_nul(&raw) {
            return Err(ChatPolicyError::ContainsNulByte { field: "composer" });
        }
        if raw.len() > self.chat_limits.max_composer_bytes {
            return Err(ChatPolicyError::ComposerTooLarge {
                len: raw.len(),
                max: self.chat_limits.max_composer_bytes,
            });
        }
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.scope_menu_open = false;
        let quotes = std::mem::take(&mut self.composer_quotes);
        let env = self.emit_event(ChatSidebarEvent::SubmitPrompt {
            text: trimmed,
            agent_id: self.selected_agent_id.clone(),
            model_id: self.selected_model_id.clone(),
            include_context: self.context.include_in_prompt,
            quotes,
        });
        self.composer.update(cx, |input, cx| {
            input.set_text("", cx);
        });
        cx.notify();
        Ok(Some(env))
    }

    /// Requests cancellation of the active turn, if one is cancellable.
    pub fn request_cancel_turn(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(turn) = self.active_turn.as_ref() else {
            return false;
        };
        if !turn.cancellable {
            return false;
        }
        let turn_id = turn.turn_id.clone();
        self.emit_event(ChatSidebarEvent::CancelTurn { turn_id });
        cx.notify();
        true
    }

    /// Emits `ApproveProposal` bound strictly to the immutable proposal id, digest, and base version.
    pub fn request_approve_proposal(
        &self,
        proposal_id: &str,
    ) -> Result<ChatControllerEnvelope, ChatPolicyError> {
        let Some(item) = self.proposals.iter().find(|p| p.proposal_id == proposal_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: proposal_id.to_owned(),
            });
        };
        if !item.can_approve() {
            return Err(ChatPolicyError::InvalidProposalState {
                proposal_id: proposal_id.to_owned(),
                action: "approve",
            });
        }
        Ok(self.emit_event(ChatSidebarEvent::ApproveProposal {
            proposal_id: item.proposal_id.clone(),
            digest: item.digest.clone(),
            expected_version: item.base_version.clone(),
        }))
    }

    /// Emits `RejectProposal` bound strictly to the immutable proposal id and digest.
    pub fn request_reject_proposal(
        &self,
        proposal_id: &str,
        reason: &str,
    ) -> Result<ChatControllerEnvelope, ChatPolicyError> {
        let Some(item) = self.proposals.iter().find(|p| p.proposal_id == proposal_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: proposal_id.to_owned(),
            });
        };
        if !item.can_reject() {
            return Err(ChatPolicyError::InvalidProposalState {
                proposal_id: proposal_id.to_owned(),
                action: "reject",
            });
        }
        Ok(self.emit_event(ChatSidebarEvent::RejectProposal {
            proposal_id: item.proposal_id.clone(),
            digest: item.digest.clone(),
            reason: sanitize_display_text(
                reason,
                self.sidebar_limits.max_display_text_bytes,
                false,
            ),
        }))
    }

    /// Emits `CommitProposal` bound strictly to the immutable proposal id, digest, and approved version.
    pub fn request_commit_proposal(
        &self,
        proposal_id: &str,
    ) -> Result<ChatControllerEnvelope, ChatPolicyError> {
        let Some(item) = self.proposals.iter().find(|p| p.proposal_id == proposal_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: proposal_id.to_owned(),
            });
        };
        let Some(expected_version) = item.expected_version_for_commit() else {
            return Err(ChatPolicyError::InvalidProposalState {
                proposal_id: proposal_id.to_owned(),
                action: "commit",
            });
        };
        Ok(self.emit_event(ChatSidebarEvent::CommitProposal {
            proposal_id: item.proposal_id.clone(),
            digest: item.digest.clone(),
            expected_version: expected_version.to_owned(),
        }))
    }

    fn emit_event(&self, event: ChatSidebarEvent) -> ChatControllerEnvelope {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let env = ChatControllerEnvelope {
            seq,
            rev: self.rev,
            event,
        };
        if let Some(sink) = &self.event_sink {
            sink(env.clone());
        }
        let mut guard = self.queued_events.lock().unwrap_or_else(|p| p.into_inner());
        guard.push(env.clone());
        env
    }

    fn selected_agent(&self) -> Option<&AgentDescriptor> {
        let id = self.selected_agent_id.as_deref()?;
        self.agents.iter().find(|a| a.id == id)
    }

    fn scope_chip_label(&self) -> SharedString {
        let count = self.current_paper_count();
        match self.scope_mode {
            ChatScopeMode::SelectedItems => {
                if count == 0 {
                    "No papers".into()
                } else {
                    papers_phrase(count).into()
                }
            }
            ChatScopeMode::OpenPdf => {
                if count > 0 {
                    "Open PDF".into()
                } else {
                    "No PDF open".into()
                }
            }
            ChatScopeMode::CurrentCollection => {
                let name = self
                    .active_collection_name
                    .as_deref()
                    .map(|s| shorten_label(s, 18))
                    .unwrap_or_else(|| "Collection".to_owned());
                if count > 0 {
                    format!("{name}: {}", papers_phrase(count)).into()
                } else {
                    name.into()
                }
            }
            ChatScopeMode::WholeLibrary => {
                if count > 0 {
                    format!("Library: {}", papers_phrase(count)).into()
                } else {
                    "Whole library".into()
                }
            }
        }
    }

    fn assistant_model_char_budgets(&self) -> (usize, usize) {
        let width_f32: f32 = self.sidebar_width.into();
        if width_f32 < 310. {
            (6, 6)
        } else if width_f32 < 390. {
            (11, 11)
        } else if width_f32 < 480. {
            (14, 16)
        } else {
            (18, 28)
        }
    }

    fn compact_assistant_label(&self) -> SharedString {
        let (max_agent, _) = self.assistant_model_char_budgets();
        let name = self
            .selected_agent()
            .map(|a| a.display_name.as_str())
            .unwrap_or("Assistant");
        shorten_label(name, max_agent).into()
    }

    fn compact_model_label(&self) -> SharedString {
        let (_, max_model) = self.assistant_model_char_budgets();
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let model_name = self.selected_agent().and_then(|a| {
            self.selected_model_id
                .as_deref()
                .and_then(|mid| a.models.iter().find(|m| m.id == mid))
                .map(|m| m.label.as_str())
                .or_else(|| {
                    is_connected
                        .then(|| a.models.first().map(|m| m.label.as_str()))
                        .flatten()
                })
        });
        match model_name {
            Some(m) => shorten_label(m, max_model).into(),
            None => shorten_label("Model", max_model).into(),
        }
    }

    fn build_assistant_menu(&self, cx: &mut Context<Self>) -> Menu {
        let mut menu = Menu::new();
        if self.agents.is_empty() {
            return menu;
        }
        let mut items = Vec::new();
        for agent in &self.agents {
            let selected = self.selected_agent_id.as_deref() == Some(agent.id.as_str());
            let suffix = if !agent.installed {
                " (not installed)"
            } else if !agent.acp_supported {
                " (needs add-on)"
            } else {
                ""
            };
            let label = format!(
                "{}{suffix}",
                sanitize_display_text(&agent.display_name, 48, false)
            );
            let agent_id = agent.id.clone();
            let weak = cx.entity().downgrade();
            items.push(
                MenuItem::radio(label, selected)
                    .disabled(!agent.is_selectable())
                    .on_click(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.emit_event(ChatSidebarEvent::SelectAgent {
                                agent_id: agent_id.clone(),
                            });
                            cx.notify();
                        });
                    }),
            );
        }
        menu = menu.group("Assistant", items);
        menu
    }

    fn build_model_menu(&self, cx: &mut Context<Self>) -> Menu {
        let menu = Menu::new();
        let Some(agent) = self.selected_agent() else {
            return menu;
        };
        if agent.models.is_empty() {
            return menu;
        }
        let mut items = Vec::new();
        for model in &agent.models {
            let selected = self.selected_model_id.as_deref() == Some(model.id.as_str());
            let agent_id = agent.id.clone();
            let model_id = model.id.clone();
            let weak = cx.entity().downgrade();
            items.push(
                MenuItem::radio(sanitize_display_text(&model.label, 64, false), selected).on_click(
                    move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.emit_event(ChatSidebarEvent::SelectModel {
                                agent_id: agent_id.clone(),
                                model_id: model_id.clone(),
                            });
                            cx.notify();
                        });
                    },
                ),
            );
        }
        menu.group("Model", items)
    }

    /// Ready first, needs an add-on second, not installed last.
    fn agents_in_row_order(&self) -> Vec<&AgentDescriptor> {
        let mut ordered: Vec<&AgentDescriptor> = self.agents.iter().collect();
        ordered.sort_by_key(|a| {
            if a.installed && a.acp_supported {
                0u8
            } else if a.installed {
                1u8
            } else {
                2u8
            }
        });
        ordered
    }

    /// Child of `choose_scroll` with the add-on being installed.
    fn addon_row_index(&self) -> Option<usize> {
        let setup = self.addon_setup.as_ref()?;
        let row = self
            .agents_in_row_order()
            .iter()
            .position(|a| a.id == setup.agent_id)?;
        Some(row + 1)
    }

    /// Whether the end of the add-on question, with its buttons, is in view. For tests.
    pub fn addon_buttons_in_view(&self) -> bool {
        let row = self
            .addon_row_index()
            .and_then(|ix| self.choose_scroll.bounds_for_item(ix));
        row.is_some_and(|row| {
            row.bottom() + self.choose_scroll.offset().y <= self.choose_scroll.bounds().bottom()
        })
    }

    /// Adds one child per assistant to `list`, and then the row for another assistant.
    fn render_assistant_rows(
        &self,
        mut list: Stateful<Div>,
        cx: &mut Context<Self>,
        in_settings: bool,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let is_connecting = matches!(self.connection, AgentConnectionState::Connecting);
        let selected_id = self.selected_agent_id.clone();

        for agent in self.agents_in_row_order() {
            let agent_id = agent.id.clone();
            let name = sanitize_display_text(&agent.display_name, 48, false);
            let is_this_selected = selected_id.as_deref() == Some(agent.id.as_str());
            let is_this_connected = is_connected && is_this_selected;
            let is_this_connecting = is_connecting && is_this_selected;

            if agent.installed && agent.acp_supported {
                let row_id = SharedString::from(format!(
                    "assistant-row-{}-{}",
                    if in_settings { "s" } else { "e" },
                    agent.id
                ));
                let action = if in_settings && is_this_connected {
                    let weak_disc = cx.entity().downgrade();
                    Button::new(SharedString::from(format!("{row_id}-disc")), "Disconnect")
                        .variant(ButtonVariant::Danger)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_disc.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::DisconnectAgent);
                                cx.notify();
                            });
                        })
                } else if is_this_connecting {
                    Button::new(
                        SharedString::from(format!("{row_id}-connecting")),
                        "Connecting…",
                    )
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Sm)
                    .disabled(true)
                } else {
                    let weak_conn = cx.entity().downgrade();
                    let aid = agent_id.clone();
                    Button::new(SharedString::from(format!("{row_id}-conn")), "Connect")
                        .variant(if !is_connected {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        })
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_conn.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::ConnectAgent {
                                    agent_id: aid.clone(),
                                });
                                cx.notify();
                            });
                        })
                };
                list = list.child(
                    div()
                        .id(row_id)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(theme.radius(Radius::Md))
                        .border_1()
                        .border_color(if is_this_connected {
                            colors.success
                        } else {
                            colors.border
                        })
                        .bg(colors.surface)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme.text_size(TextSize::Sm))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.fg)
                                        .child(name),
                                )
                                .child(
                                    div().flex().flex_row().child(
                                        Badge::new(if is_this_connected {
                                            "Connected"
                                        } else {
                                            "Ready"
                                        })
                                        .tone(Tone::Success)
                                        .dot(),
                                    ),
                                ),
                        )
                        .child(div().flex_none().child(action)),
                );
            } else if agent.installed {
                let expanded = self.expanded_setup_agent_id.as_deref() == Some(agent.id.as_str());
                let row_id = SharedString::from(format!(
                    "assistant-row-{}-{}",
                    if in_settings { "s" } else { "e" },
                    agent.id
                ));
                let weak_setup = cx.entity().downgrade();
                let weak_install = cx.entity().downgrade();
                let aid = agent_id.clone();
                let aid_install = agent_id.clone();
                let install_disabled = self.is_addon_install_disabled_for(&agent.id);
                let active_setup = self
                    .addon_setup
                    .as_ref()
                    .filter(|s| s.agent_id == agent.id)
                    .cloned();
                let steps = agent
                    .missing_adapter_steps
                    .as_deref()
                    .map(|s| sanitize_display_text(s, max_text * 2, true))
                    .unwrap_or_else(|| {
                        "This assistant needs an add-on before Zinc can connect.".to_owned()
                    });
                let url = agent
                    .upstream_url
                    .as_deref()
                    .map(|u| sanitize_display_text(u, 256, false));

                let mut card = div()
                    .id(row_id.clone())
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme.radius(Radius::Md))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme.text_size(TextSize::Sm))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.fg)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .child(Badge::new("Needs an add-on").tone(Tone::Warning)),
                            )
                            .child(
                                div()
                                    .text_size(theme.text_size(TextSize::Xs))
                                    .text_color(colors.fg_muted)
                                    .child("Zinc needs a small add-on to talk to it."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Button::new(
                                    SharedString::from(format!("{row_id}-install")),
                                    "Install add-on",
                                )
                                .variant(ButtonVariant::Primary)
                                .size(ControlSize::Sm)
                                .disabled(install_disabled)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_install.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::PrepareAddonInstall {
                                            agent_id: aid_install.clone(),
                                        });
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("{row_id}-setup")),
                                    if expanded {
                                        "Hide steps"
                                    } else {
                                        "Set up by hand"
                                    },
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_setup.update(cx, |this, cx| {
                                        if this.expanded_setup_agent_id.as_deref()
                                            == Some(aid.as_str())
                                        {
                                            this.expanded_setup_agent_id = None;
                                        } else {
                                            this.expanded_setup_agent_id = Some(aid.clone());
                                        }
                                        cx.notify();
                                    });
                                }),
                            ),
                    );
                if let Some(setup) = active_setup {
                    let weak_cancel = cx.entity().downgrade();
                    let weak_confirm = cx.entity().downgrade();
                    let weak_retry = cx.entity().downgrade();
                    let weak_expand_files = cx.entity().downgrade();
                    let aid_confirm = agent.id.clone();
                    let aid_retry = agent.id.clone();
                    let width_f32: f32 = self.sidebar_width.into();
                    let path_chars = if width_f32 < 310. { 26 } else { 36 };
                    let panel = match setup.phase {
                        AddonSetupPhase::Checking => div()
                            .id(SharedString::from(format!("{row_id}-addon-checking")))
                            .p(px(8.))
                            .rounded(theme.radius(Radius::Sm))
                            .bg(colors.sunken)
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        Spinner::new(SharedString::from(format!(
                                            "{row_id}-check-spin"
                                        )))
                                        .size(IconSize::Sm)
                                        .color(colors.accent),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .text_color(colors.fg)
                                            .child("Checking what is needed…"),
                                    ),
                            )
                            .child(
                                div().flex().flex_row().justify_end().child(
                                    Button::new(
                                        SharedString::from(format!("{row_id}-check-cancel")),
                                        "Cancel",
                                    )
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Sm)
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = weak_cancel.update(cx, |this, cx| {
                                                this.emit_event(
                                                    ChatSidebarEvent::CancelAddonInstall,
                                                );
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                            )
                            .into_any_element(),
                        AddonSetupPhase::Consent {
                            items,
                            total_bytes,
                            folder,
                        } => {
                            let show_all = self.addon_list_expanded || items.len() <= 6;
                            let visible = if show_all {
                                items.len()
                            } else {
                                6.min(items.len())
                            };
                            let hidden = items.len().saturating_sub(visible);
                            let shared_host = items
                                .first()
                                .map(|it| sanitize_display_text(&it.host, 64, false))
                                .filter(|h| !h.is_empty())
                                .filter(|h| {
                                    items
                                        .iter()
                                        .all(|it| sanitize_display_text(&it.host, 64, false) == *h)
                                });
                            let mut file_rows = div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .pl(px(6.))
                                .pr(px(8.))
                                .py(px(4.))
                                .rounded(theme.radius(Radius::Sm))
                                .bg(colors.surface)
                                .border_1()
                                .border_color(colors.border);
                            for (fi, item) in items.iter().take(visible).enumerate() {
                                let fname = sanitize_display_text(&item.name, 96, false);
                                let fver = sanitize_display_text(&item.version, 32, false);
                                let fhost = sanitize_display_text(&item.host, 64, false);
                                let fsize = item
                                    .bytes
                                    .map(format_bytes_human)
                                    .unwrap_or_else(|| "size unknown".to_owned());
                                let is_bun = fname == "Bun";
                                file_rows = file_rows.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .when(fi > 0, |el| {
                                            el.pt(px(2.)).border_t_1().border_color(colors.border)
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_baseline()
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(theme.text_size(TextSize::Xs))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.fg)
                                                        .child(fname),
                                                )
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .text_size(theme.text_size(TextSize::Xs))
                                                        .text_color(colors.fg_subtle)
                                                        .child(fver),
                                                )
                                                .child(div().flex_1())
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .text_size(theme.text_size(TextSize::Xs))
                                                        .text_color(colors.fg_muted)
                                                        .child(fsize),
                                                ),
                                        )
                                        .when(shared_host.is_none(), |el| {
                                            el.child(
                                                div()
                                                    .truncate()
                                                    .text_size(theme.text_size(TextSize::Xs))
                                                    .text_color(colors.fg_subtle)
                                                    .child(fhost),
                                            )
                                        })
                                        .when(is_bun, |el| {
                                            el.child(
                                                div()
                                                    .text_size(theme.text_size(TextSize::Xs))
                                                    .text_color(colors.fg_muted)
                                                    .child("runs the add-on; used only by Zinc"),
                                            )
                                        }),
                                );
                            }
                            let more_button = if hidden > 0
                                || (self.addon_list_expanded && items.len() > 6)
                            {
                                let label = if hidden > 0 {
                                    format!("and {hidden} more")
                                } else {
                                    "Show fewer".to_owned()
                                };
                                Some(
                                    div().flex().flex_row().child(
                                        Button::new(
                                            SharedString::from(format!("{row_id}-more-files")),
                                            label,
                                        )
                                        .variant(ButtonVariant::Link)
                                        .size(ControlSize::Sm)
                                        .on_click(
                                            move |_, _, cx| {
                                                let _ = weak_expand_files.update(cx, |this, cx| {
                                                    this.addon_list_expanded =
                                                        !this.addon_list_expanded;
                                                    cx.notify();
                                                });
                                            },
                                        ),
                                    ),
                                )
                            } else {
                                None
                            };
                            let total_str = total_bytes
                                .map(format_bytes_human)
                                .unwrap_or_else(|| "size unknown".to_owned());
                            let full_folder = sanitize_display_text(&folder, 512, false);
                            let short_folder = truncate_middle_path(&full_folder, path_chars);
                            div()
                                .id(SharedString::from(format!("{row_id}-addon-consent")))
                                .p(px(8.))
                                .rounded(theme.radius(Radius::Sm))
                                .bg(colors.sunken)
                                .flex()
                                .flex_col()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.fg)
                                        .child(format!("Install the {name} add-on?")),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(
                                            "Zinc will download these files and keep them in its \
                                             own folder. Each file is checked against the checksum \
                                             its publisher lists. If one does not match, nothing \
                                             is installed.",
                                        ),
                                )
                                .when_some(shared_host, |el, host| {
                                    el.child(
                                        div()
                                            .truncate()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.fg_muted)
                                            .child(format!("From {host}:")),
                                    )
                                })
                                .child(file_rows)
                                .when_some(more_button, |el, btn| el.child(btn))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .text_size(theme.text_size(TextSize::Xs))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.fg)
                                                .child(format!("Total: {total_str}")),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "{row_id}-addon-folder"
                                                )))
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(theme.text_size(TextSize::Xs))
                                                .text_color(colors.fg_subtle)
                                                .tooltip(Tooltip::text(full_folder))
                                                .child(short_folder),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(
                                            "The add-on is separate software with its own licence. \
                                             It runs on this computer with your permissions.",
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .justify_end()
                                        .gap(px(6.))
                                        .child(
                                            Button::new(
                                                SharedString::from(format!(
                                                    "{row_id}-consent-cancel"
                                                )),
                                                "Cancel",
                                            )
                                            .variant(ButtonVariant::Ghost)
                                            .size(ControlSize::Sm)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = weak_cancel.update(cx, |this, cx| {
                                                        this.emit_event(
                                                            ChatSidebarEvent::CancelAddonInstall,
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            // Never take initial keyboard focus here; sole emitter of ConfirmAddonInstall.
                                            Button::new(
                                                SharedString::from(format!(
                                                    "{row_id}-consent-confirm"
                                                )),
                                                "Download and install",
                                            )
                                            .variant(ButtonVariant::Primary)
                                            .size(ControlSize::Sm)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = weak_confirm.update(cx, |this, cx| {
                                                        this.emit_event(
                                                            ChatSidebarEvent::ConfirmAddonInstall {
                                                                agent_id: aid_confirm.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        ),
                                )
                                .into_any_element()
                        }
                        AddonSetupPhase::Downloading {
                            received_bytes,
                            total_bytes,
                        } => {
                            let progress_text =
                                format_download_progress(received_bytes, total_bytes);
                            let bar = match total_bytes {
                                Some(t) if t > 0 => {
                                    let ratio = (received_bytes as f64 / t as f64).clamp(0.0, 1.0);
                                    ProgressBar::new(
                                        SharedString::from(format!("{row_id}-dl-bar")),
                                        ratio as f32,
                                    )
                                }
                                _ => ProgressBar::indeterminate(SharedString::from(format!(
                                    "{row_id}-dl-bar"
                                ))),
                            };
                            div()
                                .id(SharedString::from(format!("{row_id}-addon-downloading")))
                                .p(px(8.))
                                .rounded(theme.radius(Radius::Sm))
                                .bg(colors.sunken)
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(bar)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(theme.text_size(TextSize::Xs))
                                                .text_color(colors.fg_muted)
                                                .child(progress_text),
                                        )
                                        .child(
                                            Button::new(
                                                SharedString::from(format!("{row_id}-dl-cancel")),
                                                "Cancel",
                                            )
                                            .variant(ButtonVariant::Ghost)
                                            .size(ControlSize::Sm)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = weak_cancel.update(cx, |this, cx| {
                                                        this.emit_event(
                                                            ChatSidebarEvent::CancelAddonInstall,
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        ),
                                )
                                .into_any_element()
                        }
                        AddonSetupPhase::Starting => div()
                            .id(SharedString::from(format!("{row_id}-addon-starting")))
                            .p(px(8.))
                            .rounded(theme.radius(Radius::Sm))
                            .bg(colors.sunken)
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        Spinner::new(SharedString::from(format!(
                                            "{row_id}-start-spin"
                                        )))
                                        .size(IconSize::Sm)
                                        .color(colors.accent),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .text_color(colors.fg)
                                            .child("Files checked. Making sure it starts…"),
                                    ),
                            )
                            .child(
                                div().flex().flex_row().justify_end().child(
                                    Button::new(
                                        SharedString::from(format!("{row_id}-start-cancel")),
                                        "Cancel",
                                    )
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Sm)
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = weak_cancel.update(cx, |this, cx| {
                                                this.emit_event(
                                                    ChatSidebarEvent::CancelAddonInstall,
                                                );
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                            )
                            .into_any_element(),
                        AddonSetupPhase::Failed { message } => {
                            let clean_msg = sanitize_display_text(&message, max_text, true);
                            div()
                                .id(SharedString::from(format!("{row_id}-addon-failed")))
                                .p(px(8.))
                                .rounded(theme.radius(Radius::Sm))
                                .bg(colors.sunken)
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.danger)
                                        .child(clean_msg),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .justify_end()
                                        .gap(px(6.))
                                        .child(
                                            Button::new(
                                                SharedString::from(format!("{row_id}-fail-close")),
                                                "Close",
                                            )
                                            .variant(ButtonVariant::Ghost)
                                            .size(ControlSize::Sm)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = weak_cancel.update(cx, |this, cx| {
                                                        this.emit_event(
                                                            ChatSidebarEvent::CancelAddonInstall,
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            Button::new(
                                                SharedString::from(format!("{row_id}-fail-retry")),
                                                "Try again",
                                            )
                                            .variant(ButtonVariant::Primary)
                                            .size(ControlSize::Sm)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = weak_retry.update(cx, |this, cx| {
                                                        this.emit_event(
                                                            ChatSidebarEvent::PrepareAddonInstall {
                                                                agent_id: aid_retry.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        ),
                                )
                                .into_any_element()
                        }
                    };
                    card = card.child(panel);
                }
                if expanded {
                    card = card.child(
                        div()
                            .p(px(8.))
                            .rounded(theme.radius(Radius::Sm))
                            .bg(colors.warning_subtle)
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::new(IconName::Shield)
                                            .size(IconSize::Xs)
                                            .color(colors.warning),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.warning)
                                            .child("Set up instructions"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(theme.text_size(TextSize::Xs))
                                    .text_color(colors.fg)
                                    .child(steps),
                            )
                            .when_some(url, |el, u| {
                                el.child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(u),
                                )
                            }),
                    );
                }
                list = list.child(card);
            } else {
                list = list.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(theme.radius(Radius::Md))
                        .bg(colors.sunken)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme.text_size(TextSize::Sm))
                                .text_color(colors.fg_subtle)
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_subtle)
                                .child("Not installed"),
                        ),
                );
            }
        }

        // Last row: custom command trigger + inline form.
        let weak_toggle_custom = cx.entity().downgrade();
        let form_key = if in_settings { "s" } else { "e" };
        list = list.child(
            Button::new(
                SharedString::from(format!("assistant-add-custom-{form_key}")),
                "Add another assistant…",
            )
            .variant(ButtonVariant::Ghost)
            .size(ControlSize::Sm)
            .icon(IconName::Plus)
            .on_click(move |_, _, cx| {
                let _ = weak_toggle_custom.update(cx, |this, cx| {
                    this.custom_form_open = !this.custom_form_open;
                    cx.notify();
                });
            }),
        );

        if self.custom_form_open {
            let weak_cancel = cx.entity().downgrade();
            let weak_save = cx.entity().downgrade();
            list = list.child(
                div()
                    .id(SharedString::from(format!(
                        "assistant-custom-form-{form_key}"
                    )))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(theme.radius(Radius::Md))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    .child(Input::new(&self.custom_name_input).size(ControlSize::Sm))
                    .child(Input::new(&self.custom_exe_input).size(ControlSize::Sm))
                    .child(Input::new(&self.custom_args_input).size(ControlSize::Sm))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(6.))
                            .child(
                                Button::new(
                                    SharedString::from(format!("custom-cancel-{form_key}")),
                                    "Cancel",
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_cancel.update(cx, |this, cx| {
                                        this.custom_form_open = false;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("custom-save-{form_key}")),
                                    "Add",
                                )
                                .variant(ButtonVariant::Primary)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_save.update(cx, |this, cx| {
                                        let name = this
                                            .custom_name_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_owned();
                                        let exe =
                                            this.custom_exe_input.read(cx).text().trim().to_owned();
                                        let args_raw = this
                                            .custom_args_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_owned();
                                        if name.is_empty() || exe.is_empty() {
                                            return;
                                        }
                                        let args = args_raw
                                            .split_whitespace()
                                            .map(str::to_owned)
                                            .collect();
                                        this.custom_form_open = false;
                                        this.emit_event(ChatSidebarEvent::SetCustomAgent {
                                            name,
                                            executable: exe,
                                            args,
                                            env: BTreeMap::new(),
                                        });
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            );
        }

        list
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let (dot_color, status_tip): (_, SharedString) = match &self.connection {
            AgentConnectionState::Disconnected => {
                (colors.fg_subtle.opacity(0.6), "Disconnected".into())
            }
            AgentConnectionState::Connecting => (colors.accent, "Connecting…".into()),
            AgentConnectionState::Connected { agent_name, .. } => {
                let name = sanitize_display_text(agent_name, 48, false);
                (colors.success, format!("Connected to {name}").into())
            }
            AgentConnectionState::Error { message } => {
                let msg = sanitize_display_text(message, 120, false);
                (colors.danger, format!("Error: {msg}").into())
            }
        };
        let weak_new = cx.entity().downgrade();
        let weak_settings = cx.entity().downgrade();
        let weak_close = cx.entity().downgrade();

        div()
            .id("sidebar-header")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .h(px(38.))
            .px(px(10.))
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Sm))
                            .text_color(colors.fg)
                            .child("AI Chat"),
                    )
                    .child(
                        div()
                            .id("sidebar-status-dot")
                            .size(px(8.))
                            .rounded_full()
                            .bg(dot_color)
                            .tooltip(Tooltip::text(status_tip)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        IconButton::new("sidebar-new-chat", IconName::Plus)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip("New chat")
                            .disabled(!self.controller_attached || !self.ai_chat_enabled)
                            .on_click(move |_, _, cx| {
                                let _ = weak_new.update(cx, |this, cx| {
                                    this.settings_open = false;
                                    this.scope_menu_open = false;
                                    this.proposals_open = false;
                                    this.emit_event(ChatSidebarEvent::NewChat);
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        IconButton::new("sidebar-settings-toggle", IconName::Settings)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip("Settings")
                            .on_click(move |_, _, cx| {
                                let _ = weak_settings.update(cx, |this, cx| {
                                    let next = !this.settings_open;
                                    this.set_settings_open(next, cx);
                                });
                            }),
                    )
                    .child(
                        IconButton::new("sidebar-close", IconName::X)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip("Close")
                            .on_click(move |_, _, cx| {
                                let _ = weak_close.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::CloseSidebar);
                                    cx.notify();
                                });
                            }),
                    ),
            )
    }

    fn render_privacy_notice(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.ai_chat_enabled {
            return div().into_any_element();
        }
        let blocking = self.is_trust_gate_blocking();
        if !self.trust_warning.required || (!blocking && !self.show_privacy_notice) {
            return div().into_any_element();
        }
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let notice = sanitize_display_text(&self.trust_warning.notice, max_text * 2, true);
        let can_ack = self.selected_agent_id.is_some();
        let weak_ack = cx.entity().downgrade();
        let weak_dismiss = cx.entity().downgrade();

        let action = if blocking {
            Button::new("sidebar-trust-ack", "Continue")
                .variant(ButtonVariant::Primary)
                .size(ControlSize::Sm)
                .disabled(!can_ack)
                .on_click(move |_, _, cx| {
                    let _ = weak_ack.update(cx, |this, cx| {
                        if let Some(agent_id) = this.selected_agent_id.clone() {
                            this.show_privacy_notice = false;
                            this.emit_event(ChatSidebarEvent::AcknowledgeTrustWarning { agent_id });
                            cx.notify();
                        }
                    });
                })
        } else {
            Button::new("sidebar-trust-dismiss", "Close")
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Sm)
                .on_click(move |_, _, cx| {
                    let _ = weak_dismiss.update(cx, |this, cx| {
                        this.show_privacy_notice = false;
                        cx.notify();
                    });
                })
        };

        div()
            .id("sidebar-trust-warning")
            .flex_none()
            .px(px(8.))
            .pb(px(6.))
            .child(
                Alert::new(
                    "sidebar-trust-alert",
                    Severity::Warning,
                    "Privacy and permissions",
                )
                .body(notice)
                .action(action),
            )
            .into_any_element()
    }

    fn render_pending_permissions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_permissions.is_empty() {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let mut box_el = div()
            .id("sidebar-permissions-section")
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(8.))
            .pb(px(6.));

        let agent_name = match &self.connection {
            AgentConnectionState::Connected { agent_name, .. } => {
                sanitize_display_text(agent_name, 48, false)
            }
            _ => self
                .selected_agent()
                .map(|a| sanitize_display_text(&a.display_name, 48, false))
                .unwrap_or_else(|| "The assistant".to_owned()),
        };

        for req in &self.pending_permissions {
            let raw_title = sanitize_display_text(&req.title, max_text.min(180), false);
            let display_tool = raw_title
                .strip_prefix("MCP Tool ")
                .or_else(|| raw_title.strip_prefix("mcp tool "))
                .unwrap_or(&raw_title)
                .trim();
            let req_id = req.request_id;
            let allow_ok = req.allow_once_available;
            let weak_deny = cx.entity().downgrade();
            let weak_allow = cx.entity().downgrade();
            // Never offer "Always allow": only "Deny" and "Allow once".
            box_el = box_el.child(
                div()
                    .id(SharedString::from(format!("permission-card-{req_id}")))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(theme.radius(Radius::Lg))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Icon::new(IconName::Shield)
                                    .size(IconSize::Sm)
                                    .color(colors.warning),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(theme.text_size(TextSize::Xs))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.fg)
                                    .child(format!(
                                        "{agent_name} wants to use a tool: {display_tool}"
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(6.))
                            .child(
                                Button::new(
                                    SharedString::from(format!("perm-deny-{req_id}")),
                                    "Deny",
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_deny.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::RespondPermission {
                                            request_id: req_id,
                                            allow_once: false,
                                        });
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("perm-allow-{req_id}")),
                                    "Allow once",
                                )
                                .variant(ButtonVariant::Primary)
                                .size(ControlSize::Sm)
                                .disabled(!allow_ok)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_allow.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::RespondPermission {
                                            request_id: req_id,
                                            allow_once: true,
                                        });
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            );
        }
        box_el.into_any_element()
    }

    fn render_pending_edits_chip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = self.waiting_proposal_count();
        if waiting == 0 {
            return div().into_any_element();
        }
        let label = if waiting == 1 {
            "1 edit to review".to_owned()
        } else {
            format!("{waiting} edits to review")
        };
        let weak = cx.entity().downgrade();
        div()
            .id("sidebar-edits-chip-row")
            .flex_none()
            .px(px(8.))
            .pb(px(4.))
            .flex()
            .flex_row()
            .child(
                Button::new("sidebar-edits-chip", label)
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Sm)
                    .icon(IconName::Pencil)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let next = !this.proposals_open;
                            this.set_proposals_open(next, cx);
                        });
                    }),
            )
            .into_any_element()
    }

    fn render_proposals_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let max_rationale = self.sidebar_limits.max_rationale_bytes;
        let weak_back = cx.entity().downgrade();

        let top_bar = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(36.))
            .px(px(8.))
            .border_b_1()
            .border_color(colors.border)
            .child(
                Button::new("sidebar-proposals-back", "Back")
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .icon(IconName::ArrowLeft)
                    .on_click(move |_, _, cx| {
                        let _ = weak_back.update(cx, |this, cx| {
                            this.proposals_open = false;
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child("Proposed edits"),
            );

        let mut list = div()
            .id("sidebar-proposals-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.));

        for prop in &self.proposals {
            let preview_lines: Vec<String> = match &prop.action {
                ProposalActionView::UpdateItem { fields } => fields
                    .iter()
                    .take(6)
                    .map(|(k, v)| {
                        format!(
                            "{}: {}",
                            sanitize_display_text(k, 64, false),
                            sanitize_display_text(v, max_text.min(140), false)
                        )
                    })
                    .collect(),
                ProposalActionView::AddTags { tags } => vec![format!(
                    "+ Tags: {}",
                    tags.iter()
                        .take(8)
                        .map(|t| sanitize_display_text(t, 48, false))
                        .collect::<Vec<_>>()
                        .join(", ")
                )],
                ProposalActionView::RemoveTags { tags } => vec![format!(
                    "- Tags: {}",
                    tags.iter()
                        .take(8)
                        .map(|t| sanitize_display_text(t, 48, false))
                        .collect::<Vec<_>>()
                        .join(", ")
                )],
                ProposalActionView::CreateAnnotation {
                    page,
                    annotation_type,
                    text,
                    comment,
                    ..
                } => {
                    let mut lines = vec![format!(
                        "{} on p.{page}",
                        sanitize_display_text(annotation_type, 32, false)
                    )];
                    if let Some(t) = text.as_deref() {
                        lines.push(format!("\"{}\"", sanitize_display_text(t, 120, false)));
                    }
                    if let Some(c) = comment.as_deref() {
                        lines.push(format!("Note: {}", sanitize_display_text(c, 120, false)));
                    }
                    lines
                }
                ProposalActionView::AddNote { body } => {
                    vec![sanitize_display_text(body, 180, true)]
                }
            };

            let status_detail: Option<(String, bool)> = match &prop.status {
                ProposalReviewStatus::Rejected { reason, .. }
                | ProposalReviewStatus::Revoked { reason, .. }
                | ProposalReviewStatus::CommitFailed { reason } => Some((
                    sanitize_display_text(reason, max_text.min(160), false),
                    true,
                )),
                ProposalReviewStatus::Stale { .. } => Some((
                    "This paper changed since the edit was suggested.".to_owned(),
                    false,
                )),
                _ => None,
            };

            let status_tone = match &prop.status {
                ProposalReviewStatus::Pending | ProposalReviewStatus::Approved { .. } => {
                    Tone::Warning
                }
                ProposalReviewStatus::Committing => Tone::Info,
                ProposalReviewStatus::Committed { .. } => Tone::Success,
                ProposalReviewStatus::Rejected { .. } | ProposalReviewStatus::Revoked { .. } => {
                    Tone::Neutral
                }
                ProposalReviewStatus::Stale { .. } => Tone::Warning,
                ProposalReviewStatus::CommitFailed { .. } => Tone::Danger,
            };

            let paper_title = prop
                .target_title
                .as_deref()
                .map(|t| sanitize_display_text(t, 96, false))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "Untitled paper".to_owned());

            let mut card = div()
                .id(SharedString::from(format!(
                    "proposal-card-{}",
                    prop.proposal_id
                )))
                .flex()
                .flex_col()
                .gap(px(5.))
                .p(px(10.))
                .rounded(theme.radius(Radius::Md))
                .border_1()
                .border_color(colors.border)
                .bg(colors.surface)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.fg)
                                        .child(paper_title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(prop.action.kind_label()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .child(Badge::new(prop.status.label()).tone(status_tone)),
                        ),
                );

            for line in preview_lines {
                card = card.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg)
                        .child(line),
                );
            }
            if let Some(rationale) = prop.rationale.as_deref() {
                card = card.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(format!(
                            "Why: {}",
                            sanitize_display_text(rationale, max_rationale.min(200), false)
                        )),
                );
            }
            if let Some((detail, is_danger)) = status_detail {
                card = card.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(if is_danger {
                            colors.danger
                        } else {
                            colors.warning
                        })
                        .child(detail),
                );
            }

            if prop.can_approve() || prop.can_reject() || prop.is_stale() {
                let mut actions = div().flex().flex_row().justify_end().gap(px(6.)).pt(px(2.));
                if prop.is_stale() {
                    let prompt_title = paper_title.clone();
                    let weak = cx.entity().downgrade();
                    actions = actions.child(
                        Button::new(
                            SharedString::from(format!("proposal-review-again-{}", prop.proposal_id)),
                            "Review again",
                        )
                        .variant(ButtonVariant::Secondary)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.proposals_open = false;
                                this.fill_composer(
                                    format!(
                                        "Please re-check \"{prompt_title}\" and suggest that edit again."
                                    ),
                                    cx,
                                );
                            });
                        }),
                    );
                }
                if prop.can_reject() {
                    let id = prop.proposal_id.clone();
                    let weak = cx.entity().downgrade();
                    actions = actions.child(
                        Button::new(
                            SharedString::from(format!("proposal-reject-{}", prop.proposal_id)),
                            "Reject",
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let _ = this.request_reject_proposal(&id, "Rejected by user");
                                cx.notify();
                            });
                        }),
                    );
                }
                if prop.can_approve() {
                    let id = prop.proposal_id.clone();
                    let weak = cx.entity().downgrade();
                    actions = actions.child(
                        Button::new(
                            SharedString::from(format!("proposal-approve-{}", prop.proposal_id)),
                            "Approve",
                        )
                        .variant(ButtonVariant::Primary)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let _ = this.request_approve_proposal(&id);
                                cx.notify();
                            });
                        }),
                    );
                }
                card = card.child(actions);
            }
            list = list.child(card);
        }

        div()
            .id("sidebar-proposals-overlay")
            .absolute()
            .inset_0()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(top_bar)
            .child(list)
    }

    fn render_settings_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let assistants_rows = self.render_assistant_rows(
            div()
                .id("settings-assistants-list")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.)),
            cx,
            true,
        );
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let weak_back = cx.entity().downgrade();
        let weak_enable = cx.entity().downgrade();
        let weak_posture = cx.entity().downgrade();
        let weak_refresh = cx.entity().downgrade();
        let weak_disc = cx.entity().downgrade();
        let weak_privacy = cx.entity().downgrade();
        let weak_revoke = cx.entity().downgrade();
        let weak_clear_custom = cx.entity().downgrade();

        let sign_in_alert: Option<SharedString> = match self
            .selected_agent()
            .map(|a| &a.auth_status)
        {
            Some(AgentAuthStatus::SignInRequired { hint }) => {
                Some(sanitize_display_text(hint, max_text, false).into())
            }
            Some(AgentAuthStatus::Unavailable { reason }) => {
                Some(sanitize_display_text(reason, max_text, false).into())
            }
            Some(AgentAuthStatus::SignedIn { .. }) | Some(AgentAuthStatus::Unknown) | None => None,
        };

        let missing_guidance = self.selected_agent().and_then(|a| {
            let steps = a.missing_adapter_steps.as_ref()?;
            Some((
                sanitize_display_text(steps, max_text * 2, true),
                a.upstream_url
                    .as_deref()
                    .map(|u| sanitize_display_text(u, 256, false)),
            ))
        });

        let current_mode_text = self
            .current_mode
            .as_deref()
            .map(|m| sanitize_display_text(m, 64, false));
        let custom_summary = self
            .custom_agent_summary
            .as_deref()
            .map(|s| sanitize_display_text(s, 180, false));
        let extra_config_opts: Vec<DynamicConfigOptionView> = self
            .config_options
            .iter()
            .filter(|o| o.category.as_deref() != Some("model"))
            .cloned()
            .collect();

        let is_connecting = matches!(self.connection, AgentConnectionState::Connecting);
        let acked = !self.is_trust_gate_blocking();

        let top_bar = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(36.))
            .px(px(8.))
            .border_b_1()
            .border_color(colors.border)
            .child(
                Button::new("sidebar-settings-back", "Back")
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .icon(IconName::ArrowLeft)
                    .on_click(move |_, _, cx| {
                        let _ = weak_back.update(cx, |this, cx| {
                            this.set_settings_open(false, cx);
                        });
                    }),
            )
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child("Chat settings"),
            );

        let mut body = div()
            .id("sidebar-settings-body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child("Enable AI Chat"),
                    )
                    .child(
                        Switch::new("sidebar-enable-ai-chat", self.ai_chat_enabled)
                            .name("Enable AI Chat")
                            .disabled(!self.controller_attached)
                            .on_change(move |checked, _, cx| {
                                let _ = weak_enable.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::SetEnabled {
                                        enabled: checked,
                                    });
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg_muted)
                            .child("Assistants"),
                    )
                    .child(assistants_rows),
            )
            .when_some(missing_guidance, |el, (steps, url)| {
                el.child(
                    Alert::new(
                        "sidebar-missing-adapter",
                        Severity::Warning,
                        "Adapter needed",
                    )
                    .body(match url {
                        Some(u) => format!("{steps}\nMore info: {u}"),
                        None => steps,
                    }),
                )
            })
            .when_some(sign_in_alert, |el, msg| {
                el.child(Alert::new("sidebar-signin-note", Severity::Info, msg))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child("Allow suggested edits"),
                    )
                    .child(
                        Switch::new(
                            "sidebar-posture-toggle",
                            self.permission_posture.allows_proposals(),
                        )
                        .name("Allow suggested edits")
                        .disabled(!self.controller_attached)
                        .on_change(move |checked, _, cx| {
                            let _ = weak_posture.update(cx, |this, cx| {
                                let posture = if checked {
                                    PermissionPosture::ReadAndProposals
                                } else {
                                    PermissionPosture::ReadOnly
                                };
                                this.emit_event(ChatSidebarEvent::SetPermissionPosture { posture });
                                cx.notify();
                            });
                        }),
                    ),
            );

        if let Some(mode) = current_mode_text {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg_muted)
                            .child("Mode"),
                    )
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child(mode),
                    ),
            );
        }

        if !extra_config_opts.is_empty() {
            let mut opts_box = div().flex().flex_col().gap(px(8.));
            for opt in extra_config_opts {
                let opt_name = sanitize_display_text(&opt.name, 64, false);
                let opt_id = opt.id.clone();
                match opt.kind {
                    DynamicConfigKindView::Boolean { current_value } => {
                        let weak_opt = cx.entity().downgrade();
                        opts_box = opts_box.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(opt_name),
                                )
                                .child(
                                    Switch::new(
                                        SharedString::from(format!("cfg-bool-{opt_id}")),
                                        current_value,
                                    )
                                    .on_change(
                                        move |next, _, cx| {
                                            let _ = weak_opt.update(cx, |this, cx| {
                                                this.emit_event(
                                                    ChatSidebarEvent::SetConfigOptionBool {
                                                        config_id: opt_id.clone(),
                                                        value: next,
                                                    },
                                                );
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                        );
                    }
                    DynamicConfigKindView::Select {
                        current_value,
                        choices,
                    } => {
                        let current_label = choices
                            .iter()
                            .find(|c| c.value == current_value)
                            .map(|c| sanitize_display_text(&c.label, 48, false))
                            .unwrap_or_else(|| sanitize_display_text(&current_value, 48, false));
                        opts_box = opts_box.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(opt_name),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg)
                                        .child(current_label),
                                ),
                        );
                    }
                }
            }
            body = body.child(opts_box);
        }

        if let Some(summary) = custom_summary {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg_muted)
                            .child(format!("Custom: {summary}")),
                    )
                    .child(
                        Button::new("sidebar-clear-custom-agent", "Remove")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = weak_clear_custom.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::ClearCustomAgent);
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }

        body = body.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    Button::new("sidebar-show-privacy", "Privacy notice")
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_privacy.update(cx, |this, cx| {
                                this.show_privacy_notice = true;
                                this.settings_open = false;
                                cx.notify();
                            });
                        }),
                )
                .when(acked, |row| {
                    row.child(
                        Button::new("sidebar-trust-revoke", "Reset notice")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = weak_revoke.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::RevokeTrustWarning);
                                    cx.notify();
                                });
                            }),
                    )
                }),
        );

        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    Button::new("sidebar-agents-refresh", "Refresh assistants")
                        .variant(ButtonVariant::Secondary)
                        .size(ControlSize::Sm)
                        .icon(IconName::RefreshCw)
                        .disabled(!self.controller_attached)
                        .on_click(move |_, _, cx| {
                            let _ = weak_refresh.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::RefreshAgents);
                                cx.notify();
                            });
                        }),
                )
                .when(is_connecting, |row| {
                    row.child(
                        Button::new("sidebar-agent-disconnect", "Disconnect")
                            .variant(ButtonVariant::Danger)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = weak_disc.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::DisconnectAgent);
                                    cx.notify();
                                });
                            }),
                    )
                }),
        );

        div()
            .id("sidebar-settings-overlay")
            .absolute()
            .inset_0()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(top_bar)
            .child(body)
    }

    fn render_scope_menu_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let scope_mode = self.scope_mode;
        let include = self.context.include_in_prompt;

        let trusted_sources: Vec<(ChatSourceSpec, crate::contract::SafeCitationTarget)> = self
            .sources
            .iter()
            .filter_map(|s| {
                validate_trusted_source(s, &self.trusted_citations).map(|t| (s.clone(), t))
            })
            .collect();
        let displayed_count = trusted_sources.len();
        let total_count = self
            .sources_total_count
            .max(self.scope_item_count)
            .max(displayed_count);

        let mut scope_buttons = div().flex().flex_row().flex_wrap().gap(px(4.));
        for &mode in ChatScopeMode::ALL {
            let active = mode == scope_mode;
            let weak = cx.entity().downgrade();
            scope_buttons = scope_buttons.child(
                Button::new(
                    SharedString::from(format!("sidebar-scope-{}", mode.label())),
                    mode.label(),
                )
                .variant(if active {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Ghost
                })
                .size(ControlSize::Sm)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.emit_event(ChatSidebarEvent::SetScopeMode { mode });
                        cx.notify();
                    });
                }),
            );
        }

        let mut sources_list = div()
            .id("sidebar-sources-list")
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_h(px(150.))
            .overflow_y_scroll();
        for (ix, (src, target)) in trusted_sources.into_iter().enumerate() {
            let label = {
                let title = sanitize_display_text(&src.title, max_text.min(64), false);
                match &target.locator {
                    Some(loc) => format!("{title} ({loc})"),
                    None => title,
                }
            };
            let target_click = target.clone();
            let weak = cx.entity().downgrade();
            sources_list = sources_list.child(
                Button::new(
                    SharedString::from(format!("sidebar-source-{}-{}", target.item_key, ix)),
                    label,
                )
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Sm)
                .icon(IconName::FileText)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.trusted_citations.allows(&target_click) {
                            this.scope_menu_open = false;
                            this.emit_event(ChatSidebarEvent::OpenCitation {
                                target: target_click.clone(),
                            });
                            cx.notify();
                        } else {
                            this.rejected_clicks.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                }),
            );
        }

        let weak_close = cx.entity().downgrade();
        let weak_inc = cx.entity().downgrade();
        let weak_clear = cx.entity().downgrade();

        div()
            .id("sidebar-scope-menu")
            .absolute()
            .left(px(8.))
            .right(px(8.))
            .bottom(px(108.))
            .max_h(px(320.))
            .p(px(10.))
            .rounded(theme.radius(Radius::Lg))
            .bg(colors.overlay)
            .border_1()
            .border_color(colors.border)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child("Papers to read"),
                    )
                    .child(
                        IconButton::new("sidebar-scope-menu-close", IconName::X)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip("Close")
                            .on_click(move |_, _, cx| {
                                let _ = weak_close.update(cx, |this, cx| {
                                    this.scope_menu_open = false;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(scope_buttons)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg_muted)
                            .child("Send titles"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Switch::new("sidebar-include-context", include)
                                    .name("Send paper titles and scope to assistant")
                                    .on_change(move |checked, _, cx| {
                                        let _ = weak_inc.update(cx, |this, cx| {
                                            this.emit_event(
                                                ChatSidebarEvent::SetIncludeSelectionContext {
                                                    include: checked,
                                                },
                                            );
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("sidebar-clear-context", "Clear")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Sm)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_clear.update(cx, |this, cx| {
                                            this.scope_menu_open = false;
                                            this.emit_event(ChatSidebarEvent::ClearSelectionScope);
                                            cx.notify();
                                        });
                                    }),
                            ),
                    ),
            )
            .when(displayed_count > 0, |el| {
                el.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_subtle)
                        .child(if total_count > displayed_count {
                            format!(
                                "Showing {displayed_count} of {}",
                                papers_phrase(total_count)
                            )
                        } else {
                            papers_phrase(displayed_count)
                        }),
                )
                .child(sources_list)
            })
    }

    fn render_tool_calls(row: &SidebarMessageRow) -> Option<impl IntoElement> {
        if row.tool_calls.is_empty() {
            return None;
        }
        let step_state = |tc: &ToolCallView| {
            if tc.failed {
                StepState::Failed
            } else if tc.done {
                StepState::Done
            } else {
                StepState::Working
            }
        };
        if row.tool_calls.len() == 1 {
            let tc = &row.tool_calls[0];
            let mut card = ToolCallCard::new(
                SharedString::from(format!("tc-{}-{}", row.id, tc.id)),
                tc.label.clone(),
                step_state(tc),
            );
            if let Some(s) = &tc.summary {
                card = card.summary(s.clone());
            }
            return Some(card.into_any_element());
        }
        let count = row.tool_calls.len();
        let mut group = ToolCallGroup::new(
            SharedString::from(format!("tcg-{}", row.id)),
            format!("Used {count} tools"),
        );
        for tc in &row.tool_calls {
            let mut card = ToolCallCard::new(
                SharedString::from(format!("tc-{}-{}", row.id, tc.id)),
                tc.label.clone(),
                step_state(tc),
            );
            if let Some(s) = &tc.summary {
                card = card.summary(s.clone());
            }
            group = group.child(card);
        }
        Some(group.into_any_element())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_row(
        row: &SidebarMessageRow,
        rev: u64,
        trusted: Arc<TrustedCitations>,
        citation_previews: Arc<BTreeMap<String, CitationPreview>>,
        next_seq: Arc<AtomicU64>,
        event_sink: Option<SidebarEventSink>,
        queued_events: Arc<Mutex<Vec<ChatControllerEnvelope>>>,
        blocked_images: BlockedImageLog,
        rejected_clicks: Arc<AtomicUsize>,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let is_assistant = matches!(row.role, ChatRole::Assistant);
        let ast = if is_assistant {
            Some(parse_safe_markdown_ast(
                &row.markdown,
                &trusted,
                &blocked_images,
            ))
        } else {
            None
        };
        let has_cite_links = ast.as_deref().is_some_and(ast_has_citations);
        let sanitized = if has_cite_links {
            String::new()
        } else {
            let trimmed = if is_assistant {
                trim_incomplete_streaming_cite(&row.markdown)
            } else {
                row.markdown.clone()
            };
            sanitize_untrusted_markdown(&trimmed, &trusted, &blocked_images)
        };

        let body = if matches!(row.status, ChatStreamStatus::Streaming)
            && ((has_cite_links && ast.as_ref().is_none_or(Vec::is_empty))
                || (!has_cite_links && sanitized.is_empty()))
        {
            StreamingCursor::new(SharedString::from(format!("cur-{}", row.id))).into_any_element()
        } else if has_cite_links && let Some(blocks) = ast.as_ref() {
            let mut rctx = RichRenderCtx {
                id_prefix: row.id.as_ref(),
                rev,
                trusted: &trusted,
                citation_previews: &citation_previews,
                next_seq: &next_seq,
                event_sink: &event_sink,
                queued_events: &queued_events,
                counter: 0,
            };
            render_safe_markdown_ast(blocks, &mut rctx, cx)
        } else {
            let trusted_for_click = trusted.clone();
            let next_seq_c = next_seq.clone();
            let sink_c = event_sink.clone();
            let queue_c = queued_events.clone();
            MarkdownRenderer::new(SharedString::from(format!("md-{}", row.id)), sanitized)
                .text_size(TextSize::Sm)
                .code(|id, lang, code| {
                    let block = CodeBlock::new(id, code);
                    match lang {
                        Some(l) => block.language(l),
                        None => block,
                    }
                    .into_any_element()
                })
                .on_link(move |url, _window, _cx| {
                    // Defense in depth: never invoke `cx.open_url`.
                    if let Some(target) = parse_trusted_citation_uri(url, &trusted_for_click) {
                        let seq = next_seq_c.fetch_add(1, Ordering::Relaxed);
                        let env = ChatControllerEnvelope {
                            seq,
                            rev,
                            event: ChatSidebarEvent::OpenCitation { target },
                        };
                        if let Some(sink) = &sink_c {
                            sink(env.clone());
                        }
                        let mut guard = queue_c.lock().unwrap_or_else(|p| p.into_inner());
                        guard.push(env);
                    } else {
                        rejected_clicks.fetch_add(1, Ordering::SeqCst);
                    }
                })
                .into_any_element()
        };

        let tool_el = Self::render_tool_calls(row);

        let content = match row.role {
            ChatRole::User => {
                if row.quotes.is_empty() {
                    MessageBubble::new(Role::User)
                        .child(body)
                        .into_any_element()
                } else {
                    let theme = cx.theme();
                    let colors = theme.colors.clone();
                    let mut quote_blocks = div().flex().flex_col().gap(px(4.)).mb(px(4.));
                    for (q_ix, q) in row.quotes.iter().enumerate() {
                        let label = sanitize_display_text(&q.short_label, 48, false);
                        let snippet = sanitize_display_text(&q.text, 160, false);
                        let target_click = q.to_safe_target();
                        let next_seq_c = next_seq.clone();
                        let sink_c = event_sink.clone();
                        let queue_c = queued_events.clone();
                        quote_blocks = quote_blocks.child(
                            div()
                                .id(SharedString::from(format!("msg-quote-{}-{q_ix}", row.id)))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .pl(px(8.))
                                .pr(px(6.))
                                .py(px(4.))
                                .rounded(theme.radius(Radius::Sm))
                                .border_l_2()
                                .border_color(colors.accent)
                                .bg(colors.surface.opacity(0.65))
                                .when_some(target_click, |el, target| {
                                    el.cursor_pointer().hover(|s| s.bg(colors.hover)).on_click(
                                        move |_, _, _| {
                                            let seq = next_seq_c.fetch_add(1, Ordering::Relaxed);
                                            let env = ChatControllerEnvelope {
                                                seq,
                                                rev,
                                                event: ChatSidebarEvent::OpenCitation {
                                                    target: target.clone(),
                                                },
                                            };
                                            if let Some(sink) = &sink_c {
                                                sink(env.clone());
                                            }
                                            let mut guard =
                                                queue_c.lock().unwrap_or_else(|p| p.into_inner());
                                            guard.push(env);
                                        },
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.accent)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(snippet),
                                ),
                        );
                    }
                    MessageBubble::new(Role::User)
                        .child(div().flex().flex_col().child(quote_blocks).child(body))
                        .into_any_element()
                }
            }
            // Assistant answers are plain text at full width without a bubble.
            ChatRole::Assistant => div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .when_some(tool_el, |el, tools| el.child(tools))
                .child(body)
                .into_any_element(),
        };

        match &row.status {
            ChatStreamStatus::Error { message } => div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(content)
                .child(Alert::new(
                    SharedString::from(format!("err-{}", row.id)),
                    Severity::Danger,
                    sanitize_display_text(message, 160, false),
                ))
                .into_any_element(),
            _ => content,
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        if !self.controller_attached {
            return div()
                .id("sidebar-empty-unattached")
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p(px(16.))
                .gap(px(6.))
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Sm))
                        .text_color(colors.fg)
                        .child("AI Chat is unavailable"),
                )
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child("Turn on AI Chat in Settings > Integrations."),
                )
                .into_any_element();
        }
        if !self.ai_chat_enabled {
            let weak_on = cx.entity().downgrade();
            return div()
                .id("sidebar-empty-disabled")
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p(px(16.))
                .gap(px(10.))
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.fg)
                        .child("AI Chat is turned off"),
                )
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child("When off, Zinc starts nothing and sends nothing."),
                )
                .child(
                    Button::new("sidebar-turn-on", "Turn on AI Chat")
                        .variant(ButtonVariant::Primary)
                        .size(ControlSize::Md)
                        .disabled(!self.controller_attached)
                        .on_click(move |_, _, cx| {
                            let _ = weak_on.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::SetEnabled { enabled: true });
                                cx.notify();
                            });
                        }),
                )
                .into_any_element();
        }

        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        if !is_connected && self.messages.is_empty() {
            let heading = if matches!(self.connection, AgentConnectionState::Connecting) {
                "Connecting…"
            } else {
                "Choose an assistant"
            };
            let list = div()
                .id("sidebar-empty-choose-assistant")
                .flex_1()
                .min_h(px(0.))
                .track_scroll(&self.choose_scroll)
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .p(px(14.))
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .pb(px(4.))
                        .child(
                            div()
                                .text_size(theme.text_size(TextSize::Md))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.fg)
                                .child(heading),
                        )
                        .child(
                            div()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(
                                    "Pick an installed assistant to connect and load its models.",
                                ),
                        ),
                );
            return self
                .render_assistant_rows(list, cx, false)
                .into_any_element();
        }

        let heading = "Ask about your papers";

        let suggestions = self.suggestion_prompts();
        let mut rows = div().w_full().flex().flex_col().gap(px(6.));
        for (ix, prompt) in suggestions.into_iter().enumerate() {
            let weak = cx.entity().downgrade();
            let text = prompt.to_owned();
            rows = rows.child(
                Button::new(SharedString::from(format!("sidebar-suggest-{ix}")), prompt)
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Sm)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.fill_composer(text.clone(), cx);
                        });
                    }),
            );
        }

        div()
            .id("sidebar-empty-transcript")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .justify_center()
            .px(px(14.))
            .gap(px(12.))
            .child(
                div()
                    .text_size(theme.text_size(TextSize::Md))
                    .text_color(colors.fg)
                    .child(heading),
            )
            .child(rows)
            .into_any_element()
    }

    fn render_transcript_area(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content =
            if !self.controller_attached || !self.ai_chat_enabled || self.messages.is_empty() {
                self.render_empty_state(cx).into_any_element()
            } else {
                let view = cx.entity().clone();
                let count = self.messages.len();
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .px(px(10.))
                    .py(px(6.))
                    .child(MessageList::new(
                        "sidebar-transcript",
                        count,
                        move |ix, _, cx| {
                            let this = view.read(cx);
                            let Some(row) = this.messages.get(ix) else {
                                return div().into_any_element();
                            };
                            div()
                                .pb(px(10.))
                                .child(Self::render_message_row(
                                    row,
                                    this.rev,
                                    this.trusted_citations.clone(),
                                    this.citation_previews.clone(),
                                    this.next_seq.clone(),
                                    this.event_sink.clone(),
                                    this.queued_events.clone(),
                                    this.blocked_images.clone(),
                                    this.rejected_clicks.clone(),
                                    cx,
                                ))
                                .into_any_element()
                        },
                    ))
                    .into_any_element()
            };

        let measure = {
            let weak = cx.entity().downgrade();
            canvas(
                move |bounds, _, cx| {
                    let _ = weak.update(cx, |this, _| {
                        this.last_transcript_bounds = Some(bounds);
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };

        div()
            .id("sidebar-transcript-region")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(content)
            .child(measure)
    }

    fn render_composer(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let assistant_menu = self.build_assistant_menu(cx);
        let model_menu = self.build_model_menu(cx);
        let enabled = self.controller_attached && self.ai_chat_enabled;
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let has_models = self.selected_agent().is_some_and(|a| !a.models.is_empty());
        let model_enabled = enabled && is_connected && has_models;
        let assistant_label = self.compact_assistant_label();
        let model_label = self.compact_model_label();
        let agents_empty = self.agents.is_empty();

        let assistant_picker = menu_under(
            "sidebar-assistant-menu".into(),
            &assistant_menu,
            |click| {
                Button::new("sidebar-assistant-btn", assistant_label.clone())
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .trailing_icon(IconName::ChevronDown)
                    .disabled(!enabled || agents_empty)
                    .on_click(move |event, window, cx| click(event, window, cx))
                    .into_any_element()
            },
            window,
            cx,
        );

        let model_picker = if model_enabled {
            menu_under(
                "sidebar-model-menu".into(),
                &model_menu,
                |click| {
                    Button::new("sidebar-model-btn", model_label.clone())
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .trailing_icon(IconName::ChevronDown)
                        .on_click(move |event, window, cx| click(event, window, cx))
                        .into_any_element()
                },
                window,
                cx,
            )
            .into_any_element()
        } else {
            let tip = if !is_connected {
                "Connect to see models"
            } else {
                "No models reported"
            };
            div()
                .id("sidebar-model-disabled-wrap")
                .flex_none()
                .tooltip(Tooltip::text(tip))
                .child(
                    Button::new("sidebar-model-btn", model_label.clone())
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .trailing_icon(IconName::ChevronDown)
                        .disabled(true),
                )
                .into_any_element()
        };

        let theme = cx.theme();
        let colors = theme.colors.clone();
        let can_send = self.can_submit_now() && !self.composer.read(cx).text().trim().is_empty();
        let allows_edits = self.permission_posture.allows_proposals();
        let perm_icon = if allows_edits {
            IconName::Pencil
        } else {
            IconName::Eye
        };
        let perm_text = if allows_edits {
            "Suggest edits"
        } else {
            "Read only"
        };
        let scope_label = self.scope_chip_label();

        let weak_plus = cx.entity().downgrade();
        let weak_perm = cx.entity().downgrade();
        let weak_send = cx.entity().downgrade();
        let weak_enter = cx.entity().downgrade();
        let weak_stop = cx.entity().downgrade();
        let weak_scope = cx.entity().downgrade();
        let busy = self.active_turn.is_some();

        let send_btn = {
            let b = SendButton::new("sidebar-send", can_send, move |window, cx| {
                let _ = weak_send.update(cx, |this, cx| {
                    let _ = this.submit_composer(window, cx);
                });
            });
            if busy {
                b.busy(move |_, cx| {
                    let _ = weak_stop.update(cx, |this, cx| {
                        this.request_cancel_turn(cx);
                    });
                })
            } else {
                b
            }
        };

        // Icon-only permission toggle with tooltip to leave room for both pickers.
        let perm_control = IconButton::new("sidebar-composer-perm", perm_icon)
            .variant(ButtonVariant::Ghost)
            .size(ControlSize::Sm)
            .tooltip(perm_text)
            .disabled(!self.controller_attached)
            .on_click(move |_, _, cx| {
                let _ = weak_perm.update(cx, |this, cx| {
                    let next = if this.permission_posture.allows_proposals() {
                        PermissionPosture::ReadOnly
                    } else {
                        PermissionPosture::ReadAndProposals
                    };
                    this.emit_event(ChatSidebarEvent::SetPermissionPosture { posture: next });
                    cx.notify();
                });
            });

        let footer_row = div()
            .id("sidebar-composer-footer")
            .relative()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_row()
            .flex_nowrap()
            .items_center()
            .gap(px(2.))
            .child(
                div().flex_none().child(
                    IconButton::new("sidebar-composer-add", IconName::Plus)
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .tooltip("Papers to read")
                        .disabled(!enabled)
                        .on_click(move |_, _, cx| {
                            let _ = weak_plus.update(cx, |this, cx| {
                                let next = !this.scope_menu_open;
                                this.set_scope_menu_open(next, cx);
                            });
                        }),
                ),
            )
            .child(div().flex_none().child(perm_control))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .flex_nowrap()
                    .justify_end()
                    .items_center()
                    .gap(px(2.))
                    .child(assistant_picker)
                    .child(model_picker),
            )
            .child({
                let weak_send_m = cx.entity().downgrade();
                div().flex_none().relative().child(send_btn).child(
                    canvas(
                        move |bounds, _, cx| {
                            let _ = weak_send_m.update(cx, |this, _| {
                                this.last_composer_send_bounds = Some(bounds);
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .child({
                let weak_footer_m = cx.entity().downgrade();
                canvas(
                    move |bounds, _, cx| {
                        let _ = weak_footer_m.update(cx, |this, _| {
                            this.last_composer_footer_bounds = Some(bounds);
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
            });

        let quote_chips_el = if self.composer_quotes.is_empty() {
            None
        } else {
            let mut chips_row = div()
                .id("sidebar-composer-quotes")
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(4.))
                .pb(px(2.));
            for (ix, q) in self.composer_quotes.iter().enumerate() {
                let cite_uri = q.cite_uri.clone();
                let short = sanitize_display_text(&q.short_label, 28, false);
                // Figures and tables start with their own label, which the chip already shows.
                let text = q
                    .text
                    .strip_prefix(&format!("[{}]", q.short_label))
                    .unwrap_or(&q.text);
                let first_words = shorten_label(text.trim_start(), 24);
                let chip_text = if first_words.is_empty() {
                    short
                } else {
                    format!("{short}: {first_words}")
                };
                let target_click = q.to_safe_target();
                let item_key_add = q.item_key.clone();
                let out_of_scope = q.out_of_scope;
                let weak_jump = cx.entity().downgrade();
                let weak_rm = cx.entity().downgrade();
                let weak_add = cx.entity().downgrade();
                let mut chip = div()
                    .id(SharedString::from(format!("composer-quote-{ix}")))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.))
                    .px(px(7.))
                    .py(px(3.))
                    .rounded(theme.radius(Radius::Md))
                    .border_1()
                    .border_color(if out_of_scope {
                        colors.warning
                    } else {
                        colors.border
                    })
                    .bg(colors.sunken)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .min_w_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!("composer-quote-jump-{ix}")))
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .when(target_click.is_some(), |el| el.cursor_pointer())
                                    .on_click(move |_, _, cx| {
                                        if let Some(target) = target_click.clone() {
                                            let _ = weak_jump.update(cx, |this, _| {
                                                this.emit_event(ChatSidebarEvent::OpenCitation {
                                                    target,
                                                });
                                            });
                                        }
                                    })
                                    .child(
                                        Icon::new(IconName::FileText)
                                            .size(IconSize::Xs)
                                            .color(colors.accent),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .text_color(colors.fg)
                                            .child(chip_text),
                                    ),
                            )
                            .child(
                                IconButton::new(
                                    SharedString::from(format!("composer-quote-rm-{ix}")),
                                    IconName::X,
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .tooltip("Remove quote")
                                .on_click(move |_, _, cx| {
                                    let _ = weak_rm.update(cx, |this, cx| {
                                        this.remove_composer_quote(&cite_uri, cx);
                                    });
                                }),
                            ),
                    );
                if out_of_scope {
                    chip = chip.child(
                        Button::new(
                            SharedString::from(format!("composer-quote-add-paper-{ix}")),
                            "Add this paper to the chat",
                        )
                        .variant(ButtonVariant::Link)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_add.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::AddPaperToChat {
                                    item_key: item_key_add.clone(),
                                });
                                cx.notify();
                            });
                        }),
                    );
                }
                chips_row = chips_row.child(chip);
            }
            Some(chips_row)
        };

        let weak_box_m = cx.entity().downgrade();
        div()
            .id("sidebar-composer-wrap")
            .flex_none()
            .px(px(8.))
            .pb(px(6.))
            .pt(px(2.))
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .id("sidebar-composer-box")
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(7.))
                    .rounded(theme.radius(Radius::Xl))
                    .border_1()
                    .border_color(colors.border_strong)
                    .bg(colors.surface)
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let _ = weak_box_m.update(cx, |this, _| {
                                    this.last_composer_box_bounds = Some(bounds);
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .when_some(quote_chips_el, |el, chips| el.child(chips))
                    .child(
                        div()
                            .capture_action(move |_: &Enter, window, cx| {
                                cx.stop_propagation();
                                let _ = weak_enter.update(cx, |this, cx| {
                                    let _ = this.submit_composer(window, cx);
                                });
                            })
                            .text_size(theme.text_size(TextSize::Sm))
                            .child(self.composer.clone()),
                    )
                    .child(footer_row),
            )
            .child(
                div().flex().flex_row().items_center().px(px(4.)).child(
                    Button::new("sidebar-scope-chip", scope_label)
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .icon(IconName::FileText)
                        .disabled(!enabled)
                        .on_click(move |_, _, cx| {
                            let _ = weak_scope.update(cx, |this, cx| {
                                let next = !this.scope_menu_open;
                                this.set_scope_menu_open(next, cx);
                            });
                        }),
                ),
            )
    }
}

impl Render for ChatSidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let conn_error = match &self.connection {
            AgentConnectionState::Error { message } => {
                Some(sanitize_display_text(message, max_text, false))
            }
            _ => None,
        };
        let status_banner = self
            .status_banner
            .as_deref()
            .map(|b| sanitize_display_text(b, max_text, false));
        let weak_width = cx.entity().downgrade();

        let main_body = div()
            .id("sidebar-main-body")
            .flex_1()
            .min_h(px(0.))
            .relative()
            .flex()
            .flex_col()
            .when_some(conn_error, |el, msg| {
                el.child(div().flex_none().px(px(8.)).pt(px(6.)).child(Alert::new(
                    "sidebar-connection-error",
                    Severity::Danger,
                    msg,
                )))
            })
            .when_some(status_banner, |el, msg| {
                el.child(div().flex_none().px(px(8.)).pt(px(6.)).child(Alert::new(
                    "sidebar-status-banner",
                    Severity::Info,
                    msg,
                )))
            })
            .child(self.render_transcript_area(cx))
            .child(self.render_pending_permissions(cx))
            .child(self.render_pending_edits_chip(cx))
            .child(self.render_privacy_notice(cx))
            .child(self.render_composer(window, cx))
            .when(
                self.scope_menu_open && !self.settings_open && !self.proposals_open,
                |el| el.child(self.render_scope_menu_overlay(cx)),
            )
            .when(self.proposals_open && !self.settings_open, |el| {
                el.child(self.render_proposals_overlay(cx))
            })
            .when(self.settings_open, |el| {
                el.child(self.render_settings_overlay(cx))
            });

        div()
            .id("zn-chat-sidebar-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .bg(colors.bg)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let w = bounds.size.width;
                        let _ = weak_width.update(cx, |this, cx| {
                            if (f32::from(this.sidebar_width) - f32::from(w)).abs() > 1.0
                                && f32::from(w) > 0.0
                            {
                                this.sidebar_width = w;
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(self.render_header(cx))
            .child(main_body)
    }
}
