//! Fast standalone preview window for `ChatSidebarView` (`zn-chat-ui`).
//!
//! Usage:
//!   preview [off|choose|connecting|connected|streaming|permission|ask|ask-form|edits|settings|rich|rich-streaming] [--dark] [--width 360]

use std::collections::BTreeMap;

use ely_core::theme::{Mode, Palette, Theme};
use gpui::{App, AppContext as _, Bounds, Pixels, WindowBounds, WindowOptions, rgb, size};
use zn_chat_ui::{
    ActiveTurnState, AddonDownloadView, AddonSetupPhase, AddonSetupView, AgentAuthStatus,
    AgentConnectionState, AgentDescriptor, AgentProviderKind, CatalogEntryState, CatalogEntryView,
    CatalogView, ChatContextSnapshot, ChatMessageSpec, ChatQuoteItem, ChatRole, ChatScopeMode,
    ChatSidebarConfig, ChatSidebarSnapshot, ChatSidebarView, ChatSourceSpec, ChatStreamStatus,
    CitationKind, CitationPreview, ContextChipKind, ContextChipView, DynamicConfigChoiceView, DynamicConfigKindView,
    DynamicConfigOptionView,
    PendingChangeView, PendingPermissionRequest, PendingQuestionView, PermissionChoiceKind,
    PermissionChoiceView, PermissionPosture, ProposalActionView, ProposalReviewItem,
    ProposalReviewStatus, QuestionFieldKindView, QuestionFieldView, QuestionOptionView,
    SelectionItemRef, SignInMethodView, SignInView, ToolCallView, TrustWarningState,
    TrustedCitations, TurnPhase,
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

fn sample_options() -> Vec<DynamicConfigOptionView> {
    let option = |id: &str, name: &str, category: &str, values: &[(&str, &str, &str)]| {
        DynamicConfigOptionView {
            id: id.into(),
            name: name.into(),
            description: None,
            category: Some(category.into()),
            kind: DynamicConfigKindView::Select {
                current_value: values[0].0.into(),
                choices: values
                    .iter()
                    .map(|(value, label, description)| DynamicConfigChoiceView {
                        value: (*value).into(),
                        label: (*label).into(),
                        description: Some((*description).into()),
                        group: None,
                    })
                    .collect(),
            },
        }
    };
    vec![
        option(
            "mode",
            "Mode",
            "mode",
            &[
                ("default", "Always Ask", "Asks before it changes anything"),
                ("plan", "Plan", "Reads and plans, changes nothing"),
                ("bypassPermissions", "Bypass permissions", "Never asks"),
            ],
        ),
        option(
            "model",
            "Model",
            "model",
            &[
                ("sonnet-5-6", "Sonnet 5.6", "For everyday tasks"),
                ("opus-5-6", "Opus 5.6", "For complex tasks"),
            ],
        ),
        option(
            "effort",
            "Effort",
            "thought_level",
            &[("high", "High", "Thinks longer"), ("low", "Low", "Answers sooner")],
        ),
    ]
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
            programs: Vec::new(),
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
            programs: Vec::new(),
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
            programs: Vec::new(),
            missing_adapter_steps: Some(
                "Install the Codex ACP add-on with npm, then click Refresh assistants.".into(),
            ),
            upstream_url: Some("https://github.com/agentclientprotocol/codex-acp".into()),
        },
    ]
}

fn sample_catalog_entries() -> Vec<CatalogEntryView> {
    vec![
        CatalogEntryView {
            id: "codex-acp".into(),
            name: "Codex
               ".into(),
                    
            publisher: "OpenAI".into(),
            description: "Coding and research assistant that reads your papers and suggests library edits.".into(),
            state: CatalogEntryState::Available,
        },
        CatalogEntryView {
            id: "claude-acp".into(),
            name: "Claud
               e Code".into(),
                    
            publisher: "Anthropic".into(),
            description: "Deep reading, synthesis, and careful citation checking across your whole library.".into(),
            state: CatalogEntryState::Found,
        },
        CatalogEntryView {
            id: "antigravity-acp".into(),
            name: "Antigravity".into(),
            publisher: "Google".into(),
            description: "Fast assistant for searching passages and summarizing figures.".into(),
            state: CatalogEntryState::Added,
        },
        CatalogEntryView {
            id: "goose-acp".into(),
            name: "Goose".into(),
            publisher: "Block".into(),
            description: "Local open-source agent with extensible research tools.".into(),
            state: CatalogEntryState::Available,
        },
        CatalogEntryView {
            id: "legacy-agent".into(),
            name: "Legacy Agent".into(),
            publisher: "Example Labs".into(),
            description: "Older assistant build.".into(),
            state: CatalogEntryState::Unavailable {
                reason: "Not supported on Windows".into(),
            },
        },
    ]
}

fn sample_thumb_png() -> Option<std::path::PathBuf> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFF_u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1_u32, 0_u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut buf = Vec::with_capacity(4 + data.len());
        buf.extend_from_slice(tag);
        buf.extend_from_slice(data);
        out.extend_from_slice(&crc32(&buf).to_be_bytes());
    }
    let w = 16_u32;
    let h = 16_u32;
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for y in 0..h {
        raw.push(0); // no filter
        for x in 0..w {
            let r = 47 + ((x * 8) as u8);
            let g = 111 + ((y * 6) as u8);
            let b = 220_u8;
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    // Single uncompressed DEFLATE block wrapped in zlib header + Adler32.
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    let path = std::env::temp_dir().join("zinc-chat-preview-thumb.png");
    std::fs::write(&path, png).ok()?;
    Some(path)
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
        config_options: sample_options(),
        permission_posture: PermissionPosture::ReadAndProposals,
        scope_mode: ChatScopeMode::WholeLibrary,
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
                        programs: Vec::new(),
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
                        programs: Vec::new(),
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
        "choose" => {
            let mut agents = sample_agents();
            agents.push(AgentDescriptor {
                id: "missing-agent".into(),
                display_name: "Not Installed Agent".into(),
                kind: AgentProviderKind::Custom,
                installed: false,
                acp_supported: false,
                auth_status: AgentAuthStatus::Unavailable {
                    reason: "Not installed".into(),
                },
                version: None,
                programs: Vec::new(),
                missing_adapter_steps: None,
                upstream_url: None,
            });
            (
                ChatSidebarSnapshot {
                    agents,
                    connection: AgentConnectionState::Disconnected,
                    ..base
                },
                false,
                false,
            )
        }
        "thinking" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                scope_item_count: 142,
                selected_item_count: 0,
                trusted_citations: TrustedCitations::whole_library(),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![ChatMessageSpec::new(
                    "u-1",
                    ChatRole::User,
                    "You",
                    "Compare the sample sizes across my transformer pathology papers.",
                )],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-think".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::Thinking,
                    cancellable: true,
                }),
                ..base
            },
            false,
            false,
        ),
        "tool" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                scope_item_count: 142,
                selected_item_count: 0,
                trusted_citations: TrustedCitations::whole_library(),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![
                    ChatMessageSpec::new(
                        "u-1",
                        ChatRole::User,
                        "You",
                        "Find papers mentioning weighted kappa above 0.90.",
                    ),
                    ChatMessageSpec {
                        id: "a-1".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: "Looking through your library for evaluation metrics.".into(),
                        status: ChatStreamStatus::Streaming,
                        tool_calls: vec![ToolCallView {
                            id: "t1".into(),
                            name: "search_passages".into(),
                            label: "Searched your papers".into(),
                            done: false,
                            failed: false,
                            summary: None,
                        }],
                        quotes: vec![],
                    },
                ],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-tool".into(),
                    streaming_message_id: Some("a-1".into()),
                    phase: TurnPhase::WaitingTool {
                        label: "Searched your papers".into(),
                    },
                    cancellable: true,
                }),
                ..base
            },
            false,
            false,
        ),
        "approval" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                scope_item_count: 142,
                selected_item_count: 0,
                trusted_citations: TrustedCitations::whole_library(),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![ChatMessageSpec::new(
                    "u-1",
                    ChatRole::User,
                    "You",
                    "Tag my transformer pathology papers and add a summary note.",
                )],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-approve".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::WaitingTool {
                        label: "Suggested tags".into(),
                    },
                    cancellable: true,
                }),
                pending_changes: vec![
                    PendingChangeView {
                        id: "chg-1".into(),
                        title: "Add tags".into(),
                        details: vec![
                            (
                                "Paper".into(),
                                "Automated grading of histopathological slides using transformers"
                                    .into(),
                            ),
                            ("Tags".into(), "pathology, transformers, review".into()),
                            (
                                "Why".into(),
                                "The paper evaluates transformer architectures on whole-slide \
                                 images scored by two pathologists. Adding these tags groups it \
                                 with your other digital pathology studies so it appears in your \
                                 systematic review filter and future comparisons."
                                    .into(),
                            ),
                        ],
                        destructive: false,
                        alone: false,
                        plugin: false,
                    },
                    PendingChangeView {
                        id: "chg-2".into(),
                        title: "Add note".into(),
                        details: vec![
                            (
                                "Paper".into(),
                                "Automated grading of histopathological slides using transformers"
                                    .into(),
                            ),
                            ("Note".into(), "Cohort of 1,240 whole-slide images.".into()),
                        ],
                        destructive: false,
                        alone: false,
                        plugin: false,
                    },
                ],
                ..base
            },
            false,
            false,
        ),
        "approval-danger" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                scope_item_count: 142,
                selected_item_count: 0,
                trusted_citations: TrustedCitations::whole_library(),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![ChatMessageSpec::new(
                    "u-1",
                    ChatRole::User,
                    "You",
                    "Remove the old draft tag from this paper.",
                )],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-danger".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::WaitingTool {
                        label: "Suggested tag removal".into(),
                    },
                    cancellable: true,
                }),
                pending_changes: vec![
                    PendingChangeView {
                        id: "chg-d1".into(),
                        title: "Remove tags".into(),
                        details: vec![
                            (
                                "Paper".into(),
                                "Automated grading of histopathological slides using transformers"
                                    .into(),
                            ),
                            ("Removing".into(), "draft-v1, to-read".into()),
                        ],
                        destructive: true,
                        alone: false,
                        plugin: false,
                    },
                    PendingChangeView {
                        id: "chg-d2".into(),
                        title: "Add tags".into(),
                        details: vec![("Tags".into(), "final".into())],
                        destructive: false,
                        alone: false,
                        plugin: false,
                    },
                ],
                ..base
            },
            false,
            false,
        ),
        "catalog" => (
            ChatSidebarSnapshot {
                catalog: Some(CatalogView::Ready {
                    entries: sample_catalog_entries(),
                }),
                ..base
            },
            false,
            false,
        ),
        "catalog-search-empty" => (
            ChatSidebarSnapshot {
                catalog: Some(CatalogView::Ready {
                    entries: sample_catalog_entries(),
                }),
                ..base
            },
            false,
            false,
        ),
        "catalog-failed" => (
            ChatSidebarSnapshot {
                catalog: Some(CatalogView::Failed {
                    message: "Could not reach the assistant list. Check your connection and try again."
                        .into(),
                }),
                ..base
            },
            false,
            false,
        ),
        "catalog-install" => (
            ChatSidebarSnapshot {
                catalog: Some(CatalogView::Ready {
                    entries: sample_catalog_entries(),
                }),
                addon_setup: Some(AddonSetupView {
                    agent_id: "codex-acp".into(),
                    phase: AddonSetupPhase::Consent {
                        items: vec![
                            AddonDownloadView {
                                name: "@agentclientprotocol/codex-acp".into(),
                                version: "0.24.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(14 * 1024 * 1024),
                            },
                            AddonDownloadView {
                                name: "Bun".into(),
                                version: "1.5.0".into(),
                                host: "registry.npmjs.org".into(),
                                bytes: Some(79 * 1024 * 1024),
                            },
                        ],
                        total_bytes: Some(93 * 1024 * 1024),
                        folder: r"C:\Users\example\AppData\Roaming\Zinc\ai-chat\addons\codex-acp"
                            .into(),
                    },
                }),
                ..base
            },
            false,
            false,
        ),
        "chips" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                trusted_citations: TrustedCitations::whole_library(),
                active_collection_name: Some("Digital Pathology".into()),
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                context_chips: vec![
                    ContextChipView {
                        id: "chip-papers".into(),
                        kind: ContextChipKind::Papers,
                        label: "3 papers".into(),
                        detail: Some("Chen 2026; Smith 2024; Vaswani 2017".into()),
                        image: None,
                    },
                    ContextChipView {
                        id: "chip-pdf".into(),
                        kind: ContextChipKind::OpenPdf,
                        label: "Chen 2026, p. 4".into(),
                        detail: Some("Automated grading of histopathological slides using transformers".into()),
                        image: None,
                    },
                    ContextChipView {
                        id: "chip-sel".into(),
                        kind: ContextChipKind::Selection,
                        label: "2 lines selected".into(),
                        detail: Some("The transformer model reached 0.91 weighted kappa across three cohorts.".into()),
                        image: None,
                    },
                    ContextChipView {
                        id: "chip-img".into(),
                        kind: ContextChipKind::Image,
                        label: "figure-2.png".into(),
                        detail: Some("Attached screenshot".into()),
                        image: sample_thumb_png(),
                    },
                    ContextChipView {
                        id: "chip-file".into(),
                        kind: ContextChipKind::File,
                        label: "notes-draft.md".into(),
                        detail: Some("Attached file".into()),
                        image: None,
                    },
                ],
                messages: sample_answer,
                ..base
            },
            false,
            false,
        ),
        "plus-menu" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::WholeLibrary,
                trusted_citations: TrustedCitations::whole_library(),
                active_collection_name: Some("Digital Pathology".into()),
                selected_item_count: 2,
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: sample_answer,
                ..base
            },
            false,
            false,
        ),
        "limited" => (
            ChatSidebarSnapshot {
                scope_mode: ChatScopeMode::SelectedItems,
                scope_item_count: 2,
                selected_item_count: 2,
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                context_chips: vec![ContextChipView {
                    id: "chip-p".into(),
                    kind: ContextChipKind::Papers,
                    label: "2 papers".into(),
                    detail: Some("Chen 2026; Smith 2024".into()),
                    image: None,
                }],
                messages: sample_answer,
                ..base
            },
            false,
            false,
        ),
        "long-chat" => {
            let mut msgs = Vec::new();
            for i in 0..24 {
                if i % 2 == 0 {
                    msgs.push(ChatMessageSpec::new(
                        format!("lu-{i}"),
                        ChatRole::User,
                        "You",
                        format!("Question {i}: How do the cohorts differ across validation sets?"),
                    ));
                } else {
                    let body = if i % 4 == 1 {
                        format!(
                            "Answer {i}: This study evaluates transformer models for automated grading \
                             of histopathological slides across three hospital cohorts.\n\n\
                             - Cohort A: 420 slides scored independently.\n\
                             - Cohort B: 380 slides with stain normalization.\n\
                             - Cohort C: 440 slides for external validation.\n\n\
                             Weighted kappa stayed above 0.89 across all cohorts."
                        )
                    } else {
                        format!("Answer {i}: Short follow-up summary of metric {i} (kappa = 0.91).")
                    };
                    msgs.push(ChatMessageSpec {
                        id: format!("la-{i}"),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: body,
                        status: if i == 23 {
                            ChatStreamStatus::Streaming
                        } else {
                            ChatStreamStatus::Complete
                        },
                        tool_calls: if i == 23 {
                            vec![ToolCallView {
                                id: "lt-1".into(),
                                name: "search_passages".into(),
                                label: "Searched your papers".into(),
                                done: false,
                                failed: false,
                                summary: None,
                            }]
                        } else {
                            vec![]
                        },
                        quotes: vec![],
                    });
                }
            }
            (
                ChatSidebarSnapshot {
                    scope_mode: ChatScopeMode::WholeLibrary,
                    trusted_citations: TrustedCitations::whole_library(),
                    connection: AgentConnectionState::Connected {
                        agent_name: "Claude Code".into(),
                        protocol_version: Some("1".into()),
                    },
                    messages: msgs,
                    active_turn: Some(ActiveTurnState {
                        turn_id: "turn-long".into(),
                        streaming_message_id: Some("la-23".into()),
                        phase: TurnPhase::Streaming,
                        cancellable: true,
                    }),
                    ..base
                },
                false,
                false,
            )
        }
        "sign-in" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![ChatMessageSpec::new(
                    "u-1",
                    ChatRole::User,
                    "You",
                    "Summarise the main findings of this paper.",
                )],
                sign_in: Some(SignInView {
                    agent_name: "Claude Code".into(),
                    methods: vec![
                        SignInMethodView {
                            id: "browser".into(),
                            name: "Sign in with browser".into(),
                            description: Some("Opens your browser to finish signing in.".into()),
                        },
                        SignInMethodView {
                            id: "api-key".into(),
                            name: "Use an API key".into(),
                            description: Some("Enter a key in the assistant's window.".into()),
                        },
                    ],
                    waiting: true,
                    error: Some("Previous attempt timed out. Please try again.".into()),
                }),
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
                    title: "Ready to code?".into(),
                    note: None,
                    options: [
                        ("auto", "Yes, and auto-accept edits", PermissionChoiceKind::Allow),
                        ("ask", "Yes, and ask before each edit", PermissionChoiceKind::Allow),
                        ("no", "No, keep planning", PermissionChoiceKind::Reject),
                    ]
                    .map(|(id, name, kind)| PermissionChoiceView {
                        id: id.into(),
                        name: name.into(),
                        kind,
                    })
                    .to_vec(),
                }],
                ..base
            },
            false,
            false,
        ),
        "ask" | "ask-form" => {
            let option = |value: &str, title: &str, detail: &str| QuestionOptionView {
                value: value.into(),
                title: title.into(),
                description: (!detail.is_empty()).then(|| detail.into()),
            };
            let field = |key: &str, title: &str, required, kind| QuestionFieldView {
                key: key.into(),
                title: Some(title.into()),
                description: None,
                required,
                kind,
            };
            let text = |format| QuestionFieldKindView::Text {
                default: None,
                min_length: None,
                max_length: Some(200),
                format,
                pattern: None,
            };
            let kinds = QuestionFieldKindView::Choice {
                options: vec![
                    option("methods", "Methods only", "What each study did."),
                    option("findings", "Findings", "What each study found."),
                ],
                default: None,
            };
            let question = if state == "ask" {
                PendingQuestionView {
                    id: 1,
                    message: "Which parts should the comparison table cover?".into(),
                    fields: vec![
                        field("q", "Coverage", false, kinds),
                        field("q_other", "Other", false, text(None)),
                    ],
                }
            } else {
                PendingQuestionView {
                    id: 2,
                    message: "A few choices before I write the table.".into(),
                    fields: vec![
                        field("q", "Coverage", true, kinds),
                        field(
                            "columns",
                            "Columns",
                            true,
                            QuestionFieldKindView::Choices {
                                options: vec![
                                    option("n", "Sample size", ""),
                                    option("design", "Study design", ""),
                                    option("year", "Year", ""),
                                ],
                                default: vec!["n".into()],
                                min: Some(1),
                                max: Some(2),
                            },
                        ),
                        field(
                            "rows",
                            "Most rows",
                            false,
                            QuestionFieldKindView::Number {
                                whole: true,
                                min: Some(1.into()),
                                max: Some(50.into()),
                                default: Some(10.into()),
                            },
                        ),
                        field(
                            "note",
                            "Note the sources",
                            false,
                            QuestionFieldKindView::YesNo {
                                default: Some(true),
                            },
                        ),
                        field("mail", "Send a copy to", false, text(None)),
                    ],
                }
            };
            (
                ChatSidebarSnapshot {
                    connection: AgentConnectionState::Connected {
                        agent_name: "Claude Code".into(),
                        protocol_version: Some("1".into()),
                    },
                    messages: sample_answer,
                    pending_questions: vec![question],
                    active_turn: Some(ActiveTurnState {
                        turn_id: "turn-1".into(),
                        streaming_message_id: None,
                        phase: TurnPhase::WaitingTool {
                            label: "Waiting for your answer".into(),
                        },
                        cancellable: true,
                    }),
                    ..base
                },
                false,
                false,
            )
        }
        "edits" => (
            ChatSidebarSnapshot {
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
        "choose-notice" => (
            ChatSidebarSnapshot {
                selected_agent_id: None,
                connection: AgentConnectionState::Disconnected,
                trust_warning: TrustWarningState::default(),
                ..base
            },
            false,
            false,
        ),
        "folders" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Disconnected,
                agents: base
                    .agents
                    .iter()
                    .cloned()
                    .map(|mut a| {
                        a.programs = vec![
                            format!("~/.local/bin/{}", a.id),
                            "/opt/homebrew/Cellar/node/24.1.0/bin/node".into(),
                        ];
                        a
                    })
                    .collect(),
                search_folders: vec!["/Users/ada/Library/Tools/assistants/bin".into()],
                search_folder_problem: Some("There is no such folder.".into()),
                ..base
            },
            true,
            false,
        ),
        "settings" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                ..base
            },
            true,
            false,
        ),
        "rich" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![
                    ChatMessageSpec::new(
                        "u-rich",
                        ChatRole::User,
                        "You",
                        "Summarize the cohorts, equations, and costs in this study.",
                    ),
                    ChatMessageSpec {
                        id: "a-rich".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: concat!(
                            "# Histopathology Review\n\n",
                            "## Findings\n\n",
                            "Agreement stayed high with $p < 0.05$ and \\(\\kappa = 0.91\\) ",
                            "([Chen 2026, p. 2](cite:SY002ED3#p=2)). Preparation cost $10 to $20 per slide ",
                            "(kits $450, range $320–$610). See [appendix](https://example.invalid).\n\n",
                            "### Loss & Checks\n\n",
                            "$$\n\\mathcal{L}(\\theta) = -\\sum_{i=1}^{N} y_i \\log p_\\theta(y_i \\mid x_i)\n$$\n\n",
                            "#### Notes\n\n",
                            "- [x] Verify **inter-rater** agreement (`weighted_kappa`)\n",
                            "- [ ] Recheck ~~legacy~~ external calibration\n",
                            "  - Nested *detail* (`n = 440`)\n\n",
                            "> Cohort #11986 comprises 1,240 whole-slide images scored by two pathologists.\n\n",
                            "| Cohort | Slides | Kappa | Cost | Status |\n",
                            "|:---|---:|:---:|---:|:---|\n",
                            "| Hosp. A | 420 | 0.92 | $12 | Checked |\n",
                            "| Hosp. C | 440 | 0.91 | $18 | External |\n\n",
                            "---\n\n",
                            "```rust\nfn kappa(po: f64, pe: f64) -> f64 { (po - pe) / (1.0 - pe) }\n```\n\n",
                            "```mermaid\nflowchart LR\n  Slide --> Transformer --> Grade\n```\n\n",
                            "```zinc-ui\n{\"type\":\"choices\",\"items\":[\"Compare Hosp. C\",\"Check costs\"]}\n```"
                        )
                        .into(),
                        status: ChatStreamStatus::Complete,
                        tool_calls: vec![ToolCallView {
                            id: "t-rich".into(),
                            name: "get_item".into(),
                            label: "Read paper details".into(),
                            done: true,
                            failed: false,
                            summary: None,
                        }],
                        quotes: vec![],
                    },
                ],
                ..base
            },
            false,
            false,
        ),
        "rich-streaming" => (
            ChatSidebarSnapshot {
                connection: AgentConnectionState::Connected {
                    agent_name: "Claude Code".into(),
                    protocol_version: Some("1".into()),
                },
                messages: vec![
                    ChatMessageSpec::new(
                        "u-rs-1",
                        ChatRole::User,
                        "You",
                        "Sketch the grading pipeline and show a cohort comparison.",
                    ),
                    ChatMessageSpec {
                        id: "a-rs-1".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: concat!(
                            "The pipeline scores whole-slide patches with $p < 0.05$ ",
                            "([Chen 2026, p. 2](cite:SY002ED3#p=2)).\n\n",
                            "```mermaid\nflowchart LR\n  Slide --> Patch"
                        )
                        .into(),
                        status: ChatStreamStatus::Streaming,
                        tool_calls: vec![],
                        quotes: vec![],
                    },
                    ChatMessageSpec {
                        id: "a-rs-2".into(),
                        role: ChatRole::Assistant,
                        sender: "Claude Code".into(),
                        markdown: concat!(
                            "Preparing the cohort breakdown for costs between $10 and $20:\n\n",
                            "```zinc-ui\n{\"type\":\"table\",\"columns\":[\"Cohort\""
                        )
                        .into(),
                        status: ChatStreamStatus::Streaming,
                        tool_calls: vec![],
                        quotes: vec![],
                    },
                ],
                active_turn: Some(ActiveTurnState {
                    turn_id: "turn-rich-stream".into(),
                    streaming_message_id: Some("a-rs-2".into()),
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                }),
                ..base
            },
            false,
            false,
        ),
        "citations" => (
            ChatSidebarSnapshot {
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

fn run_2000_word_bench() {
    use std::sync::Arc;
    use std::time::Instant;
    use zn_chat_ui::BlockedImageLog;
    use zn_chat_ui::rich_markdown::parse_safe_markdown_ast;

    let mut long_answer = String::from("# Systematic Review Synthesis\n\n");
    for section in 1..=20 {
        long_answer.push_str(&format!(
            "## Section {section}: Cohort Analysis\n\n\
             Across hospital cohort {section}, transformer models achieved consistent grading \
             agreement with $p < 0.05$ and $\\kappa_{{{section}}} = 0.91$ \
             ([Chen 2026, p. 2](cite:SY002ED3#p=2)). Per-slide preparation costs ranged from \
             $10 to $20 across centers, with total reagent spending around $450 ($320–$610) \
             per batch. External validation confirmed low calibration drift across staining \
             protocols and scanners without requiring manual region annotations.\n\n\
             - [x] Verified sample count and inclusion criteria for site {section}\n\
             - [ ] Audited stain normalization variance across batches\n\
               - Recorded confidence intervals and slide resolution metrics\n\n\
             | Metric | Train | Val | Test | Note |\n\
             |:---|---:|---:|---:|:---|\n\
             | Kappa | 0.94 | 0.92 | 0.91 | Stable |\n\n"
        ));
    }
    let words = long_answer.split_whitespace().count();
    let bytes = long_answer.len();
    let trusted = TrustedCitations::from_keys(["SY002ED3"]);
    let log = BlockedImageLog::new(8);
    let passes = 200usize;

    // Before: re-parsing the 2,000-word answer on every render pass.
    let t_before = Instant::now();
    for _ in 0..passes {
        let blocks = parse_safe_markdown_ast(&long_answer, &trusted, &log);
        std::hint::black_box(blocks);
    }
    let before = t_before.elapsed();

    // After: parse once and reuse cached Arc<Vec<MdBlock>> when text is unchanged.
    let t_after = Instant::now();
    let mut cached_text = String::new();
    let mut cached_blocks = Arc::new(Vec::new());
    for _ in 0..passes {
        if cached_text != long_answer {
            cached_text = long_answer.clone();
            cached_blocks = Arc::new(parse_safe_markdown_ast(&long_answer, &trusted, &log));
        }
        std::hint::black_box(cached_blocks.clone());
    }
    let after = t_after.elapsed();

    println!(
        "2000-word bench ({words} words, {bytes} bytes, {passes} passes): before={:.2}ms ({:.3}ms/pass), after={:.2}ms ({:.3}ms/pass), speedup={:.1}x",
        before.as_secs_f64() * 1000.0,
        before.as_secs_f64() * 1000.0 / passes as f64,
        after.as_secs_f64() * 1000.0,
        after.as_secs_f64() * 1000.0 / passes as f64,
        before.as_secs_f64() / after.as_secs_f64().max(1e-9),
    );
}

fn main() {
    let mut state = "connected".to_owned();
    let mut dark = false;
    let mut width_px: f32 = 360.0;
    let mut height_px: f32 = 820.0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bench" => {
                run_2000_word_bench();
                return;
            }
            "--dark" => dark = true,
            "--width" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    width_px = n.clamp(240.0, 960.0);
                }
            }
            "--height" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    height_px = n.clamp(320.0, 1400.0);
                }
            }
            other if !other.starts_with('-') => state = other.to_owned(),
            _ => {}
        }
    }

    let (mut snapshot, open_settings, open_edits) = sample_snapshot(&state);
    if state == "empty" {
        snapshot.messages.clear();
        snapshot.active_turn = None;
    }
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
            let bounds = Bounds::centered(
                None,
                size(Pixels::from(width_px), Pixels::from(height_px)),
                cx,
            );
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
                        if state == "catalog-search-empty" {
                            v.set_catalog_search("zzzznonexistent", cx);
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
