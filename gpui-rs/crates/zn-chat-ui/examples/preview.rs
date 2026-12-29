//! Fast standalone preview window for `ChatSidebarView` (`zn-chat-ui`).
//!
//! Usage:
//!   preview [off|choose|connecting|connected|streaming|permission|edits|settings] [--dark] [--width 360]

use std::collections::BTreeMap;

use ely_core::theme::{Mode, Palette, Theme};
use gpui::{App, AppContext as _, Bounds, Pixels, WindowBounds, WindowOptions, px, rgb, size};
use zn_chat_ui::{
    ActiveTurnState, AddonDownloadView, AddonSetupPhase, AddonSetupView, AgentAuthStatus,
    AgentConnectionState, AgentDescriptor, AgentProviderKind, ChatContextSnapshot, ChatMessageSpec,
    ChatQuoteItem, ChatRole, ChatScopeMode, ChatSidebarConfig, ChatSidebarSnapshot,
    ChatSidebarView, ChatSourceSpec, ChatStreamStatus, CitationKind, CitationPreview, ModelOption,
    PendingPermissionRequest, PermissionPosture, ProposalActionView, ProposalReviewItem,
    ProposalReviewStatus, SelectionItemRef, ToolCallView, TrustWarningState, TrustedCitations,
    TurnPhase,
};

fn apply_zinc_palette(dark: bool, cx: &mut App) {
    let mode = if dark { Mode::Dark } else { Mode::Light };
    let mut p = if dark {
        Palette::dark(false)
    } else {
        Palette::light(false)
    };
    if dark {
        p.bg = rgb(0x16191F).into();
        p.surface = rgb(0x1E232C).into();
        p.sunken = rgb(0x12151A).into();
        p.overlay = rgb(0x232934).into();
        p.hover = rgb(0x272F3C).into();
        p.active = rgb(0x2D3645).into();
        p.border = rgb(0x2E3543).into();
        p.border_strong = rgb(0x3B4456).into();
        p.fg = rgb(0xE8ECF2).into();
        p.fg_muted = rgb(0x9BA4B5).into();
        p.fg_subtle = rgb(0x8B95A7).into();
        p.accent = rgb(0x5B93EC).into();
        p.accent_hover = rgb(0xA9C4F0).into();
        p.on_accent = rgb(0x0E1624).into();
        p.focus = rgb(0x5B93EC).into();
        p.link = rgb(0x5B93EC).into();
        p.success = rgb(0x74D498).into();
        p.warning = rgb(0xE8C76A).into();
        p.danger = rgb(0xE56B60).into();
        p.success_subtle = rgb(0x1B3B28).into();
        p.warning_subtle = rgb(0x3D3219).into();
    } else {
        p.bg = rgb(0xFFFFFF).into();
        p.surface = rgb(0xFFFFFF).into();
        p.sunken = rgb(0xF3F5F8).into();
        p.overlay = rgb(0xFFFFFF).into();
        p.hover = rgb(0xF1F4F9).into();
        p.active = rgb(0xE8EDF5).into();
        p.border = rgb(0xE2E6ED).into();
        p.border_strong = rgb(0xC9D1DE).into();
        p.fg = rgb(0x1A1F29).into();
        p.fg_muted = rgb(0x5B6475).into();
        p.fg_subtle = rgb(0x636C7E).into();
        p.accent = rgb(0x2F6FDC).into();
        p.accent_hover = rgb(0x1D467F).into();
        p.on_accent = rgb(0xFFFFFF).into();
        p.focus = rgb(0x2F6FDC).into();
        p.link = rgb(0x2F6FDC).into();
        p.success = rgb(0x1F6B3B).into();
        p.warning = rgb(0x805B10).into();
        p.danger = rgb(0xC6352E).into();
        p.success_subtle = rgb(0xE7F6EC).into();
        p.warning_subtle = rgb(0xFAF2D8).into();
    }
    Theme::set_palette(mode, Some(p), cx);
    Theme::set_mode_now(mode, cx);
}

fn sample_agents() -> Vec<AgentDescriptor> {
    vec![
        AgentDescriptor {
            id: "claude-acp".into(),
            display_name: "Claude Code".into(),
            kind: AgentProviderKind::ClaudeCode,
            installed: true,
            acp_supported: true,
            auth_status: AgentAuthStatus::SignedIn {
                method: "Existing sign-in".into(),
            },
            version: None,
            models: vec![
                ModelOption {
                    id: "sonnet-5-6".into(),
                    label: "Sonnet 5.6".into(),
                    note: None,
                },
                ModelOption {
                    id: "opus-5-6".into(),
                    label: "Opus 5.6".into(),
                    note: None,
                },
            ],
            missing_adapter_steps: None,
            upstream_url: None,
        },
        AgentDescriptor {
            id: "antigravity-acp".into(),
            display_name: "Antigravity".into(),
            kind: AgentProviderKind::Antigravity,
            installed: true,
            acp_supported: true,
            auth_status: AgentAuthStatus::Unknown,
            version: None,
            models: vec![ModelOption {
                id: "gemini-neon".into(),
                label: "Gemini Neon Experimental High".into(),
                note: None,
            }],
            missing_adapter_steps: None,
            upstream_url: None,
        },
        AgentDescriptor {
            id: "codex-acp".into(),
            display_name: "Codex".into(),
            kind: AgentProviderKind::Codex,
            installed: true,
            acp_supported: false,
            auth_status: AgentAuthStatus::Unavailable {
                reason: "Needs an add-on".into(),
            },
            version: None,
            models: vec![],
            missing_adapter_steps: Some(
                "Install the Codex ACP add-on with npm, then click Refresh assistants.".into(),
            ),
            upstream_url: Some("https://github.com/agentclientprotocol/codex-acp".into()),
        },
    ]
}

fn sample_snapshot(state: &str) -> (ChatSidebarSnapshot, bool, bool) {
    let base_context = ChatContextSnapshot {
        selected_items: vec![SelectionItemRef {
            item_key: "SY002ED3".into(),
            title: "Automated grading of histopathological slides using transformers".into(),
            creators_summary: Some("Chen D, Das M".into()),
            year: Some(2026),
        }],
        active_reader: None,
        include_in_prompt: true,
    };
    let sources = vec![ChatSourceSpec {
        item_key: "SY002ED3".into(),
        title: "Automated grading of histopathological slides using transformers".into(),
        locator: None,
        snippet: None,
        creators_summary: None,
        year: Some(2026),
    }];
    let digest = "b1a3520000000000000000000000000000000000000000000000000000f88fe6".to_owned();
    let base = ChatSidebarSnapshot {
        rev: 1,
        controller_attached: true,
        ai_chat_enabled: true,
        agents: sample_agents(),
        selected_agent_id: Some("claude-acp".into()),
        selected_model_id: None,
        permission_posture: PermissionPosture::ReadAndProposals,
        scope_mode: ChatScopeMode::SelectedItems,
        scope_item_count: 1,
        selected_item_count: 1,
        sources_total_count: 1,
        trust_warning: TrustWarningState {
            required: true,
            acknowledged: true,
            acknowledged_agent_id: Some("claude-acp".into()),
            ..Default::default()
        },
        connection: AgentConnectionState::Disconnected,
        context: base_context,
        trusted_citations: TrustedCitations::from_keys(["SY002ED3"]),
        citation_previews: BTreeMap::from([(
            "cite:SY002ED3#p=2".to_owned(),
            CitationPreview {
                kind: CitationKind::Page,
                short_label: "Chen 2026, p. 2".to_owned(),
                paper_title: "Automated grading of histopathological slides using transformers"
                    .to_owned(),
                section: Some("Methods".to_owned()),
                page_label: Some("p. 2".to_owned()),
                quote: Some(
                    "Cohort #11986 comprises 1,240 whole-slide images scored by two pathologists."
                        .to_owned(),
                ),
            },
        )]),
        sources,
        ..Default::default()
    };

    let sample_answer = vec![
        ChatMessageSpec::new(
            "u-1",
            ChatRole::User,
            "You",
            "What is this paper about in one sentence? Then suggest the tag zinc-chat-test.",
        ),
        ChatMessageSpec {
            id: "a-1".into(),
            role: ChatRole::Assistant,
            sender: "Claude Code".into(),
            markdown: "This study evaluates transformer models for automated grading of \
                       histopathological slides in cohort #11986 ([Chen & Das, 2026](cite:SY002ED3#p=2)).\n\n\
                       I suggested the tag `zinc-chat-test` for your review."
                .into(),
            status: ChatStreamStatus::Complete,
            tool_calls: vec![
                ToolCallView {
                    id: "t1".into(),
                    name: "get_item".into(),
                    label: "Read paper details".into(),
                    done: true,
                    failed: false,
                    summary: None,
                },
                ToolCallView {
                    id: "t2".into(),
                    name: "propose_add_tags".into(),
                    label: "Suggested tags".into(),
                    done: true,
                    failed: false,
                    summary: None,
                },
            ],
            quotes: vec![],
        },
    ];

    match state {
        "off" => (
            ChatSidebarSnapshot {
                ai_chat_enabled: false,
                agents: vec![],
                selected_agent_id: None,
                ..base
            },
            false,
            false,
        ),
        "addon-checking" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Disconnected,
                addon_setup: Some(AddonSetupView {
                    agent_id: "codex-acp".into(),
                    phase: AddonSetupPhase::Checking,
                }),
                ..base
            },
            false,
            false,
        ),
        "addon-consent" => (
            ChatSidebarSnapshot {
                agents: vec![
                    AgentDescriptor {
                        id: "claude-acp".into(),
                        display_name: "Claude Code".into(),
                        kind: AgentProviderKind::ClaudeCode,
                        installed: true,
                        acp_supported: false,
                        auth_status: AgentAuthStatus::Unavailable {
                            reason: "Needs an add-on".into(),
                        },
                        version: None,
                        models: vec![],
                        missing_adapter_steps: Some(
                            "Install @agentclientprotocol/claude-agent-acp with npm.".into(),
                        ),
                        upstream_url: Some(
                            "https://github.com/agentclientprotocol/claude-agent-acp".into(),
                        ),
                    },
                    AgentDescriptor {
                        id: "codex-acp".into(),
                        display_name: "Codex".into(),
                        kind: AgentProviderKind::Codex,
                        installed: true,
                        acp_supported: false,
                        auth_status: AgentAuthStatus::Unavailable {
                            reason: "Needs an add-on".into(),
                        },
                        version: None,
                        models: vec![],
                        missing_adapter_steps: Some(
                            "Install @agentclientprotocol/codex-acp with npm.".into(),
                        ),
                        upstream_url: Some(
                            "https://github.com/agentclientprotocol/codex-acp".into(),
                        ),
                    },
                ],
                connection: AgentConnectionState::Disconnected,
                addon_setup: Some(AddonSetupView {
                    agent_id: "claude-acp".into(),
                    phase: AddonSetupPhase::Consent {
                        items: vec![
                            AddonDownloadView {
                                name: "@agentclientprotocol/claude-agent-acp".into(),
                                version: "0.120.1".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(18 * 1024 * 1024),
                            },
                            AddonDownloadView {
                                name: "Bun".into(),
                                version: "1.5.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(79 * 1024 * 1024),
                            },
                            AddonDownloadView {
                                name: "@agentclientprotocol/sdk".into(),
                                version: "0.4.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(1_200 * 1024),
                            },
                            AddonDownloadView {
                                name: "@anthropic-ai/sdk".into(),
                                version: "0.52.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(2_400 * 1024),
                            },
                            AddonDownloadView {
                                name: "zod".into(),
                                version: "3.25.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(640 * 1024),
                            },
                            AddonDownloadView {
                                name: "undici".into(),
                                version: "7.8.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(920 * 1024),
                            },
                            AddonDownloadView {
                                name: "semver".into(),
                                version: "7.7.1".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: None,
                            },
                        ],
                        total_bytes: Some((18 * 1024 + 79 * 1024 + 1_200 + 2_400 + 640 + 920) * 1024),
                        folder: r"C:\Users\example\AppData\Roaming\Zinc\ai-chat\addons\claude-acp"
                            .into(),
                    },
                }),
                ..base
            },
            false,
            false,
        ),
        "addon-download" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Disconnected,
                addon_setup: Some(AddonSetupView {
                    agent_id: "codex-acp".into(),
                    phase: AddonSetupPhase::Downloading {
                        received_bytes: 12 * 1024 * 1024,
                        total_bytes: Some(21 * 1024 * 1024),
                    },
                }),
                ..base
            },
            false,
            false,
        ),
        "addon-failed" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Disconnected,
                addon_setup: Some(AddonSetupView {
                    agent_id: "codex-acp".into(),
                    phase: AddonSetupPhase::Failed {
                        message: "Checksum did not match for one file. Nothing was installed."
                            .into(),
                    },
                }),
                ..base
            },
            false,
            false,
        ),
        "choose" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Disconnected,
                ..base
            },
            false,
            false,
        ),
        "connecting" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Connecting,
                ..base
            },
            false,
            false,
        ),
        "streaming" => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![
                    ChatMessageSpec::new("u-1", ChatRole::User, "You", "Summarise this paper"),
                    ChatMessageSpec {
                        id: "a-1".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: "Reading the methods section now…".into(),
                        status: ChatStreamStatus::Streaming,
                        tool_calls: vec![ToolCallView {
                            id: "t1".into(),
                            name: "get_fulltext".into(),
                            label: "Read full text".into(),
                            done: false,
                            failed: false,
                            summary: None,
                        }],
                        quotes: vec![],
                    },
                ],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-1".into(),
                    streaming_message_id: Some("a-1".into()),
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                }),
                ..base
            },
            false,
            false,
        ),
        "permission" => (
            ChatSidebarSnapshot {
                selected_agent_id: Some("antigravity-acp".into()),
                selected_model_id: Some("gemini-neon".into()),
                trust_warning: TrustWarningState {
                    required: true,
                    acknowledged: true,
                    acknowledged_agent_id: Some("antigravity-acp".into()),
                    ..Default::default()
                },
                connection: AgentConnectionState::Connected {
                    agent_name: "Antigravity".into(),
                    protocol_version: Some("1".into()),
                },
                messages: sample_answer,
                pending_permissions: vec![PendingPermissionRequest {
                    request_id: 7,
                    tool_call_id: "tc-7".into(),
                    title: "MCP Tool get_item".into(),
                    allow_once_available: true,
                }],
                ..base
            },
            false,
            false,
        ),
        "edits" => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: sample_answer,
                proposals: vec![
                    ProposalReviewItem {
                        proposal_id: "p-1".into(),
                        session_id: "s-1".into(),
                        target_library_id: "1".into(),
                        target_item_key: "SY002ED3".into(),
                        target_title: Some(
                            "Automated grading of histopathological slides using transformers"
                                .into(),
                        ),
                        target_attachment_key: None,
                        action: ProposalActionView::AddTags {
                            tags: vec!["zinc-chat-test".into()],
                        },
                        base_version: "1".into(),
                        rationale: Some("Matches the requested test tag.".into()),
                        created_at_ms: 1000,
                        digest: digest.clone(),
                        status: ProposalReviewStatus::Pending,
                    },
                    ProposalReviewItem {
                        proposal_id: "p-2".into(),
                        session_id: "s-1".into(),
                        target_library_id: "1".into(),
                        target_item_key: "SY002ED3".into(),
                        target_title: Some(
                            "Automated grading of histopathological slides using transformers"
                                .into(),
                        ),
                        target_attachment_key: None,
                        action: ProposalActionView::UpdateItem {
                            fields: BTreeMap::from([("place".into(), "London".into())]),
                        },
                        base_version: "1".into(),
                        rationale: None,
                        created_at_ms: 1001,
                        digest,
                        status: ProposalReviewStatus::Stale {
                            expected_version: "1".into(),
                            actual_version: "2".into(),
                        },
                    },
                ],
                ..base
            },
            false,
            true,
        ),
        "quotes" => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![ChatMessageSpec {
                    id: "u-q".into(),
                    role: ChatRole::User,
                    sender: "You".into(),
                    markdown: "How does this compare to cohort 2?".into(),
                    status: ChatStreamStatus::Complete,
                    tool_calls: vec![],
                    quotes: vec![ChatQuoteItem {
                        cite_uri: "cite:SY002ED3#L120-L124".into(),
                        item_key: "SY002ED3".into(),
                        locator: Some("L120-L124".into()),
                        short_label: "Chen 2026, p. 4".into(),
                        paper_title:
                            "Automated grading of histopathological slides using transformers"
                                .into(),
                        section: Some("Results".into()),
                        page_label: Some("p. 4".into()),
                        text: "The transformer model reached 0.91 weighted kappa across three \
                               independent hospital cohorts."
                            .into(),
                        context_before: None,
                        context_after: None,
                        is_figure: false,
                        out_of_scope: false,
                    }],
                }],
                ..base
            },
            false,
            false,
        ),
        "settings" => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                ..base
            },
            true,
            false,
        ),
        "citations" => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                citation_previews: BTreeMap::from([
                    (
                        "cite:SY002ED3#L12".to_owned(),
                        CitationPreview {
                            kind: CitationKind::Line,
                            short_label: "p. 1".to_owned(),
                            paper_title: "Attention Is All You Need".to_owned(),
                            section: Some("1".to_owned()),
                            page_label: Some("p. 1".to_owned()),
                            quote: Some(
                                "Our model achieves 28.4 BLEU on the WMT 2014 English-to-German translation task."
                                    .to_owned(),
                            ),
                        },
                    ),
                    (
                        "cite:SY002ED3#tbl=2".to_owned(),
                        CitationPreview {
                            kind: CitationKind::Table,
                            short_label: "Table 2".to_owned(),
                            paper_title: "Attention Is All You Need".to_owned(),
                            section: Some("5".to_owned()),
                            page_label: Some("p. 8".to_owned()),
                            quote: Some(
                                "Table 2. The Transformer achieves better BLEU scores than previous state-of-the-art models."
                                    .to_owned(),
                            ),
                        },
                    ),
                    (
                        "cite:SY002ED3#fig=1".to_owned(),
                        CitationPreview {
                            kind: CitationKind::Figure,
                            short_label: "Fig. 1".to_owned(),
                            paper_title: "Attention Is All You Need".to_owned(),
                            section: Some("3.1".to_owned()),
                            page_label: Some("p. 3".to_owned()),
                            quote: Some(
                                "Figure 1. The Transformer - model architecture."
                                    .to_owned(),
                            ),
                        },
                    ),
                ]),
                messages: vec![
                    ChatMessageSpec::new(
                        "u-1",
                        ChatRole::User,
                        "You",
                        "Give me the BLEU score, results table, and architecture figure.",
                    ),
                    ChatMessageSpec {
                        id: "a-1".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: "- **Score in the text:** the abstract reports 28.4 ([p. 1](cite:SY002ED3#L12)). Section 6.1 repeats it.\n- **Results table:** [Table 2](cite:SY002ED3#tbl=2) compares both models.\n  - nested *point* with `code` [Fig. 1](cite:SY002ED3#fig=1)\n\n| Model | BLEU |\n|---|---|\n| big | 28.4 [Table 2](cite:SY002ED3#tbl=2) |"
                            .into(),
                        status: ChatStreamStatus::Complete,
                        tool_calls: vec![
                            ToolCallView {
                                id: "t1".into(),
                                name: "search_passages".into(),
                                label: "Searched your papers".into(),
                                done: true,
                                failed: false,
                                summary: None,
                            },
                            ToolCallView {
                                id: "t2".into(),
                                name: "read_paper".into(),
                                label: "Read paper".into(),
                                done: true,
                                failed: false,
                                summary: None,
                            },
                        ],
                        quotes: vec![],
                    },
                ],
                ..base
            },
            false,
            false,
        ),
        _ => (
            ChatSidebarSnapshot {
                selected_model_id: Some("sonnet-5-6".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: sample_answer,
                proposals: vec![ProposalReviewItem {
                    proposal_id: "p-1".into(),
                    session_id: "s-1".into(),
                    target_library_id: "1".into(),
                    target_item_key: "SY002ED3".into(),
                    target_title: Some(
                        "Automated grading of histopathological slides using transformers".into(),
                    ),
                    target_attachment_key: None,
                    action: ProposalActionView::AddTags {
                        tags: vec!["zinc-chat-test".into()],
                    },
                    base_version: "1".into(),
                    rationale: None,
                    created_at_ms: 1000,
                    digest,
                    status: ProposalReviewStatus::Pending,
                }],
                ..base
            },
            false,
            false,
        ),
    }
}

fn main() {
    let mut state = "connected".to_owned();
    let mut dark = false;
    let mut width_px: f32 = 360.0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dark" => dark = true,
            "--width" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    width_px = n.clamp(240.0, 960.0);
                }
            }
            other if !other.starts_with('-') => state = other.to_owned(),
            _ => {}
        }
    }

    let (snapshot, open_settings, open_edits) = sample_snapshot(&state);
    let title = format!(
        "Zinc AI Chat Preview ({state}, {})",
        if dark { "dark" } else { "light" }
    );

    gpui_platform::application()
        .with_assets(ely_core::Assets)
        .run(move |cx: &mut App| {
            if let Err(err) = ely_core::init(cx) {
                eprintln!("preview: ely_core::init error: {err}");
            }
            apply_zinc_palette(dark, cx);
            let bounds = Bounds::centered(None, size(Pixels::from(width_px), px(820.)), cx);
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(title.into()),
                        ..Default::default()
                    }),
                    show: true,
                    focus: false,
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        let mut v = ChatSidebarView::new(
                            window,
                            cx,
                            ChatSidebarConfig {
                                initial_snapshot: snapshot,
                                ..Default::default()
                            },
                        );
                        if state == "quotes" {
                            v.add_composer_quotes(
                                vec![
                                    ChatQuoteItem {
                                        cite_uri: "cite:SY002ED3#fig=2".into(),
                                        item_key: "SY002ED3".into(),
                                        locator: Some("fig=2".into()),
                                        short_label: "Fig. 2".into(),
                                        paper_title: "Automated grading of histopathological slides using transformers".into(),
                                        section: Some("Results".into()),
                                        page_label: Some("p. 5".into()),
                                        text: "Confusion matrices across grades 1–4.".into(),
                                        context_before: None,
                                        context_after: None,
                                        is_figure: true,
                                        out_of_scope: false,
                                    },
                                    ChatQuoteItem {
                                        cite_uri: "cite:OTHR9999#p=7".into(),
                                        item_key: "OTHR9999".into(),
                                        locator: Some("p=7".into()),
                                        short_label: "Patel 2025, p. 7".into(),
                                        paper_title: "External cohort validation".into(),
                                        section: Some("Discussion".into()),
                                        page_label: Some("p. 7".into()),
                                        text: "External staining shifted calibration slightly.".into(),
                                        context_before: None,
                                        context_after: None,
                                        is_figure: false,
                                        out_of_scope: true,
                                    },
                                ],
                                window,
                                cx,
                            );
                        }
                        if open_settings {
                            v.set_settings_open(true, cx);
                        }
                        if open_edits {
                            v.set_proposals_open(true, cx);
                        }
                        v
                    })
                },
            );
            cx.spawn(async move |_| {
                if let Err(err) = opened.await {
                    eprintln!("preview: open_window error: {err:#}");
                }
            })
            .detach();
        });
}
