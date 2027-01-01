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
//!   "+" (scope/papers) and edit permission toggle on the left, the assistant's and its
//!   options' menus and round up-arrow `SendButton` (turns into Stop while busy) on the
//!   right. At narrow widths (280px), values hide before icons; nothing wraps to a second
//!   row or overflows.
//! - Under the box, small and muted: the scope chip ("1 paper", "Collection: 329 papers")
//!   opening the scope menu (4 scope choices, "Send titles" switch, Clear, trusted papers).
//! - Privacy notice shown once per assistant (remembered in prefs) and re-openable from
//!   Settings. No permanent "Runs with your permissions" row, no "Untrusted agent output"
//!   footer, no duplicate "You" label, no "Policy:"/"Auth:"/"Ultracode:" jargon.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::Duration;

use ely_agent::{ToolCallCard, ToolCallGroup};
use ely_chat::{CodeBlock, MessageBubble, Role, SendButton, StepState, StreamingCursor};
use ely_core::primitives::FocusScope;
use ely_core::{
    buttons::{Button, ButtonVariant, IconButton},
    data_display::{Badge, Tone},
    feedback::Alert,
    forms::{Enter, Input, InputEvent, Paste, Switch, TextInput},
    menus::{Menu, MenuItem, menu_under},
    motion::{ProgressBar, Pulse, Spinner, SpinnerStyle},
    primitives::{Icon, IconName, Severity, Tooltip},
    theme::{ActiveTheme, ControlSize, IconSize, Radius, TextSize},
    typography::ShimmerText,
};
use ely_documents::MarkdownRenderer;
use gpui::{
    Animation, AnimationExt as _, AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Context,
    Div, Entity, EntityInputHandler as _, ExternalPaths, FocusHandle, FollowMode, FontWeight,
    ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke, ListAlignment,
    ListOffset,
    ListState, ObjectFit, ParentElement as _, Pixels, Render, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task, Window,
    canvas, div, ease_in_out, img, list, prelude::FluentBuilder as _, px, relative,
};
use gpui::{CursorStyle, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent};
use zn_ui_theme::{Arming, ElasticScroll, ScrollEdges, elastic_viewport};

/// Key context of the pane. The host keeps its single-key and editing shortcuts out of it.
pub const PANE_KEY_CONTEXT: &str = "ZnChat";

use crate::config_menu::{
    Face, Host, OpenMenu, OptionMenu, Row, assistant_icon, current_label, dropdown, row_menus,
};
use crate::contract::{
    AnswerSpeech, AnswerVoice,
    ActiveTurnState, AddonSetupPhase, AddonSetupView, AgentAuthStatus, AgentConnectionState,
    AgentDescriptor, CatalogEntryState, CatalogEntryView, CatalogView, ChatControllerEnvelope,
    ChatLimits, ChatMessageSpec, ChatPolicyError, ChatQuoteItem, ChatRole, ChatScopeMode,
    ChatSidebarEvent, ChatSidebarSnapshot, ChatSourceSpec, ChatStreamStatus, CitationPreview,
    ContextChipKind, ContextChipView, DynamicConfigKindView, DynamicConfigOptionView,
    PendingChangeView, PendingPermissionRequest, PendingQuestionView, PermissionChoiceKind,
    PermissionPosture, ProposalActionView, PromptPapers, ProposalReviewItem,
    ProposalReviewStatus, QueuedQuestionView, ChatTabView, PastChatsView, SidebarLimits,
    SignInView, ToolCallView, TrustWarningState, TrustedCitations, TurnPhase, contains_nul,
};
use crate::prompts::{PluginPrompt, PluginPrompts};
use crate::question::QuestionCard;
use crate::rich_markdown::{
    MdBlock, RichRenderCtx, extract_citation_uris, parse_safe_markdown_ast, plain_text,
    render_safe_markdown_ast,
};
use crate::selection::{self, Piece, Selection, Spot};
use crate::scrollbar::{LIST_GROUP, ScrollTarget, render_chat_scrollbar, render_list_scrollbar};
use crate::security::{
    BlockedImageLog, parse_trusted_citation_uri, sanitize_display_text,
    sanitize_untrusted_markdown, validate_trusted_source,
};
use crate::widgets::WidgetHost;

/// The id of the menu of ready-made prompts.
const PROMPT_MENU: &str = "sidebar-prompts";

/// The least room for the mode's value under the message box.
const MIN_MODE_WIDTH: f32 = 28.;

/// About how wide one letter is there.
const LETTER: f32 = 7.;

/// About how wide `text` is under the message box.
fn letters_width(text: &str) -> f32 {
    text.chars().count() as f32 * LETTER + 4.
}

/// Callback sink for sequenced Wave 2 sidebar events routed to the chat controller.
pub type SidebarEventSink = Arc<dyn Fn(ChatControllerEnvelope) + Send + Sync>;

/// Configuration for constructing a [`ChatSidebarView`].
#[derive(Clone, Default)]
pub struct ChatSidebarConfig {
    pub chat_limits: ChatLimits,
    pub sidebar_limits: SidebarLimits,
    pub initial_snapshot: ChatSidebarSnapshot,
    pub event_sink: Option<SidebarEventSink>,
    /// Folder where pasted clipboard images are saved before emitting `AttachPaths`.
    /// When `None`, image paste is ignored.
    pub paste_dir: Option<PathBuf>,
}

/// What fits in the row under the message box.
struct RowFit {
    /// The room for each option button's value; `None` draws the icon alone.
    labels: Vec<Option<Pixels>>,
    /// The assistant's name; `None` draws an icon alone.
    assistant: Option<SharedString>,
    asks_in_words: bool,
}

/// One transcript row owned by [`ChatSidebarView`].
struct SidebarMessageRow {
    id: SharedString,
    role: ChatRole,
    status: ChatStreamStatus,
    markdown: String,
    /// Cached safe Markdown AST for assistant messages, re-parsed only when text or trusted
    /// citations change.
    parsed: Arc<Vec<MdBlock>>,
    tool_calls: Vec<ToolCallView>,
    quotes: Vec<ChatQuoteItem>,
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

/// Formats turn elapsed time: hidden below 2 seconds, then `12s`, `1m 05s`.
pub fn format_elapsed(elapsed: Duration) -> Option<String> {
    let secs = elapsed.as_secs();
    if secs < 2 {
        None
    } else if secs < 60 {
        Some(format!("{secs}s"))
    } else {
        Some(format!("{}m {:02}s", secs / 60, secs % 60))
    }
}

/// Maps past-tense controller tool labels to present-tense progress labels.
pub fn present_tense_tool_label(raw: &str) -> String {
    let clean = sanitize_display_text(raw, 96, false);
    let trimmed = clean
        .trim()
        .trim_end_matches('…')
        .trim_end_matches("...")
        .trim();
    if trimmed.is_empty() {
        return zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusWorking).to_string();
    }
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    let mapped_id = if trimmed == "Searched your papers"
        || trimmed == tr(MsgId::ChatToolSearchedPapers).as_ref()
    {
        Some(MsgId::ChatToolSearchingPapers)
    } else if trimmed == "Searched library" || trimmed == tr(MsgId::ChatToolSearchedLibrary).as_ref()
    {
        Some(MsgId::ChatToolSearchingLibrary)
    } else if trimmed == "Read paper" || trimmed == tr(MsgId::ChatToolReadPaper).as_ref() {
        Some(MsgId::ChatToolReadingPaper)
    } else if trimmed == "Searched inside paper"
        || trimmed == tr(MsgId::ChatToolSearchedInsidePaper).as_ref()
    {
        Some(MsgId::ChatToolSearchingInsidePaper)
    } else if trimmed == "Viewed figure" || trimmed == tr(MsgId::ChatToolViewedFigure).as_ref() {
        Some(MsgId::ChatToolViewingFigure)
    } else if trimmed == "Read paper details"
        || trimmed == tr(MsgId::ChatToolReadPaperDetails).as_ref()
    {
        Some(MsgId::ChatToolReadingPaperDetails)
    } else if trimmed == "Read full text" || trimmed == tr(MsgId::ChatToolReadFullText).as_ref() {
        Some(MsgId::ChatToolReadingFullText)
    } else if trimmed == "Read annotations"
        || trimmed == tr(MsgId::ChatToolReadAnnotations).as_ref()
    {
        Some(MsgId::ChatToolReadingAnnotations)
    } else if trimmed == "Inspected PDF" || trimmed == tr(MsgId::ChatToolInspectedPdf).as_ref() {
        Some(MsgId::ChatToolInspectingPdf)
    } else if trimmed == "Viewed PDF page" || trimmed == tr(MsgId::ChatToolViewedPdfPage).as_ref()
    {
        Some(MsgId::ChatToolViewingPdfPage)
    } else if trimmed == "Suggested tags" || trimmed == tr(MsgId::ChatToolSuggestedTags).as_ref() {
        Some(MsgId::ChatToolSuggestingTags)
    } else if trimmed == "Suggested tag removal"
        || trimmed == tr(MsgId::ChatToolSuggestedTagRemoval).as_ref()
    {
        Some(MsgId::ChatToolSuggestingTagRemoval)
    } else if trimmed == "Suggested item edit"
        || trimmed == tr(MsgId::ChatToolSuggestedItemEdit).as_ref()
    {
        Some(MsgId::ChatToolSuggestingItemEdit)
    } else if trimmed == "Suggested highlight"
        || trimmed == tr(MsgId::ChatToolSuggestedHighlight).as_ref()
    {
        Some(MsgId::ChatToolSuggestingHighlight)
    } else if trimmed == "Suggested note" || trimmed == tr(MsgId::ChatToolSuggestedNote).as_ref() {
        Some(MsgId::ChatToolSuggestingNote)
    } else {
        None
    };
    let action = mapped_id
        .map(|id| tr(id).to_string())
        .unwrap_or_else(|| trimmed.to_owned());
    zn_ui_theme::tr_args(MsgId::ChatToolRunningEllipsis, &[("action", action.as_str())]).to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepLook {
    Working,
    Done,
    Failed,
}

/// The steps of an answer in order, with equal neighbours counted together.
fn joined_steps(calls: &[ToolCallView]) -> Vec<(String, usize, StepLook)> {
    let mut steps: Vec<(String, usize, StepLook)> = Vec::new();
    for tc in calls {
        let label = tool_card_label(tc);
        let state = if tc.failed {
            StepLook::Failed
        } else if tc.done {
            StepLook::Done
        } else {
            StepLook::Working
        };
        match steps.last_mut() {
            Some((last, times, look)) if *last == label && *look == state => *times += 1,
            _ => steps.push((label, 1, state)),
        }
    }
    steps
}

/// A running tool is named in the present tense, a finished one as the controller sent it.
fn tool_card_label(tc: &ToolCallView) -> String {
    if !tc.done && !tc.failed {
        return present_tense_tool_label(&tc.label)
            .trim_end_matches('…')
            .to_owned();
    }
    tc.label.clone().into()
}

/// Ely's indeterminate bar is drawn in the text colour; this one uses the accent.
fn header_progress(cx: &gpui::App) -> gpui::AnyElement {
    let theme = cx.theme();
    let sweep = div()
        .absolute()
        .top_0()
        .h_full()
        .w(relative(0.3))
        .rounded_full()
        .bg(theme.colors.accent);
    let lane = div()
        .relative()
        .w_full()
        .h(theme.progress_thickness())
        .overflow_hidden()
        .bg(theme.colors.border);
    if theme.reduced_motion {
        return lane.child(sweep.left(relative(0.35))).into_any_element();
    }
    lane.child(
        sweep.with_animation(
            "sidebar-header-progress",
            Animation::new(Duration::from_millis(1200))
                .repeat()
                .with_easing(ease_in_out),
            |bar, t| bar.left(relative(-0.3 + 1.3 * t)),
        ),
    )
    .into_any_element()
}

/// The scrolling keys on an open page.
fn scroll_page(page: &ScrollHandle, key: &str, shift: bool) {
    let max = page.max_offset().y;
    let screen = page.bounds().size.height * 0.9;
    let offset = page.offset();
    let y = match key {
        "up" => offset.y + px(40.),
        "down" => offset.y - px(40.),
        "pageup" => offset.y + screen,
        "space" if shift => offset.y + screen,
        "pagedown" | "space" => offset.y - screen,
        "home" => px(0.),
        "end" => -max,
        _ => offset.y,
    };
    page.set_offset(gpui::point(offset.x, y.max(-max).min(px(0.))));
}

/// Human-readable live label for the active turn phase.
pub fn turn_phase_label(phase: &TurnPhase) -> String {
    match phase {
        TurnPhase::Starting => zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusStarting).to_string(),
        TurnPhase::Thinking => zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusThinking).to_string(),
        TurnPhase::Streaming => zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusWriting).to_string(),
        TurnPhase::WaitingTool { label } => present_tense_tool_label(label),
        TurnPhase::Cancelling => zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusStopping).to_string(),
    }
}

/// Truncates wrapped multiline text to at most `max_lines` estimated visual lines.
/// Returns `(shown, was_truncated)`.
pub fn truncate_detail_lines(text: &str, max_lines: usize, chars_per_line: usize) -> (String, bool) {
    let limit = max_lines.max(1);
    let width = chars_per_line.max(8);
    let mut lines_used = 0usize;
    let mut out = String::new();
    let parts: Vec<&str> = text.split('\n').collect();
    for (p_ix, part) in parts.iter().enumerate() {
        if p_ix > 0 {
            if lines_used >= limit {
                if !out.ends_with('…') {
                    out.push('…');
                }
                return (out, true);
            }
            out.push('\n');
        }
        let chars: Vec<char> = part.chars().collect();
        if chars.is_empty() {
            lines_used += 1;
            continue;
        }
        let part_lines = (chars.len() - 1) / width + 1;
        if lines_used + part_lines <= limit {
            out.push_str(part);
            lines_used += part_lines;
        } else {
            let room_lines = limit.saturating_sub(lines_used);
            let max_chars = room_lines.saturating_mul(width).saturating_sub(1);
            let cut = if max_chars == 0 {
                0
            } else if max_chars < chars.len() {
                chars[..max_chars]
                    .iter()
                    .rposition(|c| c.is_whitespace())
                    .filter(|&sp| sp > max_chars / 2)
                    .unwrap_or(max_chars)
            } else {
                chars.len()
            };
            out.extend(&chars[..cut]);
            let trimmed_len = out.trim_end().len();
            out.truncate(trimmed_len);
            out.push('…');
            return (out, true);
        }
    }
    (out, false)
}

fn catalog_group_rank(state: &CatalogEntryState) -> u8 {
    match state {
        CatalogEntryState::Found => 0,
        CatalogEntryState::Added => 1,
        CatalogEntryState::Available => 2,
        CatalogEntryState::Unavailable { .. } => 3,
    }
}

/// Filters catalog entries by case-insensitive query over name, publisher, and
/// description, ordered `Found`, `Added`, `Available`, `Unavailable`, then A–Z.
pub fn filter_and_sort_catalog_entries<'a>(
    entries: &'a [CatalogEntryView],
    query: &str,
) -> Vec<&'a CatalogEntryView> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<&'a CatalogEntryView> = entries
        .iter()
        .filter(|e| {
            if q.is_empty() {
                return true;
            }
            e.name.to_lowercase().contains(&q)
                || e.publisher.to_lowercase().contains(&q)
                || e.description.to_lowercase().contains(&q)
        })
        .collect();
    out.sort_by(|a, b| {
        catalog_group_rank(&a.state)
            .cmp(&catalog_group_rank(&b.state))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn is_removable_catalog_agent(agent: &AgentDescriptor, catalog_added_ids: &BTreeSet<String>) -> bool {
    if catalog_added_ids.contains(&agent.id) {
        return true;
    }
    agent.kind == crate::contract::AgentProviderKind::Custom
        && !agent.id.starts_with("custom-")
        && agent.installed
}

#[derive(Clone, Copy)]
struct TurnTimestamp {
    #[cfg(not(target_arch = "wasm32"))]
    instant: std::time::Instant,
    #[cfg(target_arch = "wasm32")]
    ms: f64,
}

impl TurnTimestamp {
    fn now(cx: &gpui::App) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                instant: cx.background_executor().now(),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
            Self {
                ms: js_sys::Date::now(),
            }
        }
    }

    fn elapsed(self, cx: &gpui::App) -> Duration {
        #[cfg(not(target_arch = "wasm32"))]
        {
            cx.background_executor()
                .now()
                .saturating_duration_since(self.instant)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
            let delta = (js_sys::Date::now() - self.ms).max(0.0);
            Duration::from_millis(delta as u64)
        }
    }
}

#[path = "past_chats.rs"]
mod past_chats;

/// Lets the user drag an element as the chat with this id. The host knows where it can go.
pub type DragChat = std::rc::Rc<dyn Fn(Stateful<Div>, u64) -> Stateful<Div>>;

/// Optional desktop Ely GPUI sidebar widget for Zinc's ACP chat integration.
pub struct ChatSidebarView {
    rev: u64,
    locale_gen: u64,
    next_seq: Arc<AtomicU64>,
    chat_limits: ChatLimits,
    sidebar_limits: SidebarLimits,
    controller_attached: bool,
    ai_chat_enabled: bool,
    agents: Vec<AgentDescriptor>,
    selected_agent_id: Option<String>,
    config_options: Vec<DynamicConfigOptionView>,
    /// The menus for the model that looks at pictures and explains answers.
    helper_options: Vec<DynamicConfigOptionView>,
    /// The keys of the open option menu, if any.
    menu_focus: FocusHandle,
    open_menu: OpenMenu,
    asks_first: bool,
    pending_permissions: Vec<PendingPermissionRequest>,
    pending_changes: Vec<PendingChangeView>,
    /// The card of the oldest waiting question, which keeps what the user filled in.
    question: Option<(Entity<QuestionCard>, Subscription)>,
    pending_change_answers: BTreeMap<String, bool>,
    /// The approvals that wait on screen, where they are, and whether they can be given yet.
    approvals: Vec<String>,
    approvals_at: Option<Bounds<Pixels>>,
    approvals_focus: FocusHandle,
    arming: Arming,
    expanded_change_details: BTreeSet<(String, usize)>,
    change_details_scroll: ScrollHandle,
    queued: Vec<QueuedQuestionView>,
    /// The chats of the sidebar, this one among them.
    tabs: Vec<ChatTabView>,
    /// This chat is in a tab of the window and not in the sidebar.
    in_tab: bool,
    drag_chat: Option<DragChat>,
    past_open: bool,
    past_chats: PastChatsView,
    past_search: Entity<TextInput>,
    past_scroll: gpui::UniformListScrollHandle,
    /// The titles in small letters, and which of them the search finds.
    past_titles: Vec<String>,
    past_found: Vec<usize>,
    /// They come from several assistants.
    past_mixed: bool,
    /// The chat whose delete button was pressed once.
    past_deleting: Option<String>,
    context_chips: Vec<ContextChipView>,
    prompt_papers: PromptPapers,
    plugin_prompts: Vec<PluginPrompts>,
    /// The prompts went away, maybe with their menu open.
    prompts_gone: bool,
    chips_scroll: ScrollHandle,
    queue_scroll: ScrollHandle,
    composer_scroll: ScrollHandle,
    paste_dir: Option<PathBuf>,
    next_paste_seq: u64,
    drop_highlight: bool,
    catalog: Option<CatalogView>,
    catalog_search_input: Entity<TextInput>,
    catalog_scroll: ScrollHandle,
    catalog_added_ids: BTreeSet<String>,
    confirm_remove_agent_id: Option<String>,
    sign_in: Option<SignInView>,
    custom_agent_summary: Option<String>,
    search_folders: Vec<String>,
    search_folder_problem: Option<String>,
    search_folder_input: Entity<TextInput>,
    addon_setup: Option<AddonSetupView>,
    addon_list_expanded: bool,
    /// Scroll area of the choose-an-assistant screen: the heading, then one child per assistant.
    choose_scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    proposals_scroll: ScrollHandle,
    transcript_list: ListState,
    transcript_list_count: usize,
    /// Focus of the pane itself: while it or anything in it has focus, keys are the chat's.
    pane_focus: FocusHandle,
    /// The "Elastic scrolling" setting, and the stretch of each area that has it.
    elastic_scrolling: bool,
    transcript_elastic: ElasticScroll,
    settings_elastic: ElasticScroll,
    choose_elastic: ElasticScroll,
    catalog_elastic: ElasticScroll,
    permission_posture: PermissionPosture,
    scope_mode: ChatScopeMode,
    scope_item_count: usize,
    selected_item_count: usize,
    active_collection_name: Option<String>,
    sources_total_count: usize,
    trust_warning: TrustWarningState,
    connection: AgentConnectionState,
    active_turn: Option<ActiveTurnState>,
    turn_started: Option<(String, TurnTimestamp)>,
    turn_timer_task: Option<Task<()>>,
    /// Focus handle of each transcript list item. The list keeps drawing the item that has the
    /// focus after it scrolls out of view, so a click in a message cannot lose the keys.
    row_focus: Vec<FocusHandle>,
    /// What is selected in an answer with citation chips.
    selection: Entity<Selection>,
    /// The message just copied by its button, until the "Copied" mark goes.
    copied: Option<(SharedString, Task<()>)>,
    /// The answer being read aloud, as the app says.
    speaking: Option<(SharedString, AnswerSpeech)>,
    /// The voice for answers, and whether the user's server is set up for speech.
    answer_voice: (AnswerVoice, bool),
    /// The composer's caret and text at the last Escape: another one without a change between
    /// them moves the focus to the pane.
    escape_armed: Option<(std::ops::Range<usize>, String)>,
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
    /// Deferred composer focus requested by a widget reply action.
    pending_focus_composer: bool,
    /// Total number of assistant Markdown parses performed by this sidebar (for speed checks).
    parse_count: u64,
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
                .multi_line(1, 64)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatAskLibraryPh))
        });
        let custom_name_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomNamePh))
        });
        let custom_exe_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomCommandPh))
        });
        let custom_args_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomArgsPh))
        });
        let catalog_search_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatSearchAssistantsPh))
        });

        let past_search = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatPastSearchPh))
        });
        cx.subscribe(&past_search, |this, _, ev: &InputEvent, cx| {
            if *ev == InputEvent::Changed {
                this.find_past_chats(cx);
                cx.notify();
            }
        })
        .detach();

        let search_folder_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatSearchFolderPh))
        });
        cx.subscribe(&search_folder_input, |this, _, ev: &InputEvent, cx| {
            if *ev == InputEvent::Submit {
                this.add_search_folder(cx);
            }
        })
        .detach();

        let sub_composer =
            cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
                if *ev == InputEvent::Submit {
                    let _ = this.submit_composer(window, cx);
                }
            });
        let sub_catalog_search =
            cx.subscribe_in(&catalog_search_input, window, |this, _, ev: &InputEvent, _, cx| {
                if *ev == InputEvent::Changed {
                    this.catalog_elastic.reset();
                    this.catalog_scroll.scroll_to_item(0);
                    cx.notify();
                }
            });

        let blocked_images = BlockedImageLog::new(config.chat_limits.max_blocked_uris);
        // Top-aligned, so that a short conversation starts at the top; it follows the newest
        // text once it is longer than the view.
        let transcript_list = ListState::new(0, ListAlignment::Top, px(320.));
        transcript_list.set_follow_mode(FollowMode::Tail);
        let selection = cx.new(|_| Selection::default());
        cx.observe(&selection, |_, _, cx| cx.notify()).detach();
        let sub_keys = cx.observe_keystrokes(|view, event, window, cx| {
            view.key_pressed(&event.keystroke, window, cx);
        });
        let mut view = Self {
            rev: 1,
            locale_gen: zn_i18n::active_generation(),
            next_seq: Arc::new(AtomicU64::new(1)),
            chat_limits: config.chat_limits,
            sidebar_limits: config.sidebar_limits,
            controller_attached: false,
            ai_chat_enabled: false,
            agents: Vec::new(),
            selected_agent_id: None,
            config_options: Vec::new(),
            helper_options: Vec::new(),
            menu_focus: cx.focus_handle(),
            open_menu: OpenMenu::default(),
            asks_first: false,
            pending_permissions: Vec::new(),
            pending_changes: Vec::new(),
            question: None,
            pending_change_answers: BTreeMap::new(),
            approvals: Vec::new(),
            approvals_at: None,
            approvals_focus: cx.focus_handle(),
            arming: Arming::default(),
            expanded_change_details: BTreeSet::new(),
            change_details_scroll: ScrollHandle::new(),
            queued: Vec::new(),
            tabs: Vec::new(),
            in_tab: false,
            drag_chat: None,
            past_open: false,
            past_chats: PastChatsView::default(),
            past_search,
            past_scroll: gpui::UniformListScrollHandle::new(),
            past_titles: Vec::new(),
            past_found: Vec::new(),
            past_mixed: false,
            past_deleting: None,
            context_chips: Vec::new(),
            prompt_papers: PromptPapers::default(),
            plugin_prompts: Vec::new(),
            prompts_gone: false,
            chips_scroll: ScrollHandle::new(),
            queue_scroll: ScrollHandle::new(),
            composer_scroll: ScrollHandle::new(),
            paste_dir: config.paste_dir,
            next_paste_seq: 1,
            drop_highlight: false,
            catalog: None,
            catalog_search_input,
            catalog_scroll: ScrollHandle::new(),
            catalog_added_ids: BTreeSet::new(),
            confirm_remove_agent_id: None,
            sign_in: None,
            custom_agent_summary: None,
            search_folders: Vec::new(),
            search_folder_problem: None,
            search_folder_input,
            addon_setup: None,
            addon_list_expanded: false,
            choose_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            proposals_scroll: ScrollHandle::new(),
            transcript_list,
            transcript_list_count: 0,
            pane_focus: cx.focus_handle(),
            elastic_scrolling: true,
            transcript_elastic: ElasticScroll::new(),
            settings_elastic: ElasticScroll::new(),
            choose_elastic: ElasticScroll::new(),
            catalog_elastic: ElasticScroll::new(),
            permission_posture: PermissionPosture::ReadAndProposals,
            scope_mode: ChatScopeMode::WholeLibrary,
            scope_item_count: 0,
            selected_item_count: 0,
            active_collection_name: None,
            sources_total_count: 0,
            trust_warning: TrustWarningState::default(),
            connection: AgentConnectionState::Disconnected,
            active_turn: None,
            turn_started: None,
            turn_timer_task: None,
            row_focus: Vec::new(),
            selection,
            copied: None,
            speaking: None,
            answer_voice: (AnswerVoice::default(), false),
            escape_armed: None,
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
            pending_focus_composer: false,
            parse_count: 0,
            event_sink: config.event_sink,
            queued_events: Arc::new(Mutex::new(Vec::new())),
            blocked_images,
            rejected_clicks: Arc::new(AtomicUsize::new(0)),
            _subscriptions: vec![sub_composer, sub_catalog_search, sub_keys],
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

    /// Follows the app's "Elastic scrolling" setting.
    pub fn set_elastic_scrolling(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.elastic_scrolling != on {
            self.elastic_scrolling = on;
            cx.notify();
        }
    }

    /// The ready-made prompts plugins offer now. With none, their button does not exist.
    pub fn set_plugin_prompts(&mut self, mut offered: Vec<PluginPrompts>, cx: &mut Context<Self>) {
        // An icon Zinc does not have would leave a gap.
        for prompt in offered.iter_mut().flat_map(|plugin| &mut plugin.prompts) {
            prompt.icon = prompt.icon.take().filter(|name| {
                let path = format!("icons/{name}.svg");
                matches!(cx.asset_source().load(&path), Ok(Some(_)))
            });
        }
        if self.plugin_prompts != offered {
            self.prompts_gone |= offered.is_empty();
            self.plugin_prompts = offered;
            cx.notify();
        }
    }

    /// Adds a prompt to what the user is writing. Sending stays with the user.
    pub(crate) fn use_prompt(
        &mut self,
        plugin: &str,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .plugin_prompts
            .iter()
            .find(|p| p.plugin_id == plugin)
            .and_then(|p| p.prompts.iter().find(|p| p.id == prompt))
        else {
            return;
        };
        let mut text = self.composer.read(cx).text().to_string();
        if self.prompt_problem(prompt, text.len()).is_some() {
            return;
        }
        if !text.trim().is_empty() {
            text.push_str("\n\n");
        } else {
            text.clear();
        }
        text.push_str(&prompt.filled(&self.prompt_papers));
        self.fill_composer(text, cx);
        // To where the cursor is.
        self.composer_scroll.scroll_to_bottom();
        cx.defer_in(window, |this, window, cx| this.focus_composer(window, cx));
    }

    /// Why a prompt cannot be added to a message of `written` bytes.
    fn prompt_problem(&self, prompt: &PluginPrompt, written: usize) -> Option<zn_i18n::SharedText> {
        if prompt.needs_paper() && self.prompt_papers.count == 0 {
            Some(zn_i18n::t(zn_i18n::MsgId::ChatPromptNeedsPaper))
        } else if written + 2 + prompt.filled_len(&self.prompt_papers)
            > self.chat_limits.max_composer_bytes
        {
            Some(zn_i18n::t(zn_i18n::MsgId::ChatPromptTooLong))
        } else {
            None
        }
    }

    fn prompt_rows(&self, cx: &gpui::App) -> Vec<Row> {
        let written = self.composer.read(cx).text().len();
        let mut rows = Vec::new();
        for plugin in &self.plugin_prompts {
            rows.push(Row::Heading(zn_i18n::tf(
                zn_i18n::MsgId::ChatPromptPluginHeading,
                &[("name", zn_i18n::Arg::Text(&plugin.plugin_name))],
            )));
            rows.extend(plugin.prompts.iter().map(|prompt| {
                let problem = self.prompt_problem(prompt, written);
                let is_problem = problem.is_some();
                let note = problem
                    .map_or_else(|| prompt.preview(&self.prompt_papers), |p| p.to_string());
                Row::prompt(&plugin.plugin_id, prompt, note, is_problem)
            }));
        }
        rows
    }

    /// The paperclip's entries as rows, for a sidebar too narrow to give the prompts a button.
    fn attach_rows(&self) -> Vec<Row> {
        let selected = self.selected_item_count.max(self.context.selected_items.len());
        let row = |key: &str, label: zn_i18n::MsgId, icon, disabled, event| {
            Row::action(
                "attach",
                key,
                zn_i18n::t(label).to_string(),
                Icon::new(icon),
                false,
                disabled,
                event,
            )
        };
        let mut rows = vec![
            Row::Heading(zn_i18n::t(zn_i18n::MsgId::ChatAddToMessage).to_string()),
            row(
                "files",
                zn_i18n::MsgId::ChatAttachFilesOrImages,
                IconName::File,
                false,
                ChatSidebarEvent::AttachFiles,
            ),
            row(
                "selected",
                zn_i18n::MsgId::ChatAttachSelectedPapers,
                IconName::FileText,
                selected == 0,
                ChatSidebarEvent::AttachSelectedPapers,
            ),
        ];
        if self.active_collection_name.is_some() {
            let event = ChatSidebarEvent::AttachCollection;
            rows.push(row(
                "collection",
                zn_i18n::MsgId::ChatAttachThisCollection,
                IconName::Folder,
                false,
                event,
            ));
        }
        rows
    }

    /// Test hook: the scroll position of the pending-change details.
    pub fn change_details_scroll_for_test(&self) -> ScrollHandle {
        self.change_details_scroll.clone()
    }

    /// Test hook: the stretch of the conversation, settings, assistant list and catalog.
    pub fn elastic_areas_for_test(&self) -> [ElasticScroll; 4] {
        [
            self.transcript_elastic.clone(),
            self.settings_elastic.clone(),
            self.choose_elastic.clone(),
            self.catalog_elastic.clone(),
        ]
    }

    pub fn set_settings_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.settings_elastic.reset();
        self.scope_menu_open = false;
        self.proposals_open = false;
        self.past_open = false;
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
        self.past_open = false;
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
    }

    pub fn active_turn(&self) -> Option<&ActiveTurnState> {
        self.active_turn.as_ref()
    }

    pub fn is_turn_timer_running(&self) -> bool {
        self.turn_timer_task.is_some()
    }

    pub fn is_waiting_for_approval(&self) -> bool {
        self.active_turn.is_some() && !self.pending_changes.is_empty()
    }

    /// What the running question needs from the user before it can go on.
    fn waiting_for_user(&self) -> Option<SharedString> {
        if self.is_waiting_for_approval() {
            Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatWaitApproval))
        } else if self.active_turn.is_some() && self.question.is_some() {
            Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatWaitingForAnswer))
        } else if self.sign_in.is_some() && self.should_show_working_row() {
            Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatWaitSignIn))
        } else {
            None
        }
    }

    pub fn connecting_with_question(&self) -> bool {
        matches!(self.connection, AgentConnectionState::Connecting)
            && (self.active_turn.is_some()
                || self.messages.iter().any(|m| matches!(m.role, ChatRole::User)))
    }

    pub fn should_show_working_row(&self) -> bool {
        self.active_turn.is_some() || self.connecting_with_question()
    }

    /// Current working indicator text (with elapsed time after 2s), or `None` when idle.
    pub fn working_status_text(&self, cx: &gpui::App) -> Option<String> {
        if let Some(wait) = self.waiting_for_user() {
            return Some(wait.to_string());
        }
        let base = if self.connecting_with_question() {
            let name = self
                .selected_agent()
                .map(|a| sanitize_display_text(&a.display_name, 48, false))
                .unwrap_or_else(|| "assistant".to_owned());
            zn_ui_theme::tr_args(
                zn_i18n::MsgId::ChatConnectingTo,
                &[("name", name.as_str())],
            )
            .to_string()
        } else if let Some(turn) = &self.active_turn {
            // The running card right above already names the tool.
            let on_card = matches!(turn.phase, TurnPhase::WaitingTool { .. })
                && self.messages.last().is_some_and(
                    |row| matches!(row.tool_calls.as_slice(), [tc] if !tc.done && !tc.failed),
                );
            if on_card {
                zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusWorking).to_string()
            } else {
                turn_phase_label(&turn.phase)
            }
        } else {
            return None;
        };
        let elapsed_suffix = self
            .turn_started
            .as_ref()
            .filter(|(tid, _)| self.active_turn.as_ref().is_some_and(|t| t.turn_id == *tid))
            .and_then(|(_, started)| format_elapsed(started.elapsed(cx)));
        match elapsed_suffix {
            Some(el) => Some(format!("{base} {el}")),
            None => Some(base),
        }
    }

    fn sync_turn_timer(&mut self, cx: &mut Context<Self>) {
        if let Some(turn) = &self.active_turn {
            let same_turn = self
                .turn_started
                .as_ref()
                .is_some_and(|(tid, _)| tid == &turn.turn_id);
            if !same_turn {
                self.turn_started = Some((turn.turn_id.clone(), TurnTimestamp::now(cx)));
            }
            if self.waiting_for_user().is_none() {
                if self.turn_timer_task.is_none() {
                    let task = cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_secs(1))
                                .await;
                            let keep = this
                                .update(cx, |view, cx| {
                                    if view.active_turn.is_none()
                                        || view.waiting_for_user().is_some()
                                    {
                                        view.turn_timer_task = None;
                                        return false;
                                    }
                                    cx.notify();
                                    true
                                })
                                .unwrap_or(false);
                            if !keep {
                                break;
                            }
                        }
                    });
                    self.turn_timer_task = Some(task);
                }
            } else {
                // Waiting for the user: stop waking up every second.
                self.turn_timer_task = None;
            }
        } else {
            self.turn_started = None;
            self.turn_timer_task = None;
        }
    }

    pub fn pending_changes(&self) -> &[PendingChangeView] {
        &self.pending_changes
    }

    /// The id of the question whose card is shown.
    pub fn shown_question(&self, cx: &gpui::App) -> Option<u64> {
        self.question.as_ref().map(|(card, _)| card.read(cx).id())
    }

    /// Keep the card of the oldest question, or make the card of the next one.
    fn sync_question(
        &mut self,
        questions: Vec<PendingQuestionView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waiting = questions.len().saturating_sub(1);
        let asker = match &self.connection {
            AgentConnectionState::Connected { agent_name, .. } => Some(agent_name.as_str()),
            _ => self.selected_agent().map(|a| a.display_name.as_str()),
        };
        let asker: Option<SharedString> =
            asker.map(|name| sanitize_display_text(name, 48, false).into());
        let next = questions.into_iter().next();
        let next_id = next.as_ref().map(|q| q.id);
        let had_focus = self
            .question
            .as_ref()
            .is_some_and(|(card, _)| card.read(cx).has_focus(window, cx));
        if self.shown_question(cx) != next_id {
            self.question = next.map(|view| {
                let id = view.id;
                let card = cx.new(|cx| QuestionCard::new(view, window, cx));
                let subscription = cx.subscribe(&card, move |this, _, reply, cx| {
                    this.emit_event(ChatSidebarEvent::AnswerQuestion {
                        id,
                        reply: reply.clone(),
                    });
                    cx.notify();
                });
                (card, subscription)
            });
            // The keys stay in the chat when the focused card goes.
            if had_focus {
                let focus = match &self.question {
                    Some((card, _)) => card.read(cx).focus_handle(),
                    None => self.pane_focus.clone(),
                };
                window.focus(&focus, cx);
            }
        }
        if let Some((card, _)) = &self.question {
            card.update(cx, |card, cx| {
                if let Some(asker) = asker {
                    card.asker = asker;
                }
                card.waiting = waiting;
                cx.notify();
            });
        }
    }

    fn render_question(&self) -> gpui::AnyElement {
        let Some((card, _)) = &self.question else {
            return div().into_any_element();
        };
        div()
            .id("sidebar-question-section")
            .flex_shrink(1.)
            .min_h(px(0.))
            .px(px(8.))
            .pb(px(6.))
            .child(card.clone())
            .into_any_element()
    }

    pub fn answered_change(&self, id: &str) -> Option<bool> {
        self.pending_change_answers.get(id).copied()
    }

    /// Whether the chat shows a question that only the user may answer.
    pub fn waits_for_answer(&self) -> bool {
        self.proposals_open
            || !(self.pending_permissions.is_empty()
                && self.pending_changes.is_empty()
                && self.question.is_none())
    }

    /// Starts the wait of the approvals again when other ones show. Call it before they are drawn.
    fn follow_approvals(&mut self, window: &Window, cx: &mut Context<Self>) {
        let permissions = self.pending_permissions.iter().map(|p| p.request_id.to_string());
        let changes = self
            .pending_changes
            .iter()
            .filter(|c| !self.pending_change_answers.contains_key(&c.id))
            .map(|c| c.id.clone());
        let shown: Vec<String> = permissions.chain(changes).collect();
        if self.approvals != shown {
            self.approvals = shown;
            self.arming.reset();
        }
        if self.approvals.is_empty() {
            self.approvals_at = None;
        } else {
            self.arming.follow(|view| &mut view.arming, window, cx);
        }
    }

    /// The approvals were drawn at `bounds`. A click may have been meant for what was there before.
    fn approvals_drawn(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let moved = self.approvals_at.replace(bounds).is_some_and(|before| before != bounds);
        if moved && !self.approvals.is_empty() {
            self.arming.restart(|view| &mut view.arming, cx);
        }
    }

    /// Somebody types: neither the next key nor a click may give an approval.
    fn key_pressed(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if self.approvals.is_empty() || !Arming::is_text(key) {
            return;
        }
        self.arming.restart(|view| &mut view.arming, cx);
        if self.approvals_focus.contains_focused(window, cx) {
            self.focus_composer(window, cx);
        }
    }

    /// Records the user's answer for a pending change and emits `AnswerChange`.
    /// Never overwrites an already-recorded answer for the same id. A yes counts only once the
    /// question has been on screen for a moment (see [`Arming`]).
    pub fn answer_change(&mut self, id: &str, allow: bool, cx: &mut Context<Self>) -> bool {
        if !self.pending_changes.iter().any(|c| c.id == id) {
            return false;
        }
        if self.pending_change_answers.contains_key(id) || (allow && !self.arming.armed()) {
            return false;
        }
        self.pending_change_answers.insert(id.to_owned(), allow);
        self.emit_event(ChatSidebarEvent::AnswerChange {
            id: id.to_owned(),
            allow,
        });
        cx.notify();
        true
    }

    /// Allows every unanswered pending change when none in the batch is destructive.
    /// Returns the number of `AnswerChange` events emitted.
    pub fn answer_all_changes_allow(&mut self, cx: &mut Context<Self>) -> usize {
        if self.pending_changes.iter().any(|c| c.destructive || c.alone) || !self.arming.armed() {
            return 0;
        }
        let ids: Vec<String> = self
            .pending_changes
            .iter()
            .filter(|c| !self.pending_change_answers.contains_key(&c.id))
            .map(|c| c.id.clone())
            .collect();
        for id in &ids {
            self.pending_change_answers.insert(id.clone(), true);
            self.emit_event(ChatSidebarEvent::AnswerChange {
                id: id.clone(),
                allow: true,
            });
        }
        if !ids.is_empty() {
            cx.notify();
        }
        ids.len()
    }

    pub fn catalog(&self) -> Option<&CatalogView> {
        self.catalog.as_ref()
    }

    pub fn catalog_search_input(&self) -> &Entity<TextInput> {
        &self.catalog_search_input
    }

    pub fn set_catalog_search(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        let q = query.into();
        self.catalog_search_input.update(cx, |input, cx| {
            input.set_text(q, cx);
        });
        self.catalog_elastic.reset();
        self.catalog_scroll.scroll_to_item(0);
        cx.notify();
    }

    pub fn sign_in(&self) -> Option<&SignInView> {
        self.sign_in.as_ref()
    }

    pub fn context_chips(&self) -> &[ContextChipView] {
        &self.context_chips
    }

    pub fn dismiss_chip(&mut self, id: &str, cx: &mut Context<Self>) {
        self.emit_event(ChatSidebarEvent::DismissChip { id: id.to_owned() });
        cx.notify();
    }

    /// Shows or hides the sidebar's drop outline (for host-handled drops such as papers).
    pub fn set_drop_highlight(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.drop_highlight != active {
            self.drop_highlight = active;
            cx.notify();
        }
    }

    pub fn is_drop_highlighted(&self) -> bool {
        self.drop_highlight
    }

    pub fn transcript_list(&self) -> &ListState {
        &self.transcript_list
    }

    pub fn is_transcript_scrolled_away(&self) -> bool {
        !self.transcript_list.is_following_tail()
            && self.transcript_list.is_scrolled_to_end() != Some(true)
    }

    /// The pane's own focus, for the host to tell whether keys belong to the chat.
    pub fn pane_focus(&self) -> &FocusHandle {
        &self.pane_focus
    }

    fn text_field_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        [
            &self.composer,
            &self.catalog_search_input,
            &self.past_search,
            &self.custom_name_input,
            &self.custom_exe_input,
            &self.custom_args_input,
            &self.search_folder_input,
        ]
        .iter()
        .any(|input| input.read(cx).focus().is_focused(window))
            || self
                .question
                .as_ref()
                .is_some_and(|(card, _)| card.read(cx).text_focused(window, cx))
    }

    /// Whether the list of assistants shows: the first time, when there is none to use, and after
    /// a failed connection. Otherwise a question goes to the chosen assistant, connected or not.
    fn choosing_assistant(&self) -> bool {
        if !self.messages.is_empty() {
            return false;
        }
        let selected = self.selected_agent_id.as_deref();
        // The search for assistants may still run.
        let usable = selected.is_some()
            && self.trust_warning.can_send_to_agent(selected)
            && (self.agents.is_empty()
                || self.selected_agent().is_some_and(AgentDescriptor::is_selectable));
        match self.connection {
            AgentConnectionState::Connected { .. } => false,
            AgentConnectionState::Error { .. } => true,
            _ => !usable || self.addon_setup.is_some(),
        }
    }

    /// The page open over the conversation, or in its place.
    fn open_page(&self) -> Option<ScrollHandle> {
        let choosing = self.controller_attached
            && self.ai_chat_enabled
            && self.choosing_assistant()
            && !self.should_show_working_row();
        if self.catalog.is_some() {
            Some(self.catalog_scroll.clone())
        } else if self.past_open {
            Some(self.past_scroll.0.borrow().base_handle.clone())
        } else if self.settings_open {
            Some(self.settings_scroll.clone())
        } else if self.proposals_open {
            Some(self.proposals_scroll.clone())
        } else {
            choosing.then(|| self.choose_scroll.clone())
        }
    }

    /// Escape closes the open page or menu. In the message box it keeps the focus the first time,
    /// and a second one right after moves it to the pane. It never touches the typed text.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed = if self.catalog.is_some() {
            self.emit_event(ChatSidebarEvent::CloseCatalog);
            true
        } else if self.past_open {
            self.set_past_open(false, window, cx);
            true
        } else if self.scope_menu_open {
            self.set_scope_menu_open(false, cx);
            true
        } else if self.proposals_open {
            self.set_proposals_open(false, cx);
            true
        } else if self.settings_open {
            self.set_settings_open(false, cx);
            true
        } else {
            false
        };
        let composer = self.composer.read(cx);
        if !composer.focus().is_focused(window) {
            window.focus(&self.pane_focus, cx);
            return;
        }
        let now = (composer.selection(), composer.text().to_string());
        if !closed && self.escape_armed.as_ref() == Some(&now) {
            self.escape_armed = None;
            window.focus(&self.pane_focus, cx);
        } else {
            self.escape_armed = Some(now);
        }
    }

    /// Keys nothing inside the pane used. What is used or swallowed here does not reach the app.
    fn handle_pane_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        // Keys with Ctrl or Cmd are the app's to sort out.
        if mods.control || mods.platform || mods.alt {
            return;
        }
        if key == "escape" {
            self.escape(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let in_field = self.text_field_focused(window, cx);
        let in_composer = self.composer.read(cx).focus().is_focused(window);
        // On a focused button, Space presses the button.
        let on_control = window.focused(cx).is_some_and(|focus| focus.tab_stop);
        if let Some(page) = self.open_page() {
            // A one-line field of the page keeps the keys that move in its text.
            let scrolls = match key {
                "pageup" | "pagedown" => !in_composer,
                "up" | "down" | "home" | "end" => !in_field,
                "space" => !in_field && !on_control,
                _ => false,
            };
            if scrolls {
                scroll_page(&page, key, mods.shift);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        // A text field takes its text after this: stopping here would eat the character.
        if in_field {
            return;
        }
        cx.stop_propagation();
        if self.catalog.is_some() || self.past_open || self.settings_open || self.proposals_open {
            return;
        }
        let page = self.transcript_list.viewport_bounds().size.height * 0.9;
        match key {
            "up" => self.transcript_list.scroll_by(px(-40.)),
            "down" => self.transcript_list.scroll_by(px(40.)),
            "pageup" => self.transcript_list.scroll_by(-page),
            "pagedown" => self.transcript_list.scroll_by(page),
            "home" => self.transcript_list.scroll_to(ListOffset::default()),
            "end" => self.jump_to_latest(cx),
            "space" if !on_control => self
                .transcript_list
                .scroll_by(if mods.shift { -page } else { page }),
            _ => {
                let Some(text) = event.keystroke.key_char.as_deref() else {
                    return;
                };
                if key == "space" || text.chars().any(char::is_control) {
                    return;
                }
                let focus = self.composer.read(cx).focus().clone();
                window.focus(&focus, cx);
                self.composer.update(cx, |input, cx| {
                    input.replace_text_in_range(None, text, window, cx);
                });
            }
        }
        cx.notify();
    }

    pub fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.transcript_elastic.reset();
        self.transcript_list.scroll_to_end();
        cx.notify();
    }

    fn sync_transcript_list_count(&mut self, cx: &mut Context<Self>) {
        let desired = self.messages.len() + usize::from(self.should_show_working_row());
        if desired == self.transcript_list_count {
            return;
        }
        let prev = self.transcript_list_count;
        if desired > prev {
            while self.row_focus.len() < desired {
                self.row_focus.push(cx.focus_handle());
            }
            self.transcript_list.splice_focusable(
                prev..prev,
                self.row_focus[prev..desired].iter().cloned().map(Some),
            );
        } else {
            self.transcript_list.splice(desired..prev, 0);
        }
        self.transcript_list_count = desired;
        if desired == 0 {
            self.transcript_elastic.reset();
            self.transcript_list.set_follow_mode(FollowMode::Tail);
        }
    }

    /// Emits `AttachPaths` for external files dropped on the sidebar.
    pub fn handle_external_paths_drop(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> bool {
        if paths.is_empty() {
            return false;
        }
        self.emit_event(ChatSidebarEvent::AttachPaths { paths });
        cx.notify();
        true
    }

    /// Handles clipboard paste: text is left to `TextInput` (returns `false`);
    /// an image with no text is written to `paste_dir` and emitted via `AttachPaths`
    /// (returns `true`). Without `paste_dir`, image paste is ignored (`false`).
    pub fn handle_clipboard_paste(
        &mut self,
        item: Option<ClipboardItem>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = item else {
            return false;
        };
        if item.text().is_some_and(|t| !t.is_empty()) {
            return false;
        }
        let Some(image) = item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(img) => Some(img.clone()),
            _ => None,
        }) else {
            return false;
        };
        let Some(dir) = self.paste_dir.clone() else {
            return false;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if std::fs::create_dir_all(&dir).is_err() {
                return false;
            }
            let ext = match image.format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpg",
                ImageFormat::Webp => "webp",
                ImageFormat::Gif => "gif",
                ImageFormat::Bmp => "bmp",
                ImageFormat::Tiff => "tiff",
                ImageFormat::Svg => "svg",
                ImageFormat::Ico => "ico",
                ImageFormat::Pnm => "pnm",
            };
            let seq = self.next_paste_seq;
            self.next_paste_seq = self.next_paste_seq.saturating_add(1);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let filename = format!("pasted-{stamp}-{seq}.{ext}");
            let path = dir.join(filename);
            if std::fs::write(&path, &image.bytes).is_err() {
                return false;
            }
            self.emit_event(ChatSidebarEvent::AttachPaths { paths: vec![path] });
            cx.notify();
            true
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (dir, image, cx);
            false
        }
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
        let mut items = vec![
            "What are the main themes in my library?",
            "Which papers disagree with each other?",
            "What have I added recently?",
        ];
        if self
            .context_chips
            .iter()
            .any(|chip| chip.kind == ContextChipKind::OpenPdf)
        {
            items.push("Summarise the open PDF");
        }
        items
    }

    fn suggestion_prompts_tr(&self) -> Vec<SharedString> {
        let mut items = vec![
            zn_ui_theme::tr(zn_i18n::MsgId::ChatStarterMainThemes),
            zn_ui_theme::tr(zn_i18n::MsgId::ChatStarterDisagree),
            zn_ui_theme::tr(zn_i18n::MsgId::ChatStarterRecent),
        ];
        if self
            .context_chips
            .iter()
            .any(|chip| chip.kind == ContextChipKind::OpenPdf)
        {
            items.push(zn_ui_theme::tr(zn_i18n::MsgId::ChatStarterSummarisePdf));
        }
        items
    }

    pub fn drain_events(&self) -> Vec<ChatControllerEnvelope> {
        let mut guard = self.queued_events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Shows which answer is being read aloud.
    pub fn set_answer_speech(
        &mut self,
        speaking: Option<(&str, AnswerSpeech)>,
        cx: &mut Context<Self>,
    ) {
        let next = speaking.map(|(id, state)| (SharedString::from(id.to_owned()), state));
        if self.speaking != next {
            self.speaking = next;
            cx.notify();
        }
    }

    /// The answer being read aloud.
    pub fn answer_speech(&self) -> Option<(&str, &AnswerSpeech)> {
        self.speaking.as_ref().map(|(id, state)| (id.as_ref(), state))
    }

    /// Shows the chosen voice for answers; `server_ready` says whether the user's speech server
    /// is set up in Settings.
    pub fn set_answer_voice(
        &mut self,
        voice: AnswerVoice,
        server_ready: bool,
        cx: &mut Context<Self>,
    ) {
        if self.answer_voice != (voice, server_ready) {
            self.answer_voice = (voice, server_ready);
            cx.notify();
        }
    }

    /// Whether the transcript holds the message `id`.
    pub fn has_message(&self, id: &str) -> bool {
        self.message_index.contains_key(id)
    }

    /// The written answer `id`, `None` when it is not in the chat.
    pub fn answer_markdown(&self, id: &str) -> Option<&str> {
        let row = self.messages.get(*self.message_index.get(id)?)?;
        matches!(row.role, ChatRole::Assistant).then_some(row.markdown.as_str())
    }

    /// The finished answer `id` as text for a voice, `None` when it is not in the chat.
    pub fn spoken_answer(&self, id: &str, options: &zn_speech::SpeechOptions) -> Option<Vec<String>> {
        let row = self.messages.get(*self.message_index.get(id)?)?;
        matches!(row.role, ChatRole::Assistant)
            .then(|| crate::speech::spoken_answer(&row.parsed, options))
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        snapshot.validate(&self.chat_limits, &self.sidebar_limits)?;

        let was_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let now_connected = matches!(snapshot.connection, AgentConnectionState::Connected { .. });
        let was_catalog_open = self.catalog.is_some();

        let trusted_changed = *self.trusted_citations != snapshot.trusted_citations;
        let next_trusted = if trusted_changed {
            Arc::new(snapshot.trusted_citations)
        } else {
            self.trusted_citations.clone()
        };

        let mut new_messages = Vec::with_capacity(snapshot.messages.len());
        let mut new_index = HashMap::with_capacity(snapshot.messages.len());
        for (ix, msg) in snapshot.messages.into_iter().enumerate() {
            let parsed = if matches!(msg.role, ChatRole::Assistant) {
                let reused = (!trusted_changed)
                    .then(|| {
                        self.message_index
                            .get(&msg.id)
                            .and_then(|&old_ix| self.messages.get(old_ix))
                            .filter(|old| old.role == msg.role && old.markdown == msg.markdown)
                            .map(|old| old.parsed.clone())
                    })
                    .flatten();
                match reused {
                    Some(cached) => cached,
                    None => {
                        self.parse_count = self.parse_count.saturating_add(1);
                        Arc::new(parse_safe_markdown_ast(
                            &msg.markdown,
                            &next_trusted,
                            &self.blocked_images,
                        ))
                    }
                }
            } else {
                Arc::new(Vec::new())
            };
            new_index.insert(msg.id.clone(), ix);
            new_messages.push(SidebarMessageRow {
                id: msg.id.into(),
                role: msg.role,
                status: msg.status,
                markdown: msg.markdown,
                parsed,
                tool_calls: msg.tool_calls,
                quotes: msg.quotes,
            });
        }

        // Remember any catalog entries marked Added so Settings can offer Remove.
        if let Some(CatalogView::Ready { entries }) = &snapshot.catalog {
            for e in entries {
                if matches!(e.state, CatalogEntryState::Added) {
                    self.catalog_added_ids.insert(e.id.clone());
                }
            }
        }

        // Preserve answers and "Show more" expansion for changes still present with the same id.
        let live_change_ids: BTreeSet<&str> = snapshot
            .pending_changes
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        self.pending_change_answers
            .retain(|id, _| live_change_ids.contains(id.as_str()));
        self.expanded_change_details
            .retain(|(id, _)| live_change_ids.contains(id.as_str()));

        // Clear remove confirmation if the agent is no longer listed.
        if let Some(confirm_id) = self.confirm_remove_agent_id.as_deref()
            && !snapshot.agents.iter().any(|a| a.id == confirm_id)
        {
            self.confirm_remove_agent_id = None;
        }

        self.rev = snapshot.rev;
        self.controller_attached = snapshot.controller_attached;
        self.ai_chat_enabled = snapshot.ai_chat_enabled;
        self.agents = snapshot.agents;
        self.selected_agent_id = snapshot.selected_agent_id;
        self.config_options = snapshot.config_options;
        self.helper_options = snapshot.helper_options;
        // A change can remove an option whose menu is open: the keys go back to the message box.
        if self.menu_focus.is_focused(window)
            && let Some(open) = self.open_menu.borrow().as_deref()
            && open != PROMPT_MENU
            && !self
                .config_options
                .iter()
                .chain(&self.helper_options)
                .any(|o| o.id == open)
        {
            self.focus_composer(window, cx);
        }
        self.asks_first = snapshot.asks_first;
        self.pending_permissions = snapshot.pending_permissions;
        self.pending_changes = snapshot.pending_changes;
        let pending_questions = snapshot.pending_questions;
        self.queued = snapshot.queued;
        self.take_past_chats(snapshot.past_chats, cx);
        self.context_chips = snapshot.context_chips;
        self.prompt_papers = snapshot.prompt_papers;
        self.catalog = snapshot.catalog;
        self.sign_in = snapshot.sign_in;
        self.custom_agent_summary = snapshot.custom_agent_summary;
        if snapshot.search_folders.len() > self.search_folders.len() {
            self.search_folder_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
        self.search_folders = snapshot.search_folders;
        self.search_folder_problem = snapshot.search_folder_problem;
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
        if asks_now {
            if self.catalog.is_some() {
                if let Some(ix) = self.catalog_addon_row_index(cx) {
                    self.catalog_elastic.reset();
                    self.catalog_scroll.scroll_to_item(ix);
                }
            } else if let Some(ix) = self.addon_row_index() {
                // The question ends in two buttons that can be below the visible part.
                self.choose_elastic.reset();
                self.choose_scroll.scroll_to_item(ix);
            }
        }
        if !was_catalog_open && self.catalog.is_some() {
            self.catalog_elastic.reset();
            self.settings_open = false;
            self.scope_menu_open = false;
            self.proposals_open = false;
            self.custom_form_open = false;
            let handle = self.catalog_search_input.read(cx).focus().clone();
            window.focus(&handle, cx);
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
        self.trusted_citations = next_trusted;
        self.citation_previews = Arc::new(snapshot.citation_previews);
        self.sources = snapshot.sources;
        self.proposals = snapshot.proposals;
        self.status_banner = snapshot.status_banner;
        self.messages = new_messages;
        self.message_index = new_index;
        self.sync_question(pending_questions, window, cx);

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

        self.sync_turn_timer(cx);
        self.sync_transcript_list_count(cx);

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
        if *self.trusted_citations == trusted {
            return;
        }
        self.trusted_citations = Arc::new(trusted);
        for row in &mut self.messages {
            if matches!(row.role, ChatRole::Assistant) {
                self.parse_count = self.parse_count.saturating_add(1);
                row.parsed = Arc::new(parse_safe_markdown_ast(
                    &row.markdown,
                    &self.trusted_citations,
                    &self.blocked_images,
                ));
            }
        }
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
        let parsed = if matches!(spec.role, ChatRole::Assistant) {
            self.parse_count = self.parse_count.saturating_add(1);
            Arc::new(parse_safe_markdown_ast(
                &spec.markdown,
                &self.trusted_citations,
                &self.blocked_images,
            ))
        } else {
            Arc::new(Vec::new())
        };
        self.message_index.insert(spec.id.clone(), idx);
        self.messages.push(SidebarMessageRow {
            id: spec.id.into(),
            role: spec.role,
            status: spec.status,
            markdown: spec.markdown,
            parsed,
            tool_calls: spec.tool_calls,
            quotes: spec.quotes,
        });
        self.rev = self.rev.saturating_add(1);
        self.sync_transcript_list_count(cx);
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
        if matches!(row.role, ChatRole::Assistant) {
            row.parsed = Arc::new(parse_safe_markdown_ast(
                &row.markdown,
                &self.trusted_citations,
                &self.blocked_images,
            ));
            self.parse_count = self.parse_count.saturating_add(1);
        }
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
        self.sync_turn_timer(cx);
        self.sync_transcript_list_count(cx);
        self.rev = self.rev.saturating_add(1);
        cx.notify();
    }

    /// Validates and emits `SubmitPrompt` without fabricating a user message.
    /// The controller connects first when needed, and sends the prompt once it is connected.
    /// While the assistant answers, the prompt waits in a queue.
    pub fn submit_composer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<ChatControllerEnvelope>, ChatPolicyError> {
        if !self.controller_attached
            || !self.ai_chat_enabled
            || self.selected_agent_id.is_none()
        {
            return Err(ChatPolicyError::ComposerDisabled);
        }
        if self.is_trust_gate_blocking() {
            return Err(ChatPolicyError::TrustNotAcknowledged);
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
            model_id: self.current_model(),
            include_context: self.context.include_in_prompt,
            quotes,
        });
        self.composer.update(cx, |input, cx| {
            input.set_text("", cx);
        });
        cx.notify();
        Ok(Some(env))
    }

    /// The questions that wait for the assistant, each with a button to send it now.
    fn render_queue(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.queued.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let (colors, text_xs) = (theme.colors.clone(), theme.text_size(TextSize::Xs));
        let waiting = zn_ui_theme::tr(zn_i18n::MsgId::ChatQueued);
        let rows = self.queued.iter().enumerate().map(|(ix, question)| {
            let on = |event: ChatSidebarEvent| {
                let view = cx.entity().downgrade();
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                    let _ = view.update(cx, |this, _| this.emit_event(event.clone()));
                }
            };
            let text = sanitize_display_text(&question.text, 400, true);
            div()
                .id(SharedString::from(format!("queued-{ix}")))
                .w_full()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(Icon::new(IconName::Clock).size(IconSize::Xs).color(colors.fg_muted))
                .child(
                    div()
                        .id(SharedString::from(format!("queued-text-{ix}")))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(text_xs)
                        .text_color(colors.fg_muted)
                        .tooltip(Tooltip::text(format!("{waiting}: {text}")))
                        .child(text.replace('\n', " ")),
                )
                .child(div().flex_none().debug_selector(move || format!("queued-send-{ix}")).child(
                    Button::new(
                        SharedString::from(format!("queued-send-{ix}")),
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatSendNow),
                    )
                    .variant(ButtonVariant::Link)
                    .size(ControlSize::Sm)
                    .on_click(on(ChatSidebarEvent::SendQueued { id: question.id.clone() })),
                ))
                .child(div().flex_none().debug_selector(move || format!("queued-rm-{ix}")).child(
                    IconButton::new(SharedString::from(format!("queued-rm-{ix}")), IconName::X)
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove))
                        .on_click(on(ChatSidebarEvent::RemoveQueued { id: question.id.clone() })),
                ))
        });
        let list = div()
            .id("sidebar-queue")
            .w_full()
            .max_h(px(84.))
            .track_scroll(&self.queue_scroll)
            .overflow_y_scroll()
            .pr(px(10.))
            .children(rows.collect::<Vec<_>>());
        let scrollbar = render_list_scrollbar(
            "sidebar-queue-sb",
            ScrollTarget::from(&self.queue_scroll),
            window,
            cx,
        );
        Some(div().relative().w_full().group(LIST_GROUP).child(list).child(scrollbar))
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

    fn current_model(&self) -> Option<String> {
        self.config_options
            .iter()
            .find(|o| o.category.as_deref() == Some("model"))
            .and_then(|o| match &o.kind {
                DynamicConfigKindView::Select { current_value, .. } => Some(current_value.clone()),
                DynamicConfigKindView::Boolean { .. } => None,
            })
    }

    fn assistant_name(&self) -> &str {
        self.selected_agent()
            .map(|a| a.display_name.as_str())
            .unwrap_or("Assistant")
    }

    fn compact_assistant_label(&self) -> SharedString {
        let width_f32: f32 = self.sidebar_width.into();
        let max_chars = if width_f32 < 310. {
            6
        } else if width_f32 < 390. {
            11
        } else if width_f32 < 480. {
            14
        } else {
            18
        };
        shorten_label(self.assistant_name(), max_chars).into()
    }

    /// What is left of the row under the message box beside so many icon buttons.
    fn spare_width(&self, buttons: usize) -> f32 {
        const PADDING: f32 = 34.;
        /// With its gap.
        const BUTTON: f32 = 28.;
        let asks = if self.asks_first { 20. } else { 0. };
        f32::from(self.sidebar_width) - PADDING - buttons as f32 * BUTTON - asks
    }

    /// Whether the prompts can have a button beside those of `menus`. Where they cannot, they are
    /// in the paperclip's menu.
    fn prompt_button_fits(&self, menus: &[Vec<DynamicConfigOptionView>], has_model: bool) -> bool {
        /// "Model" with its arrow, while there is no list of models.
        const NO_MODEL: f32 = 72.;
        const ARROW: f32 = 18.;
        let mut need = if has_model { 0. } else { NO_MODEL };
        if menus.is_empty() {
            need += letters_width(&self.compact_assistant_label()) + ARROW;
        } else if menus.iter().any(|menu| menu[0].category.as_deref() == Some("mode")) {
            need += MIN_MODE_WIDTH;
        }
        self.spare_width(5 + menus.len()) >= need
    }

    /// What fits under the message box beside the icons: the room of each button's value, the
    /// assistant's name, and the words of "Asks first". Values go before icons, and the mode's
    /// value stays.
    fn fit_row(&self, menus: &[Vec<DynamicConfigOptionView>], more_buttons: usize) -> RowFit {
        let text = letters_width;
        let buttons = 4 + menus.len() + more_buttons;
        let mut spare = self.spare_width(buttons);
        let mut labels = vec![None; menus.len()];
        let mut take = |category: &str, spare: &mut f32| {
            for (menu, label) in menus.iter().zip(&mut labels) {
                if menu[0].category.as_deref() != Some(category) {
                    continue;
                }
                let want = text(&current_label(&menu[0]));
                if category == "mode" {
                    *label = Some(px(want.min(spare.max(MIN_MODE_WIDTH))));
                } else if want <= *spare {
                    *label = Some(px(want));
                } else {
                    continue;
                }
                *spare -= want.min(spare.max(0.));
            }
        };
        take("mode", &mut spare);
        take("thought_level", &mut spare);
        take("model", &mut spare);
        // The assistant's name has a chevron, and is cut rather than hidden while enough shows.
        let name = self.assistant_name();
        let room = ((spare - 22.) / LETTER).max(0.) as usize;
        let assistant = (room >= name.chars().count().min(8))
            .then(|| SharedString::from(shorten_label(name, room.min(18))));
        if let Some(assistant) = &assistant {
            spare -= text(assistant) + 18.;
        }
        RowFit {
            labels,
            assistant,
            asks_in_words: spare >= 66.,
        }
    }

    fn menu_host(&self, cx: &Context<Self>) -> Host {
        Host {
            focus: self.menu_focus.clone(),
            open: self.open_menu.clone(),
            view: cx.entity().downgrade(),
        }
    }

    /// An icon button whose menu has prompts of plugins, so that the keys come back when those go.
    fn icon_menu(
        &self,
        id: &'static str,
        name: SharedString,
        icon: Icon,
        rows: Vec<Row>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let title = name.to_string();
        let face = Face {
            id: id.into(),
            name,
            icon,
            label: None,
            chevron: false,
            warns: false,
            disabled: false,
        };
        dropdown(face, title, Some(PROMPT_MENU.into()), rows, self.menu_host(cx), cx)
    }

    fn assistant_rows(&self) -> Vec<Row> {
        let mut rows = Vec::with_capacity(self.agents.len() + 2);
        if !self.agents.is_empty() {
            rows.push(Row::Heading(zn_ui_theme::tr(zn_i18n::MsgId::ChatAssistantLabel).to_string()));
        }
        for agent in &self.agents {
            let suffix = if !agent.installed {
                zn_i18n::t(zn_i18n::MsgId::ChatSuffixNotInstalled)
            } else if !agent.acp_supported {
                zn_i18n::t(zn_i18n::MsgId::ChatSuffixNeedsAddon)
            } else {
                zn_i18n::SharedText::Static("")
            };
            rows.push(Row::action(
                "assistant",
                &agent.id,
                format!(
                    "{}{suffix}",
                    sanitize_display_text(&agent.display_name, 48, false)
                ),
                assistant_icon(Some(agent.kind)),
                self.selected_agent_id.as_deref() == Some(agent.id.as_str()),
                !agent.is_selectable(),
                ChatSidebarEvent::SelectAgent {
                    agent_id: agent.id.clone(),
                },
            ));
        }
        rows.push(Row::Heading(String::new()));
        rows.push(Row::action(
            "add",
            "assistant",
            zn_ui_theme::tr(zn_i18n::MsgId::ChatAddAssistantEllipsis).to_string(),
            Icon::new(IconName::Plus),
            false,
            false,
            ChatSidebarEvent::OpenCatalog,
        ));
        rows
    }

    fn option_menu(
        &self,
        id: String,
        options: Vec<DynamicConfigOptionView>,
        label_room: Option<Pixels>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        OptionMenu {
            id: id.into(),
            options,
            assistant: self.selected_agent().map(|a| a.kind),
            label_room,
            host: self.menu_host(cx),
        }
        .render(cx)
    }

    /// Not installed last. A row keeps its place when its setup finishes, so that nobody clicks
    /// another assistant by accident.
    fn agents_in_row_order(&self) -> Vec<&AgentDescriptor> {
        let mut ordered: Vec<&AgentDescriptor> = self.agents.iter().collect();
        ordered.sort_by_key(|a| !a.installed);
        ordered
    }

    /// Child of `choose_scroll` with the add-on being installed.
    fn addon_row_index(&self) -> Option<usize> {
        let setup = self.addon_setup.as_ref()?;
        let row = self
            .agents_in_row_order()
            .into_iter()
            .filter(|a| a.installed)
            .position(|a| a.id == setup.agent_id)?;
        Some(row + 1)
    }

    /// Child of `catalog_scroll` with the add-on being installed.
    fn catalog_addon_row_index(&self, cx: &gpui::App) -> Option<usize> {
        let setup = self.addon_setup.as_ref()?;
        let Some(CatalogView::Ready { entries }) = self.catalog.as_ref() else {
            return None;
        };
        let query = self.catalog_search_input.read(cx).text();
        let ordered = filter_and_sort_catalog_entries(entries, query);
        ordered.iter().position(|e| e.id == setup.agent_id)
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

    fn render_addon_setup_panel(
        &self,
        setup: AddonSetupView,
        display_name: &str,
        row_id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let weak_cancel = cx.entity().downgrade();
        let weak_confirm = cx.entity().downgrade();
        let weak_retry = cx.entity().downgrade();
        let weak_expand_files = cx.entity().downgrade();
        let aid_confirm = setup.agent_id.clone();
        let aid_retry = setup.agent_id.clone();
        let width_f32: f32 = self.sidebar_width.into();
        let path_chars = if width_f32 < 310. { 26 } else { 36 };
        match setup.phase {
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
                            Spinner::new(SharedString::from(format!("{row_id}-check-spin")))
                                .size(IconSize::Sm)
                                .color(colors.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatCheckingNeeded)),
                        ),
                )
                .child(
                    div().flex().flex_row().justify_end().child(
                        Button::new(
                            SharedString::from(format!("{row_id}-check-cancel")),
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_cancel.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::CancelAddonInstall);
                                cx.notify();
                            });
                        }),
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
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatRunsAddonHint)),
                                )
                            }),
                    );
                }
                let more_button = if hidden > 0 || (self.addon_list_expanded && items.len() > 6) {
                    let label = if hidden > 0 {
                        let hidden_s = hidden.to_string();
                        zn_ui_theme::tr_args(
                            zn_i18n::MsgId::ChatAddonAndMore,
                            &[("count", hidden_s.as_str())],
                        )
                    } else {
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatAddonShowFewer)
                    };
                    Some(
                        div().flex().flex_row().child(
                            Button::new(SharedString::from(format!("{row_id}-more-files")), label)
                                .variant(ButtonVariant::Link)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_expand_files.update(cx, |this, cx| {
                                        this.addon_list_expanded = !this.addon_list_expanded;
                                        cx.notify();
                                    });
                                }),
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
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatInstallAddonTitle,
                    &[("name", zn_i18n::Arg::Text(&display_name))],
                )),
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
                                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatFromHost,
                    &[("host", zn_i18n::Arg::Ltr(&host))],
                )),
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
                                    .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatTotalSize,
                    &[("total", zn_i18n::Arg::Ltr(&total_str))],
                )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("{row_id}-addon-folder")))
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAddonConsentNotice)),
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
                                    SharedString::from(format!("{row_id}-consent-cancel")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_cancel.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::CancelAddonInstall);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                // Never take initial keyboard focus here; sole emitter of ConfirmAddonInstall.
                                Button::new(
                                    SharedString::from(format!("{row_id}-consent-confirm")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::ChatDownloadAndInstall),
                                )
                                .variant(ButtonVariant::Primary)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_confirm.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::ConfirmAddonInstall {
                                            agent_id: aid_confirm.clone(),
                                        });
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .into_any_element()
            }
            AddonSetupPhase::Downloading {
                received_bytes,
                total_bytes,
            } => {
                let progress_text = format_download_progress(received_bytes, total_bytes);
                let bar = match total_bytes {
                    Some(t) if t > 0 => {
                        let ratio = (received_bytes as f64 / t as f64).clamp(0.0, 1.0);
                        ProgressBar::new(
                            SharedString::from(format!("{row_id}-dl-bar")),
                            ratio as f32,
                        )
                    }
                    _ => ProgressBar::indeterminate(SharedString::from(format!("{row_id}-dl-bar"))),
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
                                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_cancel.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::CancelAddonInstall);
                                        cx.notify();
                                    });
                                }),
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
                            Spinner::new(SharedString::from(format!("{row_id}-start-spin")))
                                .size(IconSize::Sm)
                                .color(colors.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatFilesCheckedStarting)),
                        ),
                )
                .child(
                    div().flex().flex_row().justify_end().child(
                        Button::new(
                            SharedString::from(format!("{row_id}-start-cancel")),
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_cancel.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::CancelAddonInstall);
                                cx.notify();
                            });
                        }),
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
                                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityClose),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_cancel.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::CancelAddonInstall);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("{row_id}-fail-retry")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityTryAgain),
                                )
                                .variant(ButtonVariant::Primary)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_retry.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::PrepareAddonInstall {
                                            agent_id: aid_retry.clone(),
                                        });
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_custom_command_form(&self, form_key: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let weak_cancel = cx.entity().downgrade();
        let weak_save = cx.entity().downgrade();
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
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityAdd),
                        )
                        .variant(ButtonVariant::Primary)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_save.update(cx, |this, cx| {
                                let name = this.custom_name_input.read(cx).text().trim().to_owned();
                                let exe = this.custom_exe_input.read(cx).text().trim().to_owned();
                                let args_raw =
                                    this.custom_args_input.read(cx).text().trim().to_owned();
                                if name.is_empty() || exe.is_empty() {
                                    return;
                                }
                                let args =
                                    args_raw.split_whitespace().map(str::to_owned).collect();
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
            )
            .into_any_element()
    }

    /// Adds one child per assistant to `list`, and then "Add assistant…".
    fn render_assistant_rows(
        &self,
        mut list: Stateful<Div>,
        cx: &mut Context<Self>,
        in_settings: bool,
    ) -> impl IntoElement + use<> {
        let (colors, radius_sm, radius_md, text_sm, text_xs) = {
            let theme = cx.theme();
            (
                theme.colors.clone(),
                theme.radius(Radius::Sm),
                theme.radius(Radius::Md),
                theme.text_size(TextSize::Sm),
                theme.text_size(TextSize::Xs),
            )
        };
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let is_connecting = matches!(self.connection, AgentConnectionState::Connecting);
        let selected_id = self.selected_agent_id.clone();

        for agent in self.agents_in_row_order() {
            if !in_settings && !agent.installed {
                // Keep the choose screen focused on assistants on this computer.
                continue;
            }
            let agent_id = agent.id.clone();
            let name = sanitize_display_text(&agent.display_name, 48, false);
            let is_this_selected = selected_id.as_deref() == Some(agent.id.as_str());
            let is_this_connected = is_connected && is_this_selected;
            let is_this_connecting = is_connecting && is_this_selected;
            let removable =
                in_settings && is_removable_catalog_agent(agent, &self.catalog_added_ids);
            let confirming_remove =
                removable && self.confirm_remove_agent_id.as_deref() == Some(agent.id.as_str());

            let programs = (in_settings && !agent.programs.is_empty()).then(|| {
                div()
                    .debug_selector({
                        let id = agent.id.clone();
                        move || format!("assistant-programs-{id}")
                    })
                    .text_size(text_xs)
                    .text_color(colors.fg_muted)
                    .children(
                        agent
                            .programs
                            .iter()
                            .map(|p| div().child(sanitize_display_text(p, 512, false))),
                    )
            });

            let remove_controls = if removable {
                let weak_rm = cx.entity().downgrade();
                let weak_cancel_rm = cx.entity().downgrade();
                let aid_rm = agent_id.clone();
                if confirming_remove {
                    Some(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                Button::new(
                                    SharedString::from(format!("agent-rm-cancel-{}", agent.id)),
                                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_cancel_rm.update(cx, |this, cx| {
                                        this.confirm_remove_agent_id = None;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("agent-rm-confirm-{}", agent.id)),
                                    zn_ui_theme::tr(zn_i18n::MsgId::ChatConfirmRemoveBtn),
                                )
                                .variant(ButtonVariant::Danger)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_rm.update(cx, |this, cx| {
                                        this.confirm_remove_agent_id = None;
                                        this.emit_event(ChatSidebarEvent::RemoveAgent {
                                            agent_id: aid_rm.clone(),
                                        });
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                } else {
                    Some(
                        div().flex_none().child(
                            Button::new(
                                SharedString::from(format!("agent-rm-{}", agent.id)),
                                zn_ui_theme::tr(zn_i18n::MsgId::SecurityRemove),
                            )
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = weak_rm.update(cx, |this, cx| {
                                    this.confirm_remove_agent_id = Some(aid_rm.clone());
                                    cx.notify();
                                });
                            }),
                        ),
                    )
                }
            } else {
                None
            };

            if agent.installed && agent.acp_supported {
                let row_id = SharedString::from(format!(
                    "assistant-row-{}-{}",
                    if in_settings { "s" } else { "e" },
                    agent.id
                ));
                let action = if in_settings && is_this_connected {
                    let weak_disc = cx.entity().downgrade();
                    Button::new(SharedString::from(format!("{row_id}-disc")), zn_ui_theme::tr(zn_i18n::MsgId::ChatDisconnect))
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
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatConnectingEllipsis),
                    )
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Sm)
                    .disabled(true)
                } else {
                    let weak_conn = cx.entity().downgrade();
                    let aid = agent_id.clone();
                    Button::new(SharedString::from(format!("{row_id}-conn")), zn_ui_theme::tr(zn_i18n::MsgId::ChromeConnectBtn))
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
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(radius_md)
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
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            assistant_icon(Some(agent.kind))
                                                .size(IconSize::Sm)
                                                .color(colors.fg),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(text_sm)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.fg)
                                                .child(name),
                                        ),
                                )
                                .child(
                                    div().flex().flex_row().child(
                                        Badge::new(zn_ui_theme::tr(if is_this_connected {
                                            zn_i18n::MsgId::ChatStatusConnected
                                        } else {
                                            zn_i18n::MsgId::ChromeAddIdReady
                                        }))
                                        .tone(Tone::Success)
                                        .dot(),
                                    ),
                                )
                                .children(programs),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.))
                                .when_some(remove_controls, |el, rm| el.child(rm))
                                .child(action),
                        ),
                );
            } else if agent.installed {
                let expanded =
                    in_settings && self.expanded_setup_agent_id.as_deref() == Some(agent.id.as_str());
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
                        zn_i18n::t(zn_i18n::MsgId::ChatAddonNeedsDesc).to_string()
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
                    .rounded(radius_md)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    // While choosing, "Set up" sits at the right as "Connect" does.
                    .when(!in_settings, |el| {
                        el.flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                    })
                    .child(
                        div()
                            .when(!in_settings, |el| el.flex_1().min_w_0())
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(text_sm)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.fg)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .child(Badge::new(zn_ui_theme::tr(zn_i18n::MsgId::ChatNeedsSetup)).tone(Tone::Warning)),
                            )
                            .when(in_settings, |el| {
                                el.child(
                                    div()
                                        .text_size(text_xs)
                                        .text_color(colors.fg_muted)
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatNeedsSmallAddon)),
                                )
                            })
                            .children(programs),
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
                                    zn_ui_theme::tr(if in_settings {
                                        zn_i18n::MsgId::ChatBtnInstallAddon
                                    } else {
                                        zn_i18n::MsgId::ChatBtnSetUp
                                    }),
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
                            .when(in_settings, |el| {
                                el.child(
                                    Button::new(
                                        SharedString::from(format!("{row_id}-setup")),
                                        zn_ui_theme::tr(if expanded {
                                            zn_i18n::MsgId::ChatBtnHideSteps
                                        } else {
                                            zn_i18n::MsgId::ChatBtnSetUpByHand
                                        }),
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
                                )
                            })
                            .when_some(remove_controls, |el, rm| el.child(rm)),
                    );
                if let Some(setup) = active_setup {
                    card = card.child(
                        div()
                            .w_full()
                            .child(self.render_addon_setup_panel(setup, &name, &row_id, cx)),
                    );
                }
                if expanded {
                    card = card.child(
                        div()
                            .p(px(8.))
                            .rounded(radius_sm)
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
                                            .text_size(text_xs)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.warning)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatSetupInstructions)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(text_xs)
                                    .text_color(colors.fg)
                                    .child(steps),
                            )
                            .when_some(url, |el, u| {
                                el.child(
                                    div()
                                        .text_size(text_xs)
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
                        .rounded(radius_md)
                        .bg(colors.sunken)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(text_sm)
                                .text_color(colors.fg_subtle)
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(text_xs)
                                .text_color(colors.fg_subtle)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusNotInstalled)),
                        ),
                );
            }
        }

        // Last row: open the "Add assistant" catalog page.
        let weak_catalog = cx.entity().downgrade();
        let form_key = if in_settings { "s" } else { "e" };
        list = list.child(
            Button::new(
                SharedString::from(format!("assistant-add-catalog-{form_key}")),
                zn_ui_theme::tr(zn_i18n::MsgId::ChatAddAssistantEllipsis),
            )
            .variant(ButtonVariant::Ghost)
            .size(ControlSize::Sm)
            .icon(IconName::Plus)
            .on_click(move |_, _, cx| {
                let _ = weak_catalog.update(cx, |this, cx| {
                    this.settings_open = false;
                    this.emit_event(ChatSidebarEvent::OpenCatalog);
                    cx.notify();
                });
            }),
        );

        list
    }

    /// Which chats the header shows, and where this one is.
    pub fn set_chat_tabs(&mut self, tabs: Vec<ChatTabView>, in_tab: bool, cx: &mut Context<Self>) {
        if self.tabs != tabs || self.in_tab != in_tab {
            (self.tabs, self.in_tab) = (tabs, in_tab);
            cx.notify();
        }
    }

    pub fn set_drag_chat(&mut self, drag: DragChat) {
        self.drag_chat = Some(drag);
    }

    /// The name of the one chat, or a tab for each.
    fn render_chat_tabs(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let (fg, text) = (theme.colors.fg, theme.text_size(TextSize::Sm));
        let draggable = |el: Stateful<Div>, id: u64| match &self.drag_chat {
            Some(drag) => drag(el, id),
            None => el,
        };
        if self.in_tab || self.tabs.len() < 2 {
            let title = div()
                .id("chat-title")
                .debug_selector(|| "chat-title".into())
                .min_w_0()
                .truncate()
                .text_size(text)
                .text_color(fg)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatTitle));
            return match self.tabs.first() {
                Some(tab) if !self.in_tab => draggable(title, tab.id).into_any_element(),
                _ => title.into_any_element(),
            };
        }
        // Drawn like the tabs of the window. In a narrow sidebar the names get the room.
        let roomy = self.sidebar_width > px(480.);
        let app = cx.try_global::<zn_ui_theme::ThemeTokens>().cloned().unwrap_or_default();
        let hover_bg = zn_ui_theme::with_alpha(app.foreground, 0.08);
        let close_hover_bg = zn_ui_theme::with_alpha(app.foreground, 0.12);
        let tabs = self.tabs.iter().map(|tab| {
            let id = tab.id;
            let (show, close) = (cx.entity().downgrade(), cx.entity().downgrade());
            let (icon, icon_color) = match tab.asks {
                true => ("circle-help", app.warning),
                false if tab.shown => ("message-square-sparkle", app.foreground),
                false => ("message-square-sparkle", app.muted_foreground),
            };
            let el = div()
                .id(("chat-tab", id))
                .debug_selector(move || format!("chat-tab-{id}"))
                .role(gpui::Role::Tab)
                .aria_label(tab.title.clone())
                .aria_selected(tab.shown)
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(28. * app.scale.max(1.)))
                .min_w(px(56.))
                .max_w(px(168.))
                .flex_shrink(1.)
                .overflow_hidden()
                .pl(px(8.))
                .pr(px(3.))
                .rounded(px(app.radius_md))
                .border_1()
                .cursor_pointer()
                .map(|el| match tab.shown {
                    true => el.bg(app.background).border_color(app.border).shadow(app.sm_shadow()),
                    false => el
                        .border_color(gpui::transparent_black())
                        .hover(move |style| style.bg(hover_bg)),
                })
                .tooltip(Tooltip::text(tab.title.clone()))
                .on_click(move |_, _, cx| {
                    let _ = show.update(cx, |this, _| this.emit_event(ChatSidebarEvent::ShowChat { id }));
                })
                .when(roomy || tab.asks, |el| {
                    el.child(zn_ui_theme::icon(icon, 14., icon_color).flex_none())
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13. * app.scale))
                        .font_weight(if tab.shown { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                        .text_color(if tab.shown { app.foreground } else { app.muted_foreground })
                        .child(tab.title.clone()),
                )
                .child(
                    div()
                        .id(("chat-tab-close", id))
                        .debug_selector(move || format!("chat-tab-close-{id}"))
                        .role(gpui::Role::Button)
                        .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ChatCloseChat))
                        .flex()
                        .flex_none()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .rounded(px(app.radius_sm))
                        .hover(move |style| style.bg(close_hover_bg))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = close.update(cx, |this, _| {
                                this.emit_event(ChatSidebarEvent::CloseChat { id })
                            });
                        })
                        .child(zn_ui_theme::icon("x", 12., app.muted_foreground)),
                );
            draggable(el, id)
        });
        div()
            .id("chat-tabs")
            .role(gpui::Role::TabList)
            .flex()
            .gap(px(2.))
            .min_w_0()
            .overflow_hidden()
            .children(tabs.collect::<Vec<_>>())
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let chat_tabs = self.render_chat_tabs(cx);
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let waiting = self.waiting_for_user();
        let working_live = waiting.is_none() && self.should_show_working_row();
        let (dot_color, status_tip): (_, SharedString) = if let Some(wait) = waiting {
            (colors.warning, wait.into())
        } else if working_live {
            let label = self
                .working_status_text(cx)
                .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChatStatusWorking).to_string());
            (colors.accent, label.into())
        } else {
            match &self.connection {
                AgentConnectionState::Disconnected => (
                    colors.fg_subtle.opacity(0.6),
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatConnDisconnected),
                ),
                AgentConnectionState::Connecting => (
                    colors.accent,
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatConnConnecting),
                ),
                AgentConnectionState::Connected { agent_name, .. } => {
                    let name = sanitize_display_text(agent_name, 48, false);
                    (
                        colors.success,
                        zn_ui_theme::tr_args(
                            zn_i18n::MsgId::ChatConnConnectedTo,
                            &[("name", name.as_str())],
                        ),
                    )
                }
                AgentConnectionState::Error { message } => {
                    let msg = sanitize_display_text(message, 120, false);
                    (
                        colors.danger,
                        zn_ui_theme::tr_args(
                            zn_i18n::MsgId::SettingsBbtErrorMsg,
                            &[("msg", msg.as_str())],
                        ),
                    )
                }
            }
        };
        let status_dot = {
            let dot = div()
                .id("sidebar-status-dot")
                .size(px(8.))
                .rounded_full()
                .bg(dot_color)
                .tooltip(Tooltip::text(status_tip));
            if working_live {
                Pulse::new("sidebar-status-pulse")
                    .child(dot)
                    .into_any_element()
            } else {
                dot.into_any_element()
            }
        };
        let quiet_dot = self.tabs.len() > 1
            && self.sidebar_width <= px(480.)
            && matches!(self.connection, AgentConnectionState::Connected { .. });
        let weak_move = cx.entity().downgrade();
        let weak_past = cx.entity().downgrade();
        let (move_icon, move_tip) = if self.in_tab {
            (IconName::PanelRight, zn_i18n::MsgId::ChatToSidebar)
        } else {
            (IconName::ExternalLink, zn_i18n::MsgId::ChatOpenAsTab)
        };
        let weak_new = cx.entity().downgrade();
        let weak_settings = cx.entity().downgrade();
        let weak_close = cx.entity().downgrade();

        let ui_dir = cx
            .try_global::<zn_ui_theme::ThemeTokens>()
            .map(|t| t.dir)
            .unwrap_or_else(|| {
                if zn_i18n::is_rtl() {
                    zn_ui_theme::Dir::Rtl
                } else {
                    zn_ui_theme::Dir::Ltr
                }
            });
        use zn_ui_theme::rtl::LogicalStyled as _;
        div()
            .id("sidebar-header")
            .relative()
            .flex_none()
            .flex_row_dir(ui_dir)
            .items_center()
            .justify_between()
            .gap(px(4.))
            .h(px(38.))
            .px(px(10.))
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex_row_dir(ui_dir)
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .child(chat_tabs)
                    .when(!quiet_dot, |el| el.child(div().flex_none().child(status_dot))),
            )
            .child(
                div()
                    .flex_row_dir(ui_dir)
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .child(div().debug_selector(|| "chat-new".into()).child(
                        IconButton::new("sidebar-new-chat", IconName::Plus)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatNewChat))
                            .disabled(!self.controller_attached || !self.ai_chat_enabled)
                            .on_click(move |_, _, cx| {
                                let _ = weak_new.update(cx, |this, cx| {
                                    this.settings_open = false;
                                    this.scope_menu_open = false;
                                    this.proposals_open = false;
                                    this.past_open = false;
                                    this.emit_event(ChatSidebarEvent::NewChat);
                                    cx.notify();
                                });
                            }),
                    ))
                    .child(div().debug_selector(|| "chat-past".into()).child(
                        IconButton::new("chat-past", IconName::History)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatPast))
                            .disabled(!self.controller_attached || !self.ai_chat_enabled)
                            .on_click(move |_, window, cx| {
                                let _ = weak_past.update(cx, |this, cx| {
                                    let open = !this.past_open;
                                    this.set_past_open(open, window, cx);
                                });
                            }),
                    ))
                    .child(div().debug_selector(|| "chat-move".into()).child(
                        IconButton::new("chat-move", move_icon)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(zn_ui_theme::tr(move_tip))
                            .disabled(self.tabs.is_empty())
                            .on_click(move |_, _, cx| {
                                let _ = weak_move
                                    .update(cx, |this, _| this.emit_event(ChatSidebarEvent::MoveChat));
                            }),
                    ))
                    .child(
                        IconButton::new("sidebar-settings-toggle", IconName::Settings)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::A11ySettings))
                            .on_click(move |_, _, cx| {
                                let _ = weak_settings.update(cx, |this, cx| {
                                    let next = !this.settings_open;
                                    this.set_settings_open(next, cx);
                                });
                            }),
                    )
                    .when(!self.in_tab, |row| row.child(
                        IconButton::new("sidebar-close", IconName::X)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::CommonClose))
                            .on_click(move |_, _, cx| {
                                let _ = weak_close.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::CloseSidebar);
                                    cx.notify();
                                });
                            }),
                    )),
            )
            .when(working_live, |el| {
                el.child(
                    div()
                        .id("sidebar-header-progress-wrap")
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .child(header_progress(cx)),
                )
            })
    }

    /// The field for a folder to look for assistants in.
    pub fn search_folder_input(&self) -> &Entity<TextInput> {
        &self.search_folder_input
    }

    fn add_search_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self.search_folder_input.read(cx).text().trim().to_owned();
        if !folder.is_empty() {
            self.emit_event(ChatSidebarEvent::AddSearchFolder { folder });
            cx.notify();
        }
    }

    /// The user's own folders to look for assistants in.
    fn render_search_folders(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let colors = &theme.colors;
        let text_xs = theme.text_size(TextSize::Xs);
        let weak = cx.entity().downgrade();
        let rows = self.search_folders.iter().enumerate().map(|(ix, folder)| {
            let (weak, folder) = (weak.clone(), folder.clone());
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(8.))
                .rounded(theme.radius(Radius::Sm))
                .bg(colors.sunken)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text_xs)
                        .text_color(colors.fg)
                        .child(sanitize_display_text(&folder, 512, false)),
                )
                .child(
                    Button::new(
                        SharedString::from(format!("search-folder-rm-{ix}")),
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                    )
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .on_click(move |_, _, cx| {
                        let folder = folder.clone();
                        let _ = weak.update(cx, |this, cx| {
                            this.emit_event(ChatSidebarEvent::RemoveSearchFolder { folder });
                            cx.notify();
                        });
                    }),
                )
        });
        let rows: Vec<Div> = rows.collect();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(text_xs)
                    .text_color(colors.fg_muted)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatMissingAssistantPathHint)),
            )
            .children(rows)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search_folder_input).size(ControlSize::Sm)),
                    )
                    .child(
                        Button::new("search-folder-add", zn_ui_theme::tr(zn_i18n::MsgId::ChatAddFolder))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Sm)
                            .disabled(!self.controller_attached)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.add_search_folder(cx));
                            }),
                    ),
            )
            .when_some(self.search_folder_problem.clone(), |el, problem| {
                el.child(
                    div()
                        .debug_selector(|| "search-folder-problem".to_owned())
                        .text_size(text_xs)
                        .text_color(colors.danger)
                        .child(problem),
                )
            })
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
        let notice = if self.trust_warning.notice == crate::default_external_cli_trust_notice() {
            zn_ui_theme::tr(zn_i18n::MsgId::ChatTrustNoticeBody).to_string()
        } else {
            sanitize_display_text(&self.trust_warning.notice, max_text * 2, true)
        };
        let weak_ack = cx.entity().downgrade();
        let weak_dismiss = cx.entity().downgrade();

        let action = if blocking && self.selected_agent_id.is_none() {
            div()
                .debug_selector(|| "trust-select-first".to_owned())
                .text_size(cx.theme().text_size(TextSize::Sm))
                .text_color(cx.theme().colors.fg_muted)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatSelectAssistantFirst))
                .into_any_element()
        } else if blocking {
            Button::new("sidebar-trust-ack", zn_ui_theme::tr(zn_i18n::MsgId::ChatAccept))
                .variant(ButtonVariant::Primary)
                .size(ControlSize::Sm)
                .on_click(move |_, _, cx| {
                    let _ = weak_ack.update(cx, |this, cx| {
                        if let Some(agent_id) = this.selected_agent_id.clone() {
                            this.show_privacy_notice = false;
                            this.emit_event(ChatSidebarEvent::AcknowledgeTrustWarning { agent_id });
                            cx.notify();
                        }
                    });
                })
                .into_any_element()
        } else {
            Button::new("sidebar-trust-dismiss", zn_ui_theme::tr(zn_i18n::MsgId::SecurityClose))
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Sm)
                .on_click(move |_, _, cx| {
                    let _ = weak_dismiss.update(cx, |this, cx| {
                        this.show_privacy_notice = false;
                        cx.notify();
                    });
                })
                .into_any_element()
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
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatPrivacyAndPermissions),
                )
                .body(notice)
                .action(action),
            )
            .into_any_element()
    }

    fn render_pending_changes(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.pending_changes.is_empty() {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let width_f32: f32 = self.sidebar_width.into();
        let chars_per_line = if width_f32 < 310. {
            30
        } else if width_f32 < 400. {
            40
        } else {
            54
        };

        let total = self.pending_changes.len();
        let has_destructive = self.pending_changes.iter().any(|c| c.destructive);
        let has_alone = self.pending_changes.iter().any(|c| c.alone);
        let unanswered_count = self
            .pending_changes
            .iter()
            .filter(|c| !self.pending_change_answers.contains_key(&c.id))
            .count();
        let current_ix = self
            .pending_changes
            .iter()
            .position(|c| !self.pending_change_answers.contains_key(&c.id))
            .unwrap_or(0);
        let change = &self.pending_changes[current_ix];
        let change_id = change.id.clone();
        let title = sanitize_display_text(&change.title, max_text, false);
        let destructive = change.destructive;
        let plugin = change.plugin;
        let already_answered = self.pending_change_answers.get(&change.id).copied();
        // All that a plugin gets is shown: the broker keeps it short enough.
        let max_val = if plugin {
            usize::MAX
        } else {
            self.sidebar_limits.max_proposal_body_bytes.min(4096)
        };

        let mut details_col = div()
            .id(SharedString::from(format!(
                "change-card-details-{}",
                change.id
            )))
            .w_full()
            .min_w_0()
            .max_h(px(if plugin { 260. } else { 160. }))
            .track_scroll(&self.change_details_scroll)
            .overflow_y_scroll()
            .pr(px(10.))
            .flex()
            .flex_col()
            .gap(px(5.));

        for (d_ix, (raw_label, raw_value)) in change.details.iter().enumerate() {
            let label = sanitize_display_text(raw_label, max_text.min(120), false);
            let value = sanitize_display_text(raw_value, max_val, true);
            let key = (change.id.clone(), d_ix);
            let expanded = self.expanded_change_details.contains(&key);
            let (truncated, is_long) = truncate_detail_lines(&value, 6, chars_per_line);
            let shown_value = if expanded { value } else { truncated };
            let weak_toggle = cx.entity().downgrade();
            let toggle_key = key.clone();

            details_col = details_col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg_muted)
                            .child(label),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child(shown_value),
                    )
                    .when(is_long || expanded, |el| {
                        el.child(
                            div().flex().flex_row().child(
                                Button::new(
                                    SharedString::from(format!(
                                        "change-more-{}-{d_ix}",
                                        change.id
                                    )),
                                    zn_ui_theme::tr(if expanded {
                                        zn_i18n::MsgId::ChatChangeShowLess
                                    } else {
                                        zn_i18n::MsgId::ChatChangeShowMore
                                    }),
                                )
                                .variant(ButtonVariant::Link)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_toggle.update(cx, |this, cx| {
                                        if !this.expanded_change_details.remove(&toggle_key) {
                                            this.expanded_change_details
                                                .insert(toggle_key.clone());
                                        }
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                    }),
            );
        }

        let actions = if let Some(allowed) = already_answered {
            div()
                .flex_none()
                .flex()
                .flex_row()
                .justify_end()
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tr(if allowed {
                            zn_i18n::MsgId::ChatChangeAllowedWaiting
                        } else {
                            zn_i18n::MsgId::ChatChangeDeniedWaiting
                        })),
                )
                .into_any_element()
        } else {
            let armed = self.arming.armed();
            let weak_deny = cx.entity().downgrade();
            let weak_allow = cx.entity().downgrade();
            let weak_all = cx.entity().downgrade();
            let id_deny = change_id.clone();
            let id_allow = change_id.clone();
            div()
                .flex_none()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap(px(6.))
                .child(div().debug_selector(|| "change-deny".into()).child(
                    Button::new(
                        SharedString::from(format!("change-deny-{}", change.id)),
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatDontAllow),
                    )
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .on_click(move |_, _, cx| {
                        let _ = weak_deny.update(cx, |this, cx| {
                            this.answer_change(&id_deny, false, cx);
                        });
                    }),
                ))
                .when(!has_destructive && !has_alone && unanswered_count > 1, |el| {
                    el.child(div().debug_selector(|| "change-allow-all".into()).child(
                        Button::new("change-allow-all", zn_ui_theme::tr(zn_i18n::MsgId::ChatAllowAll))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Sm)
                            .disabled(!armed)
                            .on_click(move |_, _, cx| {
                                let _ = weak_all.update(cx, |this, cx| {
                                    this.answer_all_changes_allow(cx);
                                });
                            }),
                    ))
                })
                .child(div().debug_selector(|| "change-allow".into()).child(
                    Button::new(
                        SharedString::from(format!("change-allow-{}", change.id)),
                        zn_ui_theme::tr(if plugin {
                            zn_i18n::MsgId::ChatPluginRunOnce
                        } else {
                            zn_i18n::MsgId::CommonAllow
                        }),
                    )
                    .variant(if destructive {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    })
                    .size(ControlSize::Sm)
                    .disabled(!armed)
                    .on_click(move |_, _, cx| {
                        let _ = weak_allow.update(cx, |this, cx| {
                            this.answer_change(&id_allow, true, cx);
                        });
                    }),
                ))
                .into_any_element()
        };

        div()
            .id("sidebar-changes-section")
            .flex_none()
            .px(px(8.))
            .pb(px(6.))
            .child(
                div()
                    .id(SharedString::from(format!("change-card-{}", change.id)))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(theme.radius(Radius::Lg))
                    .border_1()
                    .border_color(if destructive {
                        colors.danger.opacity(0.65)
                    } else {
                        colors.border_strong
                    })
                    .bg(colors.surface)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::new(IconName::Shield)
                                            .size(IconSize::Sm)
                                            .color(if destructive {
                                                colors.danger
                                            } else {
                                                colors.accent
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(theme.text_size(TextSize::Xs))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.fg)
                                            .child(title),
                                    ),
                            )
                            .when(total > 1, |el| {
                                el.child(
                                    div().flex_none().child(
                                        Badge::new(zn_ui_theme::tf(
                                            zn_i18n::MsgId::ChatChangeIndexOfTotal,
                                            &[
                                                ("current", zn_i18n::Arg::Int((current_ix + 1) as i64)),
                                                ("total", zn_i18n::Arg::Int(total as i64)),
                                            ],
                                        ))
                                        .tone(Tone::Neutral),
                                    ),
                                )
                            }),
                    )
                    .when(destructive, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(theme.text_size(TextSize::Xs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.danger)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatDestructiveActionWarning)),
                        )
                    })
                    .when(plugin, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatPluginWarning)),
                        )
                    })
                    .when(!change.details.is_empty(), |el| {
                        let sb = render_chat_scrollbar(
                            SharedString::from(format!("change-sb-{}", change.id)),
                            ScrollTarget::from(&self.change_details_scroll),
                            window,
                            cx,
                        );
                        el.child(
                            div()
                                .relative()
                                .w_full()
                                .min_w_0()
                                .child(details_col)
                                .child(sb),
                        )
                    })
                    .child(actions),
            )
            .into_any_element()
    }

    /// Leaves the list and starts a chat with an assistant that was added from it.
    pub fn connect_from_catalog(&mut self, id: &str, cx: &mut Context<Self>) {
        self.emit_event(ChatSidebarEvent::CloseCatalog);
        self.emit_event(ChatSidebarEvent::ConnectAgent {
            agent_id: id.to_owned(),
        });
        cx.notify();
    }

    fn render_sign_in_card(&self, sign_in: &SignInView, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let agent_name = sanitize_display_text(&sign_in.agent_name, 48, false);
        let error = sign_in
            .error
            .as_deref()
            .map(|e| sanitize_display_text(e, max_text, true));
        let waiting = sign_in.waiting;

        let mut methods_col = div().flex().flex_col().gap(px(6.));
        for method in &sign_in.methods {
            let method_id = method.id.clone();
            let mname = sanitize_display_text(&method.name, 96, false);
            let mdesc = method
                .description
                .as_deref()
                .map(|d| sanitize_display_text(d, max_text, true))
                .filter(|d| !d.is_empty());
            let weak_sign_in = cx.entity().downgrade();
            methods_col = methods_col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        Button::new(
                            SharedString::from(format!("signin-method-{}", method.id)),
                            mname,
                        )
                        .variant(ButtonVariant::Primary)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_sign_in.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::SignIn {
                                    method_id: method_id.clone(),
                                });
                                cx.notify();
                            });
                        }),
                    )
                    .when_some(mdesc, |el, d| {
                        el.child(
                            div()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(d),
                        )
                    }),
            );
        }

        div()
            .id("sidebar-sign-in-wrap")
            .flex_none()
            .px(px(8.))
            .pb(px(8.))
            .pt(px(2.))
            .child(
                div()
                    .id("sidebar-sign-in-card")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(theme.radius(Radius::Lg))
                    .border_1()
                    .border_color(colors.border_strong)
                    .bg(colors.surface)
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg)
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatSignInToAgent,
                    &[("agent", zn_i18n::Arg::Text(&agent_name))],
                )),
                    )
                    .when(waiting, |el| {
                        el.child(
                            div()
                                .id("sidebar-sign-in-waiting")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    Spinner::new("sidebar-sign-in-spinner")
                                        .style(SpinnerStyle::Ring)
                                        .size(IconSize::Sm)
                                        .color(colors.accent),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(theme.text_size(TextSize::Xs))
                                        .text_color(colors.fg_muted)
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatFinishSignIn)),
                                ),
                        )
                    })
                    .when_some(error.filter(|_| !waiting), |el, err| {
                        el.child(
                            div()
                                .id("sidebar-sign-in-error")
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.danger)
                                .child(err),
                        )
                    })
                    .map(|el| {
                        if !waiting {
                            return el.child(methods_col);
                        }
                        let weak_cancel = cx.entity().downgrade();
                        el.child(
                            div().flex().flex_row().justify_end().child(
                                Button::new("sidebar-sign-in-cancel", zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel))
                                    .variant(ButtonVariant::Secondary)
                                    .size(ControlSize::Sm)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_cancel.update(cx, |this, cx| {
                                            this.emit_event(ChatSidebarEvent::DisconnectAgent);
                                            cx.notify();
                                        });
                                    }),
                            ),
                        )
                    }),
            )
    }

    fn render_catalog_overlay(
        &self,
        catalog: &CatalogView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (colors, radius_md, text_sm, text_xs) = {
            let theme = cx.theme();
            (
                theme.colors.clone(),
                theme.radius(Radius::Md),
                theme.text_size(TextSize::Sm),
                theme.text_size(TextSize::Xs),
            )
        };
        let max_text = self.sidebar_limits.max_display_text_bytes;
        let weak_back = cx.entity().downgrade();
        let weak_retry = cx.entity().downgrade();
        let weak_toggle_cmd = cx.entity().downgrade();
        let query = self.catalog_search_input.read(cx).text().to_owned();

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
                Button::new("sidebar-catalog-back", zn_ui_theme::tr(zn_i18n::MsgId::ReaderBack))
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Sm)
                    .icon(IconName::ArrowLeft)
                    .on_click(move |_, _, cx| {
                        let _ = weak_back.update(cx, |this, cx| {
                            this.emit_event(ChatSidebarEvent::CloseCatalog);
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .text_size(text_sm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAddAssistant)),
            );

        let search_bar = div()
            .flex_none()
            .px(px(10.))
            .pt(px(8.))
            .pb(px(6.))
            .child(Input::new(&self.catalog_search_input).size(ControlSize::Sm));

        let body = match catalog {
            CatalogView::Loading => div()
                .id("sidebar-catalog-loading")
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .p(px(16.))
                .child(
                    Spinner::new("sidebar-catalog-spinner")
                        .style(SpinnerStyle::Ring)
                        .size(IconSize::Md)
                        .color(colors.accent),
                )
                .child(
                    div()
                        .text_size(text_xs)
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatLoadingAssistants)),
                )
                .into_any_element(),
            CatalogView::Failed { message } => {
                let clean = sanitize_display_text(message, max_text, true);
                div()
                    .id("sidebar-catalog-failed")
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .p(px(16.))
                    .child(
                        div()
                            .text_size(text_xs)
                            .text_color(colors.danger)
                            .child(clean),
                    )
                    .child(
                        Button::new("sidebar-catalog-retry", zn_ui_theme::tr(zn_i18n::MsgId::SettingsTryAgain))
                            .variant(ButtonVariant::Primary)
                            .size(ControlSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = weak_retry.update(cx, |this, cx| {
                                    this.emit_event(ChatSidebarEvent::OpenCatalog);
                                    cx.notify();
                                });
                            }),
                    )
                    .into_any_element()
            }
            CatalogView::Ready { entries } => {
                let filtered = filter_and_sort_catalog_entries(entries, &query);
                let mut list = div()
                    .id("sidebar-catalog-list")
                    .flex_1()
                    .min_h(px(0.))
                    .track_scroll(&self.catalog_scroll)
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .pb(px(12.));

                if filtered.is_empty() {
                    let clean_q = sanitize_display_text(query.trim(), 64, false);
                    let msg = if clean_q.is_empty() {
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatNoAssistantsAvailable)
                    } else {
                        zn_ui_theme::tr_args(
                            zn_i18n::MsgId::ChatNoAssistantMatches,
                            &[("query", clean_q.as_str())],
                        )
                    };
                    list = list.child(
                        div()
                            .id("sidebar-catalog-empty")
                            .py(px(20.))
                            .px(px(8.))
                            .text_size(text_xs)
                            .text_color(colors.fg_muted)
                            .child(msg),
                    );
                } else {
                    for entry in filtered {
                        let entry_id = entry.id.clone();
                        let row_id = format!("catalog-row-{}", entry.id);
                        let name = sanitize_display_text(&entry.name, 64, false);
                        let publisher = sanitize_display_text(&entry.publisher, 64, false);
                        let raw_desc = sanitize_display_text(&entry.description, 240, false);
                        let width_f32: f32 = self.sidebar_width.into();
                        let desc_cpl = if width_f32 < 310. { 28 } else { 38 };
                        let (desc, _) = truncate_detail_lines(&raw_desc, 2, desc_cpl);
                        let install_busy_other = self.is_addon_install_disabled_for(&entry.id);
                        let active_setup = self
                            .addon_setup
                            .as_ref()
                            .filter(|s| s.agent_id == entry.id)
                            .cloned();

                        let action = match &entry.state {
                            CatalogEntryState::Found => {
                                let weak_add = cx.entity().downgrade();
                                let id_add = entry_id.clone();
                                div()
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(3.))
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("{row_id}-add")),
                                            zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd),
                                        )
                                        .variant(ButtonVariant::Primary)
                                        .size(ControlSize::Sm)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_add.update(cx, |this, cx| {
                                                this.emit_event(ChatSidebarEvent::AddFromCatalog {
                                                    id: id_add.clone(),
                                                });
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(text_xs)
                                            .text_color(colors.success)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatOnThisComputer)),
                                    )
                                    .into_any_element()
                            }
                            CatalogEntryState::Available => {
                                let weak_inst = cx.entity().downgrade();
                                let id_inst = entry_id.clone();
                                div()
                                    .flex_none()
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("{row_id}-install")),
                                            zn_ui_theme::tr(zn_i18n::MsgId::CommonInstall),
                                        )
                                        .variant(ButtonVariant::Secondary)
                                        .size(ControlSize::Sm)
                                        .disabled(install_busy_other)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_inst.update(cx, |this, cx| {
                                                this.emit_event(ChatSidebarEvent::AddFromCatalog {
                                                    id: id_inst.clone(),
                                                });
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .into_any_element()
                            }
                            CatalogEntryState::Added => {
                                let weak_connect = cx.entity().downgrade();
                                let id_connect = entry_id.clone();
                                div()
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(3.))
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("{row_id}-connect")),
                                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeConnectBtn),
                                        )
                                        .variant(ButtonVariant::Primary)
                                        .size(ControlSize::Sm)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_connect.update(cx, |this, cx| {
                                                this.connect_from_catalog(&id_connect, cx);
                                            });
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(text_xs)
                                            .text_color(colors.success)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAdded)),
                                    )
                                    .into_any_element()
                            }
                            CatalogEntryState::Unavailable { reason } => {
                                let clean_reason = sanitize_display_text(reason, 96, false);
                                div()
                                    .flex_none()
                                    .max_w(px(110.))
                                    .text_size(text_xs)
                                    .text_color(colors.fg_subtle)
                                    .child(clean_reason)
                                    .into_any_element()
                            }
                        };

                        let mut card = div()
                            .id(SharedString::from(row_id.clone()))
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .p(px(9.))
                            .rounded(radius_md)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.surface)
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_start()
                                    .justify_between()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(120.))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(text_sm)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.fg)
                                                    .child(name.clone()),
                                            )
                                            .when(!publisher.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .truncate()
                                                        .text_size(text_xs)
                                                        .text_color(colors.fg_subtle)
                                                        .child(publisher),
                                                )
                                            })
                                            .when(!desc.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .w_full()
                                                        .min_w_0()
                                                        .text_size(text_xs)
                                                        .text_color(colors.fg_muted)
                                                        .child(desc),
                                                )
                                            }),
                                    )
                                    .child(action),
                            );

                        if let Some(setup) = active_setup {
                            card =
                                card.child(self.render_addon_setup_panel(setup, &name, &row_id, cx));
                        }
                        list = list.child(card);
                    }
                }

                // Small text link at the very end for manual command setup.
                list = list.child(
                    div().pt(px(6.)).flex().flex_row().child(
                        Button::new(
                            "catalog-custom-command-link",
                            zn_ui_theme::tr(zn_i18n::MsgId::ChatNotInListAddByCmd),
                        )
                        .variant(ButtonVariant::Link)
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak_toggle_cmd.update(cx, |this, cx| {
                                this.custom_form_open = !this.custom_form_open;
                                cx.notify();
                            });
                        }),
                    ),
                );
                if self.custom_form_open {
                    list = list.child(self.render_custom_command_form("catalog", cx));
                }

                let sb = render_chat_scrollbar(
                    "sidebar-catalog-sb",
                    ScrollTarget::from(&self.catalog_scroll),
                    window,
                    cx,
                );
                let stretch = self
                    .catalog_elastic
                    .frame(self.elastic_scrolling, window, cx);
                let edges = self.catalog_scroll.clone();
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(elastic_viewport(
                        &self.catalog_elastic,
                        stretch,
                        move || ScrollEdges::of_handle(&edges),
                        list,
                    ))
                    .child(sb)
                    .into_any_element()
            }
        };

        div()
            .id("sidebar-catalog-overlay")
            // Wheel input must not also reach the conversation underneath.
            .occlude()
            .absolute()
            .inset_0()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(top_bar)
            .child(search_bar)
            .child(body)
    }

    fn render_approvals(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        div()
            .id("sidebar-approvals")
            .flex_none()
            .relative()
            .track_focus(&self.approvals_focus)
            .child(self.render_pending_permissions(cx))
            .child(self.render_pending_changes(window, cx))
            .when(!self.approvals.is_empty(), |approvals| {
                approvals.child(
                    canvas(
                        move |bounds, _, cx| {
                            let _ = view.update(cx, |view, cx| view.approvals_drawn(bounds, cx));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            })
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
                .unwrap_or_else(|| zn_i18n::t(zn_i18n::MsgId::ChatPermAskerDefault).to_string()),
        };

        for req in &self.pending_permissions {
            let raw_title = sanitize_display_text(&req.title, max_text.min(180), false);
            let display_tool = raw_title
                .strip_prefix("MCP Tool ")
                .or_else(|| raw_title.strip_prefix("mcp tool "))
                .unwrap_or(&raw_title)
                .trim();
            let req_id = req.request_id;
            // Every choice the assistant offers, by its own name. The first "allow" one
            // stands out; where none refuses, Zinc adds its own way to.
            let primary = req
                .options
                .iter()
                .position(|o| o.kind == PermissionChoiceKind::Allow);
            let refuses = req
                .options
                .iter()
                .any(|o| o.kind == PermissionChoiceKind::Reject);
            let answer = |button: Button, option_id: Option<String>, allows: bool| {
                let weak = cx.entity().downgrade();
                let early = allows && !self.arming.armed();
                button.size(ControlSize::Sm).disabled(early).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if allows && !this.arming.armed() {
                            return;
                        }
                        this.emit_event(ChatSidebarEvent::RespondPermission {
                            request_id: req_id,
                            option_id: option_id.clone(),
                        });
                        cx.notify();
                    });
                })
            };
            let mut choices = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap(px(6.));
            if !refuses {
                choices = choices.child(answer(
                    Button::new(
                        SharedString::from(format!("perm-deny-{req_id}")),
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatDontAllow),
                    )
                    .variant(ButtonVariant::Ghost),
                    None,
                    false,
                ));
            }
            for (ix, option) in req.options.iter().enumerate() {
                let button = Button::new(
                    SharedString::from(format!("perm-{req_id}-{ix}")),
                    sanitize_display_text(&option.name, 120, false),
                )
                .variant(if primary == Some(ix) {
                    ButtonVariant::Primary
                } else if option.kind == PermissionChoiceKind::Reject {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Secondary
                });
                choices = choices.child(
                    div()
                        .debug_selector(move || format!("permission-option-{ix}"))
                        .max_w_full()
                        .child(answer(
                            button,
                            Some(option.id.clone()),
                            option.kind != PermissionChoiceKind::Reject,
                        )),
                );
            }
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
                                    .child(zn_ui_theme::tf(
                                        zn_i18n::MsgId::ChatToolPromptTitle,
                                        &[
                                            ("agent", zn_i18n::Arg::Text(&agent_name)),
                                            ("tool", zn_i18n::Arg::Text(&display_tool)),
                                        ],
                                    )),
                            ),
                    )
                    .children(req.note.as_ref().map(|note| {
                        div()
                            .debug_selector(|| "permission-note".into())
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(colors.fg)
                            .child(note.clone())
                    }))
                    .child(choices),
            );
        }
        box_el.into_any_element()
    }

    fn render_pending_edits_chip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = self.waiting_proposal_count();
        if waiting == 0 {
            return div().into_any_element();
        }
        let label = zn_ui_theme::tp(
            zn_i18n::MsgId::ChatEditsToReview,
            waiting as i64,
            &[("count", zn_i18n::Arg::Int(waiting as i64))],
        );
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

    fn render_proposals_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
                Button::new("sidebar-proposals-back", zn_ui_theme::tr(zn_i18n::MsgId::SecurityBack))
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
                    .text_size(theme.text_size(TextSize::Sm))
                    .text_color(colors.fg_muted)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatProposedEdits)),
            );

        let mut list = div()
            .id("sidebar-proposals-list")
            .flex_1()
            .min_h(px(0.))
            .track_scroll(&self.proposals_scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .pr(px(14.));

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
                ProposalActionView::AddTags { tags } => {
                    let joined = tags
                        .iter()
                        .take(8)
                        .map(|t| sanitize_display_text(t, 48, false))
                        .collect::<Vec<_>>()
                        .join(", ");
                    vec![zn_i18n::tf(
                        zn_i18n::MsgId::ChatProposalAddTags,
                        &[("tags", zn_i18n::Arg::Text(&joined))],
                    )]
                }
                ProposalActionView::RemoveTags { tags } => {
                    let joined = tags
                        .iter()
                        .take(8)
                        .map(|t| sanitize_display_text(t, 48, false))
                        .collect::<Vec<_>>()
                        .join(", ");
                    vec![zn_i18n::tf(
                        zn_i18n::MsgId::ChatProposalRemoveTags,
                        &[("tags", zn_i18n::Arg::Text(&joined))],
                    )]
                }
                ProposalActionView::CreateAnnotation {
                    page,
                    annotation_type,
                    text,
                    comment,
                    ..
                } => {
                    let kind_clean = sanitize_display_text(annotation_type, 32, false);
                    let mut lines = vec![zn_i18n::tf(
                        zn_i18n::MsgId::ChatProposalAnnotPage,
                        &[
                            ("kind", zn_i18n::Arg::Text(&kind_clean)),
                            ("page", zn_i18n::Arg::Int(*page as i64)),
                        ],
                    )];
                    if let Some(t) = text.as_deref() {
                        lines.push(format!("\"{}\"", sanitize_display_text(t, 120, false)));
                    }
                    if let Some(c) = comment.as_deref() {
                        let clean_c = sanitize_display_text(c, 120, false);
                        lines.push(zn_i18n::tf(
                            zn_i18n::MsgId::ChatProposalNoteLine,
                            &[("comment", zn_i18n::Arg::Text(&clean_c))],
                        ));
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
                    zn_i18n::t(zn_i18n::MsgId::ChatProposalStaleDetail).to_string(),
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
                .unwrap_or_else(|| {
                    zn_i18n::t(zn_i18n::MsgId::ChatProposalUntitledPaper).to_string()
                });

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
                                        .child(prop.action.kind_label_tr()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .child(Badge::new(prop.status.label_tr()).tone(status_tone)),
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
                let clean_r = sanitize_display_text(rationale, max_rationale.min(200), false);
                card = card.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ChatProposalWhy,
                            &[("reason", zn_i18n::Arg::Text(&clean_r))],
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChatReviewAgainBtn),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChatRejectBtn),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChatApproveBtn),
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

        let sb = render_chat_scrollbar(
            "sidebar-proposals-sb",
            ScrollTarget::from(&self.proposals_scroll),
            window,
            cx,
        );
        div()
            .id("sidebar-proposals-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(top_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(list)
                    .child(sb),
            )
    }

    fn render_settings_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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

        let custom_summary = self
            .custom_agent_summary
            .as_deref()
            .map(|s| sanitize_display_text(s, 180, false));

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
                Button::new("sidebar-settings-back", zn_ui_theme::tr(zn_i18n::MsgId::ReaderBack))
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
                    .text_size(theme.text_size(TextSize::Sm))
                    .text_color(colors.fg_muted)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatSettings)),
            );

        let mut body = div()
            .id("sidebar-settings-body")
            .flex_1()
            .min_h(px(0.))
            .track_scroll(&self.settings_scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(12.))
            .pr(px(16.))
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatEnableAiChat)),
                    )
                    .child(
                        Switch::new("sidebar-enable-ai-chat", self.ai_chat_enabled)
                            .name(zn_ui_theme::tr(zn_i18n::MsgId::ChatEnableAiChat))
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAssistants)),
                    )
                    .child(assistants_rows),
            )
            .when_some(missing_guidance, |el, (steps, url)| {
                el.child(
                    Alert::new(
                        "sidebar-missing-adapter",
                        Severity::Warning,
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatAdapterNeeded),
                    )
                    .body(match url {
                        Some(u) => zn_i18n::tf(
                            zn_i18n::MsgId::ChatAdapterMoreInfo,
                            &[
                                ("steps", zn_i18n::Arg::Text(&steps)),
                                ("url", zn_i18n::Arg::Ltr(&u)),
                            ],
                        ),
                        None => steps,
                    }),
                )
            })
            .when_some(sign_in_alert, |el, msg| {
                el.child(Alert::new("sidebar-signin-note", Severity::Info, msg))
            })
            .child({
                let is_whole = self.scope_mode == ChatScopeMode::WholeLibrary;
                let weak_whole = cx.entity().downgrade();
                let weak_limited = cx.entity().downgrade();
                let mut scope_group = div()
                    .id("settings-scope-group")
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(theme.text_size(TextSize::Xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg_muted)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatWhatAssistantCanRead)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(4.))
                            .child(
                                Button::new("settings-scope-whole", zn_ui_theme::tr(zn_i18n::MsgId::ChatWholeLibrary))
                                    .variant(if is_whole {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    })
                                    .size(ControlSize::Sm)
                                    .disabled(!self.controller_attached)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_whole.update(cx, |this, cx| {
                                            this.emit_event(ChatSidebarEvent::SetScopeMode {
                                                mode: ChatScopeMode::WholeLibrary,
                                            });
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("settings-scope-limited", zn_ui_theme::tr(zn_i18n::MsgId::ChatOnlyWhatIChoose))
                                    .variant(if !is_whole {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Secondary
                                    })
                                    .size(ControlSize::Sm)
                                    .disabled(!self.controller_attached)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_limited.update(cx, |this, cx| {
                                            if this.scope_mode == ChatScopeMode::WholeLibrary {
                                                this.emit_event(ChatSidebarEvent::SetScopeMode {
                                                    mode: ChatScopeMode::SelectedItems,
                                                });
                                            }
                                            cx.notify();
                                        });
                                    }),
                            ),
                    );
                if !is_whole {
                    let mut modes = div().flex().flex_row().flex_wrap().gap(px(4.));
                    for (mode, btn_id, label_id) in [
                        (
                            ChatScopeMode::CurrentCollection,
                            "settings-scope-collection",
                            zn_i18n::MsgId::ChatScopeThisCollection,
                        ),
                        (
                            ChatScopeMode::SelectedItems,
                            "settings-scope-selected",
                            zn_i18n::MsgId::ChatScopeSelectedPapers,
                        ),
                        (
                            ChatScopeMode::OpenPdf,
                            "settings-scope-pdf",
                            zn_i18n::MsgId::ChatScopeOpenPdf,
                        ),
                    ] {
                        let active = self.scope_mode == mode;
                        let weak_m = cx.entity().downgrade();
                        modes = modes.child(
                            Button::new(btn_id, zn_ui_theme::tr(label_id))
                                .variant(if active {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .size(ControlSize::Sm)
                                .disabled(!self.controller_attached)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_m.update(cx, |this, cx| {
                                        this.emit_event(ChatSidebarEvent::SetScopeMode { mode });
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    scope_group = scope_group.child(modes);
                }
                scope_group.child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tr(
                            if self.scope_mode == ChatScopeMode::WholeLibrary {
                                zn_i18n::MsgId::ChatScopeWholeDesc
                            } else {
                                zn_i18n::MsgId::ChatScopeLimitedDesc
                            },
                        )),
                )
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAllowSuggestedEdits)),
                    )
                    .child(
                        Switch::new(
                            "sidebar-posture-toggle",
                            self.permission_posture.allows_proposals(),
                        )
                        .name(zn_ui_theme::tr(zn_i18n::MsgId::ChatAllowSuggestedEdits))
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

        if !self.config_options.is_empty() {
            let mut opts_box = div().flex().flex_col().gap(px(8.));
            let label_room = Some((self.sidebar_width - px(180.)).clamp(px(60.), px(200.)));
            for opt in self.config_options.clone() {
                let opt_name = sanitize_display_text(&opt.name, 64, false);
                let opt_id = opt.id.clone();
                let description = opt
                    .description
                    .as_deref()
                    .map(|d| sanitize_display_text(d, 240, false));
                let title = div()
                    .flex_1()
                    .min_w_0()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child(opt_name.clone())
                    .when_some(description, |title, description| {
                        title.child(div().text_color(colors.fg_subtle).child(description))
                    });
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
                                .child(title)
                                .child(
                                    Switch::new(
                                        SharedString::from(format!("cfg-bool-{opt_id}")),
                                        current_value,
                                    )
                                    .name(opt_name)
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
                    DynamicConfigKindView::Select { .. } => {
                        let id = format!("settings-option-{opt_id}");
                        opts_box = opts_box.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(title)
                                .child(self.option_menu(id, vec![opt], label_room, cx)),
                        );
                    }
                }
            }
            body = body.child(opts_box);
        }

        body = body.child(self.render_answer_voice(cx));

        if !self.helper_options.is_empty() {
            let label_room = Some((self.sidebar_width - px(180.)).clamp(px(60.), px(200.)));
            let mut helper_box = div().flex().flex_col().gap(px(8.)).child(
                div()
                    .text_size(cx.theme().text_size(TextSize::Xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg_muted)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatHelperHeading)),
            );
            for opt in self.helper_options.clone() {
                let name = sanitize_display_text(&opt.name, 64, false);
                let note = opt
                    .description
                    .as_deref()
                    .map(|d| sanitize_display_text(d, 240, false));
                let id = format!("settings-option-{}", opt.id);
                let selector = id.clone();
                let text_xs = cx.theme().text_size(TextSize::Xs);
                helper_box = helper_box.child(
                    div()
                        .debug_selector(move || selector.clone())
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(text_xs)
                                .text_color(colors.fg_muted)
                                .child(name)
                                .when_some(note, |el, note| {
                                    el.child(div().text_color(colors.fg_subtle).child(note))
                                }),
                        )
                        .child(self.option_menu(id, vec![opt], label_room, cx)),
                );
            }
            body = body.child(helper_box);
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
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatCustomSummary,
                    &[("summary", zn_i18n::Arg::Text(&summary))],
                )),
                    )
                    .child(
                        Button::new("sidebar-clear-custom-agent", zn_ui_theme::tr(zn_i18n::MsgId::SecurityRemove))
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
                    Button::new("sidebar-show-privacy", zn_ui_theme::tr(zn_i18n::MsgId::ChatPrivacyNotice))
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
                        Button::new("sidebar-trust-revoke", zn_ui_theme::tr(zn_i18n::MsgId::ChatResetNotice))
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
                    Button::new("sidebar-agents-refresh", zn_ui_theme::tr(zn_i18n::MsgId::ChatRefreshAssistants))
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
                        Button::new("sidebar-agent-disconnect", zn_ui_theme::tr(zn_i18n::MsgId::ChatDisconnect))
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

        body = body.child(self.render_search_folders(cx));

        let sb = render_chat_scrollbar(
            "sidebar-settings-sb",
            ScrollTarget::from(&self.settings_scroll),
            window,
            cx,
        );
        let stretch = self
            .settings_elastic
            .frame(self.elastic_scrolling, window, cx);
        let edges = self.settings_scroll.clone();
        div()
            .id("sidebar-settings-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(top_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(elastic_viewport(
                        &self.settings_elastic,
                        stretch,
                        move || ScrollEdges::of_handle(&edges),
                        body,
                    ))
                    .child(sb),
            )
    }

    /// "Voice for answers" in the chat's settings.
    fn render_answer_voice(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let text_xs = theme.text_size(TextSize::Xs);
        let (chosen, server_ready) = self.answer_voice;
        let mut choices = div().flex().flex_row().flex_wrap().gap(px(4.));
        for voice in AnswerVoice::ALL {
            let weak = cx.entity().downgrade();
            choices = choices.child(
                div()
                    .debug_selector(move || format!("answer-voice-{}", voice.id()))
                    .child(
                        Button::new(
                            SharedString::from(format!("answer-voice-{}", voice.id())),
                            voice.label(),
                        )
                        .variant(if chosen == voice {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .size(ControlSize::Sm)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.emit_event(ChatSidebarEvent::SetAnswerVoice { voice });
                                cx.notify();
                            });
                        }),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(text_xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg_muted)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatVoiceHeading)),
            )
            .child(choices)
            .when(chosen == AnswerVoice::Server && !server_ready, |el| {
                el.child(
                    div()
                        .text_size(text_xs)
                        .text_color(colors.warning)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatVoiceServerHint)),
                )
            })
    }

    /// A line of Zinc's own, such as a question and its answer.
    fn render_note(row: &SidebarMessageRow, cx: &gpui::App) -> gpui::AnyElement {
        let theme = cx.theme();
        // Long enough for the user's own words, which "Not sent" keeps here.
        let text = sanitize_display_text(&row.markdown, 16 * 1024 + 16, true);
        div()
            .id(SharedString::from(format!("note-{}", row.id)))
            .role(gpui::Role::Note)
            .aria_label(text.clone())
            .debug_selector(|| "chat-note".to_owned())
            .w_full()
            .min_w_0()
            .pl(px(8.))
            .border_l_2()
            .border_color(theme.colors.border_strong)
            .text_size(theme.text_size(TextSize::Xs))
            .text_color(theme.colors.fg_muted)
            .child(text)
            .into_any_element()
    }

    fn render_tool_calls(row: &SidebarMessageRow, cx: &gpui::App) -> Option<impl IntoElement> {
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
                tool_card_label(tc),
                step_state(tc),
            );
            if let Some(s) = &tc.summary {
                card = card.summary(s.clone());
            }
            return Some(card.into_any_element());
        }
        let count = row.tool_calls.len();
        let count_s = count.to_string();
        let heading = match row.tool_calls.last() {
            Some(tc) if matches!(row.status, ChatStreamStatus::Streaming) => {
                // The live line below already names a step that is still running.
                if tc.done || tc.failed {
                    let lbl = tool_card_label(tc);
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ChatToolGroupLabelSteps,
                        count as u64,
                        &[("label", lbl.as_str()), ("count", count_s.as_str())],
                    )
                } else {
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ChatToolGroupSteps,
                        count as u64,
                        &[("count", count_s.as_str())],
                    )
                }
            }
            _ => zn_ui_theme::tr_plural(
                zn_i18n::MsgId::ChatToolGroupUsed,
                count as u64,
                &[("count", count_s.as_str())],
            ),
        };
        let mut steps = div().flex().flex_col().gap(px(5.)).py(px(2.));
        for (label, times, state) in joined_steps(&row.tool_calls) {
            let text = if times > 1 {
                format!("{label} (×{times})")
            } else {
                label
            };
            steps = steps.child(Self::render_step(&row.id, text, state, cx));
        }
        Some(
            ToolCallGroup::new(SharedString::from(format!("tcg-{}", row.id)), heading)
                .child(steps)
                .into_any_element(),
        )
    }

    /// One line of the list of steps.
    fn render_step(row: &SharedString, label: String, state: StepLook, cx: &gpui::App) -> Div {
        let colors = &cx.theme().colors;
        let mark = match state {
            StepLook::Working => Spinner::new(SharedString::from(format!("{row}-step-spin")))
                .size(IconSize::Xs)
                .into_any_element(),
            StepLook::Done => Icon::new(IconName::Check)
                .size(IconSize::Xs)
                .color(colors.success)
                .into_any_element(),
            StepLook::Failed => Icon::new(IconName::X)
                .size(IconSize::Xs)
                .color(colors.danger)
                .into_any_element(),
        };
        div()
            .flex()
            .items_center()
            .gap(px(7.))
            .text_color(colors.fg_muted)
            .child(mark)
            .child(div().flex_1().min_w_0().truncate().child(label))
    }

    /// A message with what works on it as a whole: the selection in an answer with citation
    /// chips, and the copy button of a finished message.
    #[allow(clippy::too_many_arguments)]
    fn render_transcript_row(
        &self,
        row: &SidebarMessageRow,
        content: gpui::AnyElement,
        pieces: Vec<Piece>,
        focus: &FocusHandle,
        view: gpui::WeakEntity<Self>,
        window: &Window,
        cx: &gpui::App,
    ) -> Stateful<Div> {
        let id = row.id.clone();
        let group = SharedString::from(format!("row-{id}"));
        let finished = !matches!(row.status, ChatStreamStatus::Streaming)
            && !matches!(row.role, ChatRole::Note)
            && (!row.markdown.is_empty() || !row.quotes.is_empty());
        let copied = self.copied.as_ref().is_some_and(|(done, _)| *done == id);
        let mut el = div()
            .id(group.clone())
            .group(group.clone())
            .track_focus(focus)
            .relative()
            .w_full()
            .child(content);
        if !pieces.is_empty() {
            let pieces = std::rc::Rc::new(pieces);
            let selection = self.selection.clone();
            let (down, drag, up, up_out) = (
                selection.clone(),
                selection.clone(),
                selection.clone(),
                selection.clone(),
            );
            let (down_row, drag_row, key_row) = (id.clone(), id.clone(), id.clone());
            let (down_pieces, drag_pieces) = (pieces.clone(), pieces.clone());
            let focus = focus.clone();
            let stop_drag = |selection: &Entity<Selection>, cx: &mut gpui::App| {
                selection.update(cx, |selection, _| selection.dragging = false);
            };
            el = el
                .cursor(CursorStyle::IBeam)
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    let Some(at) = selection::spot(&down_pieces, event.position) else {
                        return;
                    };
                    // A chip keeps the press from moving the focus: the copy key needs it here.
                    window.focus(&focus, cx);
                    down.update(cx, |selection, cx| {
                        if !(event.modifiers.shift && selection.row == down_row) {
                            selection.row = down_row.clone();
                            selection.anchor = at;
                        }
                        selection.head = at;
                        selection.dragging = true;
                        cx.notify();
                    });
                })
                // Heard in the whole window: the selection also follows a pointer outside the message.
                .child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture || !event.dragging() {
                                    return;
                                }
                                drag.update(cx, |selection, cx| {
                                    if selection.dragging
                                        && selection.row == drag_row
                                        && let Some(at) = selection::spot(&drag_pieces, event.position)
                                        && at != selection.head
                                    {
                                        selection.head = at;
                                        cx.notify();
                                    }
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
                .on_mouse_up(MouseButton::Left, move |_, _, cx| stop_drag(&up, cx))
                .on_mouse_up_out(MouseButton::Left, move |_, _, cx| stop_drag(&up_out, cx))
                .on_key_down(move |event, _, cx| {
                    if !event.keystroke.modifiers.secondary(cx) {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "c" => {
                            if let Some(text) = selection
                                .read(cx)
                                .span(&key_row)
                                .and_then(|span| selection::copied(&pieces, span))
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                cx.stop_propagation();
                            }
                        }
                        "a" => {
                            let Some(last) = pieces.last() else {
                                return;
                            };
                            let end = Spot {
                                piece: pieces.len() - 1,
                                offset: last.text.len(),
                            };
                            selection.update(cx, |selection, cx| {
                                selection.row = key_row.clone();
                                selection.anchor = Spot::default();
                                selection.head = end;
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                });
        }
        if !finished {
            return el;
        }
        // Drawn always, so that Tab reaches it; seen on hover, or while the message or the
        // button has the focus.
        let show = copied || focus.contains_focused(window, cx);
        let copy_view = view.clone();
        let copy_id = id.clone();
        let button = Button::new(
            SharedString::from(format!("copy-{id}")),
            zn_ui_theme::tr(if copied {
                zn_i18n::MsgId::ChatDiagramCopied
            } else {
                zn_i18n::MsgId::CommonCopy
            }),
        )
        .variant(ButtonVariant::Ghost)
        .size(ControlSize::Sm)
        .icon(if copied {
            IconName::Check
        } else {
            IconName::Copy
        })
        .on_click(move |_, _, cx| {
            let _ = copy_view.update(cx, |this, cx| this.copy_message(&copy_id, cx));
        });
        let own = matches!(row.role, ChatRole::User);
        let speech = matches!(row.role, ChatRole::Assistant)
            .then(|| self.speech_buttons(&id, crate::speech::has_hard_parts(&row.parsed), view));
        let speaking = self.speaking.as_ref().filter(|(at, _)| *at == id);
        let failure = match speaking {
            Some((_, AnswerSpeech::Failed(why))) => {
                Some(sanitize_display_text(why, 240, false))
            }
            _ => None,
        };
        let failed = failure.is_some();
        // Below the message, on the side where it stands.
        let actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.))
            .opacity(0.)
            .group_hover(group, |style| style.opacity(1.))
            // While it is read, Pause and Stop stay in sight.
            .when(show || speaking.is_some(), |el| el.opacity(1.))
            .cursor(CursorStyle::Arrow)
            .child(button)
            .when_some(speech, |el, speech| el.children(speech));
        el.pb(px(if failed { 44. } else { 26. })).child(
            div()
                .absolute()
                .bottom_0()
                .map(|el| if own { el.right_0() } else { el.left_0() })
                .flex()
                .flex_col()
                .when_some(failure, |el, why| {
                    el.child(
                        div()
                            .debug_selector(|| "answer-speech-error".to_owned())
                            .text_size(cx.theme().text_size(TextSize::Xs))
                            .text_color(cx.theme().colors.danger)
                            .truncate()
                            .child(why),
                    )
                })
                .child(actions),
        )
    }

    /// Read aloud under an answer; Pause or Resume, and Stop, while it is read.
    fn speech_buttons(
        &self,
        id: &SharedString,
        hard: bool,
        view: gpui::WeakEntity<Self>,
    ) -> Vec<gpui::AnyElement> {
        let button = |name: &str,
                      label: gpui::SharedString,
                      icon: IconName,
                      event: ChatSidebarEvent| {
            let view = view.clone();
            let selector = format!("{name}-{id}");
            div()
                .debug_selector({
                    let selector = selector.clone();
                    move || selector
                })
                .child(
                    Button::new(SharedString::from(selector), label)
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .icon(icon)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.emit_event(event.clone());
                                cx.notify();
                            });
                        }),
                )
                .into_any_element()
        };
        let stop = || button("answer-stop", zn_ui_theme::tr(zn_i18n::MsgId::CommonStop), IconName::Square, ChatSidebarEvent::StopAnswer);
        match self.speaking.as_ref().filter(|(at, _)| at == id) {
            Some((_, AnswerSpeech::Preparing)) => vec![
                div()
                    .px(px(6.))
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAnswerPreparing))
                    .into_any_element(),
                stop(),
            ],
            Some((_, AnswerSpeech::Playing)) => vec![
                button("answer-pause", zn_ui_theme::tr(zn_i18n::MsgId::ChatAnswerPause), IconName::Pause, ChatSidebarEvent::PauseAnswer),
                stop(),
            ],
            Some((_, AnswerSpeech::Paused)) => vec![
                button("answer-resume", zn_ui_theme::tr(zn_i18n::MsgId::ChatAnswerResume), IconName::Play, ChatSidebarEvent::ResumeAnswer),
                stop(),
            ],
            Some((_, AnswerSpeech::Failed(_))) | None => {
                let mut buttons = vec![button(
                    "answer-read",
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipReadAloud),
                    IconName::Volume2,
                    ChatSidebarEvent::ReadAnswer {
                        message_id: id.to_string(),
                    },
                )];
                if hard {
                    buttons.push(button(
                        "answer-explain",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatAnswerExplain),
                        IconName::Sparkles,
                        ChatSidebarEvent::ExplainAnswer {
                            message_id: id.to_string(),
                        },
                    ));
                }
                buttons
            }
        }
    }

    /// A message as readable text: citations by their labels, never as `cite:` addresses.
    fn readable_text(&self, row: &SidebarMessageRow) -> String {
        if matches!(row.role, ChatRole::Assistant) {
            return plain_text(&row.parsed, &self.trusted_citations, &self.citation_previews);
        }
        let mut text = String::new();
        for quote in &row.quotes {
            let label = sanitize_display_text(&quote.short_label, 48, false);
            let quoted = sanitize_display_text(&quote.text, self.chat_limits.max_message_bytes, false);
            text.push_str(&format!("> {label}: {quoted}\n"));
        }
        // The user's own words stay as typed, unless they hold a citation address.
        if row.markdown.contains("cite:") {
            let blocks = parse_safe_markdown_ast(
                &row.markdown,
                &self.trusted_citations,
                &self.blocked_images,
            );
            text.push_str(&plain_text(
                &blocks,
                &self.trusted_citations,
                &self.citation_previews,
            ));
        } else {
            text.push_str(&row.markdown);
        }
        text
    }

    /// The copy button of message `id`.
    fn copy_message(&mut self, id: &SharedString, cx: &mut Context<Self>) {
        let Some(row) = self
            .message_index
            .get(id.as_str())
            .and_then(|&ix| self.messages.get(ix))
        else {
            return;
        };
        let text = self.readable_text(row);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let reset = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((id.clone(), reset));
        cx.notify();
    }

    /// All unique trusted canonical citation addresses referenced by assistant answers in this
    /// sidebar, including those inside finished `zinc-ui` widgets.
    pub fn citation_uris(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for row in &self.messages {
            if !matches!(row.role, ChatRole::Assistant) {
                continue;
            }
            for uri in extract_citation_uris(&row.parsed, &self.trusted_citations) {
                if seen.insert(uri.clone()) {
                    out.push(uri);
                }
            }
        }
        out
    }

    /// Trusted canonical citation addresses referenced by assistant answers (including widgets)
    /// that do not yet have a preview in `citation_previews`.
    pub fn unresolved_citation_uris(&self) -> Vec<String> {
        self.citation_uris()
            .into_iter()
            .filter(|uri| !self.citation_previews.contains_key(uri))
            .collect()
    }

    /// Builds the [`WidgetHost`] passed to `zinc-ui` blocks rendered in this sidebar.
    fn build_widget_host(
        &self,
        window: &Window,
        view: gpui::WeakEntity<Self>,
    ) -> WidgetHost {
        let trusted = self.trusted_citations.clone();
        let previews = self.citation_previews.clone();
        let next_seq = self.next_seq.clone();
        let rev = self.rev;
        let event_sink = self.event_sink.clone();
        let queued_events = self.queued_events.clone();
        let trusted_emit = trusted.clone();
        let emit = Arc::new(move |event: ChatSidebarEvent, _cx: &mut gpui::App| {
            if let ChatSidebarEvent::OpenCitation { ref target } = event
                && !trusted_emit.allows(target)
            {
                return;
            }
            let seq = next_seq.fetch_add(1, Ordering::Relaxed);
            let env = ChatControllerEnvelope { seq, rev, event };
            if let Some(sink) = &event_sink {
                sink(env.clone());
            }
            let mut guard = queued_events.lock().unwrap_or_else(|p| p.into_inner());
            guard.push(env);
        });

        let max_composer_bytes = self.chat_limits.max_composer_bytes;
        let window_handle = window.window_handle();
        let reply = Arc::new(move |text: String, cx: &mut gpui::App| {
            let text = sanitize_display_text(&text, max_composer_bytes, true);
            let _ = view.update(cx, |this, cx| {
                this.fill_composer(text, cx);
                this.pending_focus_composer = true;
            });
            let view_focus = view.clone();
            cx.defer(move |cx| {
                let _ = window_handle.update(cx, |_, window, cx| {
                    let _ = view_focus.update(cx, |this, cx| {
                        if this.pending_focus_composer {
                            this.pending_focus_composer = false;
                            this.focus_composer(window, cx);
                        }
                    });
                });
            });
        });

        WidgetHost {
            trusted,
            previews,
            emit,
            reply,
        }
    }

    /// Test hook: builds the sidebar's [`WidgetHost`] for headless verification.
    pub fn widget_host_for_test(&self, window: &Window, cx: &Context<Self>) -> WidgetHost {
        self.build_widget_host(window, cx.entity().downgrade())
    }

    /// Test hook: total assistant Markdown parses performed by this sidebar.
    pub fn parse_count_for_test(&self) -> u64 {
        self.parse_count
    }

    /// Test hook: the scroll positions of the settings and the catalog.
    pub fn page_scrolls_for_test(&self) -> [ScrollHandle; 2] {
        [self.settings_scroll.clone(), self.catalog_scroll.clone()]
    }

    /// Test hook: the message whose copy button says "Copied".
    pub fn copied_message_for_test(&self) -> Option<&str> {
        self.copied.as_ref().map(|(id, _)| id.as_ref())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_row(
        row: &SidebarMessageRow,
        rev: u64,
        rem_size: Pixels,
        suppress_cursor: bool,
        trusted: Arc<TrustedCitations>,
        citation_previews: Arc<BTreeMap<String, CitationPreview>>,
        next_seq: Arc<AtomicU64>,
        event_sink: Option<SidebarEventSink>,
        queued_events: Arc<Mutex<Vec<ChatControllerEnvelope>>>,
        blocked_images: BlockedImageLog,
        rejected_clicks: Arc<AtomicUsize>,
        widget_host: WidgetHost,
        span: Option<(Spot, Spot)>,
        cx: &gpui::App,
    ) -> (gpui::AnyElement, Vec<Piece>) {
        let mut pieces = Vec::new();
        if matches!(row.role, ChatRole::Note) {
            return (Self::render_note(row, cx), pieces);
        }
        let is_assistant = matches!(row.role, ChatRole::Assistant);
        let is_streaming = matches!(row.status, ChatStreamStatus::Streaming);

        let body = if is_assistant {
            let empty_stream = row.parsed.is_empty() && row.markdown.trim().is_empty();
            if is_streaming && !suppress_cursor && empty_stream {
                StreamingCursor::new(SharedString::from(format!("cur-{}", row.id)))
                    .into_any_element()
            } else if is_streaming && suppress_cursor && row.tool_calls.is_empty() && empty_stream {
                return (div().into_any_element(), pieces);
            } else {
                let mut rctx = RichRenderCtx {
                    id_prefix: row.id.as_ref(),
                    rev,
                    rem_size,
                    streaming: is_streaming,
                    trusted: &trusted,
                    citation_previews: &citation_previews,
                    next_seq: &next_seq,
                    event_sink: &event_sink,
                    queued_events: &queued_events,
                    on_citation: None,
                    widget_host: Some(widget_host),
                    counter: 0,
                    pieces: Vec::new(),
                    span,
                    lead: String::new(),
                };
                let element = render_safe_markdown_ast(&row.parsed, &mut rctx, cx);
                pieces = rctx.pieces;
                element
            }
        } else {
            let sanitized =
                sanitize_untrusted_markdown(&row.markdown, &trusted, &blocked_images);
            if is_streaming && !suppress_cursor && sanitized.is_empty() {
                StreamingCursor::new(SharedString::from(format!("cur-{}", row.id)))
                    .into_any_element()
            } else if is_streaming
                && suppress_cursor
                && row.tool_calls.is_empty()
                && sanitized.is_empty()
            {
                return (div().into_any_element(), pieces);
            } else {
                let trusted_for_click = trusted.clone();
                let next_seq_c = next_seq.clone();
                let sink_c = event_sink.clone();
                let queue_c = queued_events.clone();
                MarkdownRenderer::new(SharedString::from(format!("md-{}", row.id)), sanitized)
                    .text_size(TextSize::Sm)
                    // Drag to select; Ctrl+C copies, Ctrl+A selects the whole answer.
                    .selectable(|_, _, _| {})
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
            }
        };

        let tool_el = Self::render_tool_calls(row, cx);

        let content = match row.role {
            // Returned above.
            ChatRole::Note => div().into_any_element(),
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

        let content = match &row.status {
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
        };
        (content, pieces)
    }

    fn render_empty_state(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatUnavailable)),
                )
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatTurnOnInSettings)),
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatTurnedOff)),
                )
                .child(
                    div()
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatOffPrivacyNote)),
                )
                .child(
                    Button::new("sidebar-turn-on", zn_ui_theme::tr(zn_i18n::MsgId::ChatTurnOnAiChat))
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

        if self.choosing_assistant() {
            let heading = if matches!(self.connection, AgentConnectionState::Connecting) {
                zn_ui_theme::tr(zn_i18n::MsgId::ChatConnectingEllipsis)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::ChatChooseAssistant)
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
                        .when(zn_i18n::is_rtl(), |d| d.items_end())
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
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatPickOrAdd)),
                        ),
                );
            let rows = self.render_assistant_rows(list.pr(px(16.)), cx, false);
            let sb = render_chat_scrollbar(
                "sidebar-choose-sb",
                ScrollTarget::from(&self.choose_scroll),
                window,
                cx,
            );
            let stretch = self
                .choose_elastic
                .frame(self.elastic_scrolling, window, cx);
            let edges = self.choose_scroll.clone();
            return div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(elastic_viewport(
                    &self.choose_elastic,
                    stretch,
                    move || ScrollEdges::of_handle(&edges),
                    rows,
                ))
                .child(sb)
                .into_any_element();
        }

        let heading = zn_ui_theme::tr(zn_i18n::MsgId::ChatEmptyHeading);

        let suggestions = self.suggestion_prompts_tr();
        let mut rows = div().w_full().flex().flex_col().gap(px(6.));
        for (ix, prompt) in suggestions.into_iter().enumerate() {
            let weak = cx.entity().downgrade();
            let text = prompt.to_string();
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

    fn render_working_indicator_row(&self, cx: &gpui::App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let label = self
            .working_status_text(cx)
            .unwrap_or_else(|| zn_i18n::t(zn_i18n::MsgId::ChatStatusWorking).to_string());
        if self.waiting_for_user().is_some() {
            return div()
                .id("sidebar-working-row")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .py(px(2.))
                .text_size(theme.text_size(TextSize::Xs))
                .text_color(colors.fg_muted)
                .child(label)
                .into_any_element();
        }
        div()
            .id("sidebar-working-row")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.))
            .py(px(2.))
            .text_size(theme.text_size(TextSize::Xs))
            .child(
                Spinner::new("sidebar-working-spinner")
                    .style(SpinnerStyle::Ring)
                    .size(IconSize::Sm)
                    .color(colors.accent),
            )
            .child(ShimmerText::new("sidebar-working-shimmer", label))
            .into_any_element()
    }

    fn render_transcript_area(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.sync_transcript_list_count(cx);
        let show_working = self.should_show_working_row();
        let content = if !self.controller_attached
            || !self.ai_chat_enabled
            || (self.messages.is_empty() && !show_working)
        {
            self.render_empty_state(window, cx).into_any_element()
        } else {
            let view = cx.entity().clone();
            let transcript_list = self.transcript_list.clone();
            let sb = render_chat_scrollbar(
                "sidebar-transcript-sb",
                ScrollTarget::from(&transcript_list),
                window,
                cx,
            );
            let stretch = self
                .transcript_elastic
                .frame(self.elastic_scrolling, window, cx);
            let edges = transcript_list.clone();
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .pl(px(10.))
                .pr(px(14.))
                .py(px(6.))
                .child(elastic_viewport(
                    &self.transcript_elastic,
                    stretch,
                    move || ScrollEdges::of_list(&edges),
                    list(transcript_list, move |ix, window, cx| {
                        let this = view.read(cx);
                        if ix == this.messages.len() {
                            return div()
                                .w_full()
                                .pb(px(6.))
                                .child(this.render_working_indicator_row(cx))
                                .into_any_element();
                        }
                        let Some(row) = this.messages.get(ix) else {
                            return div().into_any_element();
                        };
                        let is_last_before_working =
                            this.should_show_working_row() && ix + 1 == this.messages.len();
                        let pb = if is_last_before_working {
                            px(4.)
                        } else {
                            px(10.)
                        };
                        let suppress_cursor = is_last_before_working;
                        let widget_host = this.build_widget_host(window, view.downgrade());
                        let (content, pieces) = Self::render_message_row(
                            row,
                            this.rev,
                            window.rem_size(),
                            suppress_cursor,
                            this.trusted_citations.clone(),
                            this.citation_previews.clone(),
                            this.next_seq.clone(),
                            this.event_sink.clone(),
                            this.queued_events.clone(),
                            this.blocked_images.clone(),
                            this.rejected_clicks.clone(),
                            widget_host,
                            this.selection.read(cx).span(&row.id),
                            cx,
                        );
                        let Some(focus) = this.row_focus.get(ix) else {
                            return content;
                        };
                        div()
                            .w_full()
                            .pb(pb)
                            .child(this.render_transcript_row(
                                row,
                                content,
                                pieces,
                                focus,
                                view.downgrade(),
                                window,
                                cx,
                            ))
                            .into_any_element()
                    })
                    .size_full(),
                ))
                .child(sb)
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

    fn build_attach_menu(&self, cx: &mut Context<Self>) -> Menu {
        let selected_count = self
            .selected_item_count
            .max(self.context.selected_items.len());
        let has_collection = self.active_collection_name.is_some();
        let weak_files = cx.entity().downgrade();
        let weak_sel = cx.entity().downgrade();
        let weak_coll = cx.entity().downgrade();

        let mut items = vec![
            MenuItem::new(zn_ui_theme::tr(zn_i18n::MsgId::ChatAttachFilesOrImages)).on_click(move |_, cx| {
                let _ = weak_files.update(cx, |this, cx| {
                    this.emit_event(ChatSidebarEvent::AttachFiles);
                    cx.notify();
                });
            }),
            MenuItem::new(zn_ui_theme::tr(zn_i18n::MsgId::ChatAttachSelectedPapers))
                .disabled(selected_count == 0)
                .on_click(move |_, cx| {
                    let _ = weak_sel.update(cx, |this, cx| {
                        this.emit_event(ChatSidebarEvent::AttachSelectedPapers);
                        cx.notify();
                    });
                }),
        ];
        if has_collection {
            items.push(MenuItem::new(zn_ui_theme::tr(zn_i18n::MsgId::ChatAttachThisCollection)).on_click(move |_, cx| {
                let _ = weak_coll.update(cx, |this, cx| {
                    this.emit_event(ChatSidebarEvent::AttachCollection);
                    cx.notify();
                });
            }));
        }
        Menu::new().group(zn_ui_theme::tr(zn_i18n::MsgId::ChatAddToMessage), items)
    }

    fn render_above_composer_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scrolled_away = self.is_transcript_scrolled_away()
            && self.controller_attached
            && self.ai_chat_enabled
            && (!self.messages.is_empty() || self.should_show_working_row());
        let limited_mode = match self.scope_mode {
            ChatScopeMode::WholeLibrary => None,
            ChatScopeMode::SelectedItems => {
                Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatLimitedSelectedPapers))
            }
            ChatScopeMode::CurrentCollection => {
                Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatLimitedThisCollection))
            }
            ChatScopeMode::OpenPdf => Some(zn_ui_theme::tr(zn_i18n::MsgId::ChatLimitedOpenPdf)),
        };
        if !scrolled_away && limited_mode.is_none() {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let weak_jump = cx.entity().downgrade();
        let weak_change = cx.entity().downgrade();

        div()
            .id("sidebar-above-composer")
            .flex_none()
            .px(px(10.))
            .pb(px(2.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(scrolled_away, |el| {
                el.child(
                    div().flex().flex_row().justify_center().child(
                        Button::new("sidebar-jump-latest", zn_ui_theme::tr(zn_i18n::MsgId::ChatJumpToLatest))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Sm)
                            .icon(IconName::ArrowDown)
                            .on_click(move |_, _, cx| {
                                let _ = weak_jump.update(cx, |this, cx| {
                                    this.jump_to_latest(cx);
                                });
                            }),
                    ),
                )
            })
            .when_some(limited_mode, |el, mode_label| {
                el.child(
                    div()
                        .id("sidebar-limited-scope-line")
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.))
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChatLimitedToMode,
                    &[("mode", zn_i18n::Arg::Text(&mode_label))],
                ))
                        .child(
                            Button::new("sidebar-limited-change", zn_ui_theme::tr(zn_i18n::MsgId::SettingsChangeBtn))
                                .variant(ButtonVariant::Link)
                                .size(ControlSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = weak_change.update(cx, |this, cx| {
                                        this.set_settings_open(true, cx);
                                    });
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_composer(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let attach_menu = self.build_attach_menu(cx);
        let enabled = self.controller_attached && self.ai_chat_enabled;
        let is_connected = matches!(self.connection, AgentConnectionState::Connected { .. });
        let menus = if enabled && is_connected {
            row_menus(&self.config_options)
        } else {
            Vec::new()
        };
        let has_model = menus
            .iter()
            .any(|menu| menu[0].category.as_deref() == Some("model"));
        let prompts = enabled && !self.plugin_prompts.is_empty();
        let prompt_button = prompts && self.prompt_button_fits(&menus, has_model);
        let typed = !self.composer.read(cx).text().trim().is_empty();
        // While the assistant answers there is a button to stop it and one to send.
        let queue_button = self.active_turn.is_some() && typed;
        let fit = (!menus.is_empty()).then(|| self.fit_row(&menus, usize::from(prompt_button) + usize::from(queue_button)));
        let assistant_label = match &fit {
            Some(fit) => fit.assistant.clone(),
            None => Some(self.compact_assistant_label()),
        };
        let assistant_name = sanitize_display_text(self.assistant_name(), 48, false);
        let assistant_tip = zn_ui_theme::tf(
            zn_i18n::MsgId::ChatAssistantTip,
            &[("name", zn_i18n::Arg::Text(&assistant_name))],
        );
        let asks_in_words = match &fit {
            Some(fit) => fit.asks_in_words,
            None => self.sidebar_width >= px(400.),
        };
        let agents_empty = self.agents.is_empty();

        let attach_picker = if prompts && !prompt_button {
            let mut rows = self.attach_rows();
            rows.extend(self.prompt_rows(cx));
            let name = zn_ui_theme::tr(zn_i18n::MsgId::ChatAddToMessage);
            self.icon_menu("sidebar-attach-menu", name, Icon::new(IconName::Paperclip), rows, cx)
                .into_any_element()
        } else if enabled {
            menu_under(
                "sidebar-attach-menu".into(),
                &attach_menu,
                |click| {
                    IconButton::new("sidebar-composer-add", IconName::Paperclip)
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatAddToMessage))
                        .on_click(move |event, window, cx| click(event, window, cx))
                        .into_any_element()
                },
                window,
                cx,
            )
            .into_any_element()
        } else {
            IconButton::new("sidebar-composer-add", IconName::Paperclip)
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Sm)
                .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatAddToMessage))
                .disabled(true)
                .into_any_element()
        };

        let prompt_picker = prompt_button.then(|| {
            let name = zn_ui_theme::tr(zn_i18n::MsgId::ChatPromptsFromPlugins);
            let icon = Icon::from_path("icons/puzzle.svg");
            self.icon_menu(PROMPT_MENU, name, icon, self.prompt_rows(cx), cx)
        });

        let assistant_picker = dropdown(
            Face {
                id: "sidebar-assistant-btn".into(),
                name: assistant_tip,
                icon: assistant_icon(self.selected_agent().map(|a| a.kind)),
                chevron: assistant_label.is_some(),
                label: assistant_label.map(|label| (label, None)),
                warns: false,
                disabled: !enabled || agents_empty,
            },
            "Assistant".into(),
            None,
            self.assistant_rows(),
            self.menu_host(cx),
            cx,
        );

        let mut pickers = Vec::with_capacity(menus.len() + 1);
        if !has_model {
            let tip = zn_ui_theme::tr(if !is_connected {
                zn_i18n::MsgId::ChatConnectToSeeModels
            } else {
                zn_i18n::MsgId::ChatNoModelsReported
            });
            pickers.push(
                div()
                    .id("sidebar-model-disabled-wrap")
                    .flex_none()
                    .tooltip(Tooltip::text(tip))
                    .child(
                        Button::new("sidebar-model-btn", zn_ui_theme::tr(zn_i18n::MsgId::ChatModelLabel))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Sm)
                            .trailing_icon(IconName::ChevronDown)
                            .disabled(true),
                    )
                    .into_any_element(),
            );
        }
        if let Some(fit) = fit {
            for (menu, room) in menus.into_iter().zip(fit.labels) {
                let id = format!("row-option-{}", menu[0].id);
                pickers.push(self.option_menu(id, menu, room, cx).into_any_element());
            }
        }

        let (colors, radius_md, radius_xl, text_xs, text_sm) = {
            let theme = cx.theme();
            (
                theme.colors.clone(),
                theme.radius(Radius::Md),
                theme.radius(Radius::Xl),
                theme.text_size(TextSize::Xs),
                theme.text_size(TextSize::Sm),
            )
        };
        let can_send = self.can_submit_now() && typed;
        let allows_edits = self.permission_posture.allows_proposals();
        let perm_icon = if allows_edits {
            IconName::Pencil
        } else {
            IconName::Eye
        };
        let perm_text = zn_ui_theme::tr(if allows_edits {
            zn_i18n::MsgId::ChatPermSuggestEdits
        } else {
            zn_i18n::MsgId::ChatPermReadOnly
        });

        let weak_perm = cx.entity().downgrade();
        let weak_send = cx.entity().downgrade();
        let weak_enter = cx.entity().downgrade();
        let weak_paste = cx.entity().downgrade();
        let weak_stop = cx.entity().downgrade();
        let busy = self.active_turn.is_some();

        let stop_btn = busy.then(|| {
            let turn = self.active_turn.as_ref();
            let can_cancel = turn.is_some_and(|t| {
                t.cancellable && !matches!(t.phase, TurnPhase::Cancelling)
            });
            let stop_tip = zn_ui_theme::tr(
                if turn.is_some_and(|t| matches!(t.phase, TurnPhase::Cancelling)) {
                    zn_i18n::MsgId::ChatStatusStopping
                } else {
                    zn_i18n::MsgId::CommonStop
                },
            );
            IconButton::new("sidebar-stop", IconName::Square)
                .variant(ButtonVariant::Danger)
                .size(ControlSize::Sm)
                .tooltip(stop_tip)
                .disabled(!can_cancel)
                .on_click(move |_, _, cx| {
                    let _ = weak_stop.update(cx, |this, cx| {
                        this.request_cancel_turn(cx);
                    });
                })
        });
        let send_btn = (!busy || queue_button).then(|| {
            SendButton::new("sidebar-send", can_send, move |window, cx| {
                let _ = weak_send.update(cx, |this, cx| {
                    let _ = this.submit_composer(window, cx);
                });
            })
        });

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
            .child(div().flex_none().child(attach_picker))
            .children(prompt_picker.map(|picker| div().flex_none().child(picker)))
            .child(div().flex_none().child(perm_control))
            .when(self.asks_first, |row| {
                let tip = zn_ui_theme::tr(zn_i18n::MsgId::ChatAsksFirstTip);
                row.child(
                    div()
                        .id("sidebar-asks-first")
                        .debug_selector(|| "sidebar-asks-first".into())
                        .role(gpui::Role::Label)
                        .aria_label(tip.clone())
                        .tooltip(Tooltip::text(tip))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .px(px(3.))
                        .text_size(text_xs)
                        .text_color(colors.fg_muted)
                        .child(
                            Icon::new(IconName::Hand)
                                .size(IconSize::Xs)
                                .color(colors.fg_muted),
                        )
                        .when(asks_in_words, |el| {
                            el.child(zn_ui_theme::tr(zn_i18n::MsgId::ChatAsksFirst))
                        }),
                )
            })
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
                    .children(pickers),
            )
            .child({
                let weak_send_m = cx.entity().downgrade();
                div().flex_none().flex().gap(px(2.)).relative().children(stop_btn).children(send_btn).child(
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

        let has_chips_or_quotes =
            !self.context_chips.is_empty() || !self.composer_quotes.is_empty();
        let chips_el = if !has_chips_or_quotes {
            None
        } else {
            let mut chips_row = div()
                .id("sidebar-composer-chips")
                .w_full()
                .min_w_0()
                .max_h(px(70.))
                .track_scroll(&self.chips_scroll)
                .overflow_y_scroll()
                .pr(px(10.))
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(4.))
                .pb(px(2.));

            for (ix, chip) in self.context_chips.iter().enumerate() {
                let chip_id = chip.id.clone();
                let label = sanitize_display_text(&chip.label, 80, false);
                let tooltip_text = chip
                    .detail
                    .as_deref()
                    .map(|d| sanitize_display_text(d, 400, true))
                    .filter(|d| !d.is_empty());
                let leading = if chip.kind == ContextChipKind::Image
                    && let Some(path) = chip.image.clone()
                {
                    let accent = colors.accent;
                    img(path)
                        .size(px(16.))
                        .rounded(px(3.))
                        .object_fit(ObjectFit::Cover)
                        .flex_none()
                        .with_fallback(move || {
                            Icon::new(IconName::Image)
                                .size(IconSize::Xs)
                                .color(accent)
                                .into_any_element()
                        })
                        .into_any_element()
                } else {
                    let icon_name = match chip.kind {
                        ContextChipKind::Papers => IconName::FileText,
                        ContextChipKind::OpenPdf => IconName::BookOpen,
                        ContextChipKind::Selection => IconName::Quote,
                        ContextChipKind::Collection => IconName::Folder,
                        ContextChipKind::Image => IconName::Image,
                        ContextChipKind::File => IconName::File,
                    };
                    Icon::new(icon_name)
                        .size(IconSize::Xs)
                        .color(colors.accent)
                        .into_any_element()
                };
                let weak_dismiss = cx.entity().downgrade();
                let chip_el = div()
                    .id(SharedString::from(format!("context-chip-{ix}")))
                    .max_w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .pl(px(6.))
                    .pr(px(2.))
                    .py(px(2.))
                    .rounded(radius_md)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.sunken)
                    .when_some(tooltip_text, |el, tip| el.tooltip(Tooltip::text(tip)))
                    .child(leading)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(text_xs)
                            .text_color(colors.fg)
                            .child(label),
                    )
                    .child(
                        IconButton::new(
                            SharedString::from(format!("context-chip-rm-{ix}")),
                            IconName::X,
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Sm)
                        .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove))
                        .on_click(move |_, _, cx| {
                            let _ = weak_dismiss.update(cx, |this, cx| {
                                this.dismiss_chip(&chip_id, cx);
                            });
                        }),
                    );
                chips_row = chips_row.child(chip_el);
            }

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
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(radius_md)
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
                                        Icon::new(IconName::Quote)
                                            .size(IconSize::Xs)
                                            .color(colors.accent),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(text_xs)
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
                                .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatRemoveQuote))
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChatAddThisPaper),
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

            let chips_sb = render_chat_scrollbar(
                "sidebar-chips-sb",
                ScrollTarget::from(&self.chips_scroll),
                window,
                cx,
            );
            Some(
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(chips_row)
                    .child(chips_sb),
            )
        };

        let composer_sb = render_chat_scrollbar(
            "sidebar-composer-sb",
            ScrollTarget::from(&self.composer_scroll),
            window,
            cx,
        );
        let weak_box_m = cx.entity().downgrade();
        div()
            .id("sidebar-composer-wrap")
            .flex_none()
            .px(px(8.))
            .pb(px(8.))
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
                    .rounded(radius_xl)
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
                    .children(self.render_queue(window, cx))
                    .when_some(chips_el, |el, chips| el.child(chips))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .min_w_0()
                            .capture_action(move |_: &Enter, window, cx| {
                                cx.stop_propagation();
                                let _ = weak_enter.update(cx, |this, cx| {
                                    let _ = this.submit_composer(window, cx);
                                });
                            })
                            .capture_action(move |_: &Paste, _, cx| {
                                let item = cx.read_from_clipboard();
                                let handled = weak_paste
                                    .update(cx, |this, cx| this.handle_clipboard_paste(item, cx))
                                    .unwrap_or(false);
                                if handled {
                                    cx.stop_propagation();
                                }
                            })
                            .child(
                                div()
                                    .id("sidebar-composer-scroll")
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(120.))
                                    .track_scroll(&self.composer_scroll)
                                    .overflow_y_scroll()
                                    .pr(px(10.))
                                    .text_size(text_sm)
                                    .child(self.composer.clone()),
                            )
                            .child(composer_sb),
                    )
                    .child(footer_row),
            )
    }
}

impl Render for ChatSidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_approvals(window, cx);
        if std::mem::take(&mut self.prompts_gone)
            && self.menu_focus.is_focused(window)
            && self.open_menu.borrow().as_deref() == Some(PROMPT_MENU)
        {
            self.focus_composer(window, cx);
        }
        let cur_gen = zn_i18n::active_generation();
        if self.locale_gen != cur_gen {
            self.locale_gen = cur_gen;
            self.composer.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatAskLibraryPh), cx);
            });
            self.custom_name_input.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomNamePh), cx);
            });
            self.custom_exe_input.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomCommandPh), cx);
            });
            self.custom_args_input.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatCustomArgsPh), cx);
            });
            self.catalog_search_input.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatSearchAssistantsPh), cx);
            });
            self.past_search.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatPastSearchPh), cx);
            });
            self.search_folder_input.update(cx, |inp, cx| {
                inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatSearchFolderPh), cx);
            });
        }
        if self.pending_focus_composer {
            self.pending_focus_composer = false;
            self.focus_composer(window, cx);
        }
        let (colors, drop_radius) = {
            let theme = cx.theme();
            (theme.colors.clone(), theme.radius(Radius::Lg))
        };
        let accent = colors.accent;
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
        let weak_press = cx.entity().downgrade();

        let weak_drop = cx.entity().downgrade();
        let drop_highlight = self.drop_highlight;
        let covered = self.past_open && self.catalog.is_none();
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
            // The page with the previous chats covers all of it.
            .when(!covered, |el| {
                el.child(self.render_transcript_area(window, cx))
                    .child(self.render_approvals(window, cx))
                    .child(self.render_question())
                    .child(self.render_pending_edits_chip(cx))
                    .child(self.render_privacy_notice(cx))
                    .child(self.render_above_composer_bar(cx))
                    .child(if let Some(sign_in) = self.sign_in.clone() {
                        self.render_sign_in_card(&sign_in, cx).into_any_element()
                    } else {
                        self.render_composer(window, cx).into_any_element()
                    })
            })
            .when(
                self.proposals_open && !self.settings_open && self.catalog.is_none(),
                |el| el.child(self.render_proposals_overlay(window, cx)),
            )
            .when(self.settings_open && self.catalog.is_none(), |el| {
                el.child(self.render_settings_overlay(window, cx))
            })
            .when(self.past_open && self.catalog.is_none(), |el| {
                el.child(self.render_past_chats(window, cx))
            })
            .when_some(self.catalog.clone(), |el, catalog| {
                el.child(self.render_catalog_overlay(&catalog, window, cx))
            });

        let pane = div()
            .id("zn-chat-sidebar-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .bg(colors.bg)
            // Typed strictly to ExternalPaths so unknown drag types (e.g. Zinc papers)
            // bubble cleanly to the host app.
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_dashed().border_color(accent)
            })
            .on_drop(move |paths: &ExternalPaths, _, cx| {
                let _ = weak_drop.update(cx, |this, cx| {
                    this.handle_external_paths_drop(paths.paths().to_vec(), cx);
                });
            })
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
                    // A press anywhere gives the pane the keys; a control under it may take them
                    // on. By position, because the pages over the conversation block hit tests.
                    move |bounds, _, window, _| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture || !bounds.contains(&event.position)
                            {
                                return;
                            }
                            let _ = weak_press.update(cx, |this, cx| {
                                this.escape_armed = None;
                                if !this.pane_focus.contains_focused(window, cx) {
                                    window.focus(&this.pane_focus, cx);
                                }
                            });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(self.render_header(cx))
            .child(main_body)
            .when(drop_highlight, |el| {
                el.child(
                    div()
                        .id("sidebar-drop-outline")
                        .absolute()
                        .inset(px(3.))
                        .rounded(drop_radius)
                        .border_2()
                        .border_dashed()
                        .border_color(accent)
                        .bg(accent.opacity(0.06)),
                )
            });
        // Tab and Shift-Tab stay in the pane. The key handler sits outside the scope, so that
        // it hears the keys both when the pane itself and when something in it has focus.
        let weak_keys = cx.entity().downgrade();
        div()
            .size_full()
            .key_context(PANE_KEY_CONTEXT)
            .on_key_down(move |event, window, cx| {
                let _ = weak_keys.update(cx, |this, cx| this.handle_pane_key(event, window, cx));
            })
            .child(
                FocusScope::new(&self.pane_focus)
                    .trap()
                    .size_full()
                    .child(pane),
            )
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;

    #[test]
    fn equal_steps_are_counted_and_a_running_one_stands_alone() {
        let call = |label: &str, done: bool| ToolCallView {
            id: "t".into(),
            label: label.into(),
            done,
            name: String::new(),
            failed: false,
            summary: None,
        };
        let steps = joined_steps(&[
            call("Read paper", true),
            call("Read paper", true),
            call("Viewed figure", true),
            call("Read paper", true),
            call("Read paper", false),
            call("Waiting for your answer", false),
        ]);
        let shown: Vec<_> = steps
            .iter()
            .map(|(label, times, state)| (label.as_str(), *times, *state))
            .collect();
        assert_eq!(
            shown,
            [
                ("Read paper", 2, StepLook::Done),
                ("Viewed figure", 1, StepLook::Done),
                ("Read paper", 1, StepLook::Done),
                ("Reading paper", 1, StepLook::Working),
                ("Waiting for your answer", 1, StepLook::Working),
            ]
        );
    }
}
