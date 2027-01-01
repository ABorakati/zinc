//! Ely GPUI declarative plugin & ACP chat sidebar widget (`zn-chat-ui`).
//!
//! Architecture & trust boundaries:
//! - Composed from Ely GPUI Components (`ely-core`, `ely-chat`, `ely-agent`,
//!   `ely-documents`, MIT) over Zinc's single patched GPUI 0.3.0.
//! - WASM-safe data and event types (`contract`): no OS threads, filesystem, network,
//!   or process spawning.
//! - Untrusted plugin/agent output policy (`security`): raw HTML escaped/blocked,
//!   all image loads/decodes stripped (including `data:` URLs), `App::open_url` never
//!   called, control/bidi characters stripped from display text, and only
//!   broker-approved `cite:<KEY>[#p=<PAGE>]` links activate.
//! - Controller/broker authority: submitting prompts, acknowledging trust warnings,
//!   and approving/rejecting/committing proposals emit typed events and never
//!   fabricate accepted transcript messages, agents, sign-in state, or library edits.

mod config_menu;
pub mod contract;
pub mod diagram;
pub mod math;
mod prompts;
mod question;
pub mod rich_markdown;
pub mod scrollbar;
pub mod security;
mod selection;
pub mod sidebar;
pub mod speech;
pub mod widget;
pub mod widgets;

pub use config_menu::never_asks;
pub use contract::{
    AnswerSpeech, AnswerVoice,
    ActiveTurnState, AddonDownloadView, AddonSetupPhase, AddonSetupView, AgentAuthStatus,
    AgentConnectionState, AgentDescriptor, AgentProviderKind, ChatContextSnapshot,
    ChatControllerEnvelope, ChatEventPayload, ChatLimits, ChatMessageSpec, ChatPolicyError,
    ChatQuoteItem, ChatRole, ChatScopeMode, ChatSidebarEvent, ChatSidebarSnapshot, ChatSourceSpec,
    ChatStreamStatus, ChatUiEvent, ChatViewSpec, CitationKind, CitationPreview,
    DynamicConfigChoiceView, DynamicConfigKindView, DynamicConfigOptionView,
    PendingQuestionView, PermissionChoiceKind, PermissionChoiceView, QuestionFieldKindView,
    QuestionFieldView, QuestionOptionView, QuestionReply, QuestionTextFormat,
    CatalogEntryState, CatalogEntryView, CatalogView, ContextChipKind, ContextChipView, PendingChangeView, PendingPermissionRequest, SignInMethodView, SignInView, PermissionPosture, ProposalActionView, ProposalReviewItem, PromptPapers, QueuedQuestionView, ChatTabView, OtherPastChats, OwnPastChats, PastChatView, PastChatsView,
    ProposalReviewStatus, ReaderContextRef, SafeCitationTarget, SelectionItemRef, SidebarLimits,
    ToolCallView, TrustWarningState, TrustedCitations, TurnPhase,
    default_external_cli_trust_notice, format_quotes_for_prompt, is_valid_citation_locator,
    is_valid_item_key, is_valid_page_locator, is_valid_sha256_hex,
};
pub use prompts::{PluginPrompt, PluginPrompts};
pub use security::{
    BlockedImageLog, InlineMessageSegment, is_primary_activation, parse_safe_citation_uri,
    parse_trusted_citation_uri, sanitize_display_text, sanitize_untrusted_markdown,
    split_inline_citations, validate_trusted_source,
};
pub use sidebar::{DragChat, ChatSidebarConfig, ChatSidebarView, SidebarEventSink};
pub use widget::{ChatMessageItem, EventSink, PluginChatConfig, PluginChatView};
