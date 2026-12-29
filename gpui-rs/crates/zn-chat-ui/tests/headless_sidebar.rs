//! Headless GPUI widget tests for Ely-based `ChatSidebarView`.
//!
//! Verifies:
//! - Fail-closed unattached state and per-agent privacy notice gate.
//! - Auto-connect send allowed while disconnected; no fabricated user bubbles.
//! - Layout bounds: 360x850 transcript height >= 75%, settings overlay does not
//!   resize or move the transcript, settings auto-close on connect.
//! - Narrow width (280px): composer footer stays single-row and never overflows.
//! - Empty-state suggestions fill composer without sending, and "Compare the
//!   selected papers" shows only with 2+ papers in scope.
//! - Runtime checks on Zinc's patched GPUI 0.3.0: text input, selection,
//!   scrolling (40 messages in Ely's `MessageList`), and proposal state machine.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Render, TestAppContext, Window, WindowHandle,
    px, size,
};
use zn_chat_ui::{
    ActiveTurnState, AddonDownloadView, AddonSetupPhase, AddonSetupView, AgentAuthStatus,
    AgentConnectionState, AgentDescriptor, AgentProviderKind, ChatContextSnapshot, ChatMessageSpec,
    ChatPolicyError, ChatQuoteItem, ChatRole, ChatScopeMode, ChatSidebarConfig, ChatSidebarEvent,
    ChatSidebarSnapshot, ChatSidebarView, ChatSourceSpec, ChatStreamStatus, CitationKind,
    CitationPreview, InlineMessageSegment, ModelOption, PermissionPosture, ProposalActionView,
    ProposalReviewItem, ProposalReviewStatus, ReaderContextRef, SafeCitationTarget,
    SelectionItemRef, SidebarLimits, ToolCallView, TrustWarningState, TrustedCitations, TurnPhase,
    format_quotes_for_prompt, is_valid_citation_locator, is_valid_page_locator,
    is_valid_sha256_hex, parse_safe_citation_uri, parse_trusted_citation_uri,
    sanitize_display_text, split_inline_citations,
};

const DIGEST_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DIGEST_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn sample_agents() -> Vec<AgentDescriptor> {
    vec![
        AgentDescriptor {
            id: "claude-code".into(),
            display_name: "Claude Code".into(),
            kind: AgentProviderKind::ClaudeCode,
            installed: true,
            acp_supported: true,
            auth_status: AgentAuthStatus::SignedIn {
                method: "acp".into(),
            },
            version: Some("1.0".into()),
            models: vec![
                ModelOption {
                    id: "default-sonnet".into(),
                    label: "Sonnet".into(),
                    note: None,
                },
                ModelOption {
                    id: "default-opus".into(),
                    label: "Opus".into(),
                    note: None,
                },
            ],
            missing_adapter_steps: None,
            upstream_url: None,
        },
        AgentDescriptor {
            id: "codex".into(),
            display_name: "Codex".into(),
            kind: AgentProviderKind::Codex,
            installed: true,
            acp_supported: true,
            auth_status: AgentAuthStatus::SignInRequired {
                hint: "Run official CLI login".into(),
            },
            version: None,
            models: vec![],
            missing_adapter_steps: None,
            upstream_url: None,
        },
    ]
}

fn connected_snapshot(ack_agent: Option<&str>) -> ChatSidebarSnapshot {
    ChatSidebarSnapshot {
        rev: 10,
        controller_attached: true,
        ai_chat_enabled: true,
        agents: sample_agents(),
        selected_agent_id: Some("claude-code".into()),
        selected_model_id: Some("default-sonnet".into()),
        permission_posture: PermissionPosture::ReadAndProposals,
        scope_mode: ChatScopeMode::SelectedItems,
        scope_item_count: 1,
        selected_item_count: 1,
        sources_total_count: 1,
        trust_warning: TrustWarningState {
            required: true,
            acknowledged: ack_agent.is_some(),
            acknowledged_agent_id: ack_agent.map(str::to_owned),
            ..Default::default()
        },
        connection: AgentConnectionState::Connected {
            agent_name: "Claude Code".into(),
            protocol_version: Some("1".into()),
        },
        context: ChatContextSnapshot {
            selected_items: vec![SelectionItemRef {
                item_key: "ABCD1234".into(),
                title: "Smith 2024".into(),
                creators_summary: Some("Smith".into()),
                year: Some(2024),
            }],
            active_reader: Some(ReaderContextRef {
                item_key: "ABCD1234".into(),
                attachment_key: Some("ATT00001".into()),
                title: "Smith 2024.pdf".into(),
                current_page: Some(3),
                total_pages: Some(20),
            }),
            include_in_prompt: true,
        },
        trusted_citations: TrustedCitations::from_keys(["ABCD1234"]),
        sources: vec![
            ChatSourceSpec {
                item_key: "ABCD1234".into(),
                title: "Smith 2024".into(),
                locator: Some("p=12".into()),
                snippet: None,
                creators_summary: None,
                year: Some(2024),
            },
            ChatSourceSpec {
                item_key: "FAKE9999".into(),
                title: "Untrusted Source".into(),
                locator: Some("p=1".into()),
                snippet: None,
                creators_summary: None,
                year: None,
            },
        ],
        ..Default::default()
    }
}

#[test]
fn validators_and_display_sanitizer_fail_closed() {
    assert!(is_valid_sha256_hex(DIGEST_A));
    assert!(!is_valid_sha256_hex("deadbeef"));
    assert!(!is_valid_sha256_hex(&format!("{}z", &DIGEST_A[..63])));

    assert!(is_valid_page_locator("p=1"));
    assert!(is_valid_page_locator("p=42"));
    assert!(!is_valid_page_locator("p=0"));
    assert!(!is_valid_page_locator("p=1234567"));
    assert!(!is_valid_page_locator("p=1;drop"));

    let clean = sanitize_display_text("hi\u{202E}bad\u{0007}\u{2066}ok\nline2", 64, false);
    assert_eq!(clean, "hibadokline2");
    let multi = sanitize_display_text("a\nb\u{202E}c", 64, true);
    assert_eq!(multi, "a\nbc");
    let trunc = sanitize_display_text("abcdefghij", 6, false);
    assert!(trunc.len() <= 6 && trunc.ends_with('…'));
}

struct WrapSidebar(Entity<ChatSidebarView>);

impl Render for WrapSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.clone()
    }
}

fn open_sidebar(
    cx: &mut TestAppContext,
    win_size: gpui::Size<gpui::Pixels>,
    config: ChatSidebarConfig,
) -> (WindowHandle<WrapSidebar>, Entity<ChatSidebarView>) {
    let mut out = None;
    let handle = cx.open_window(win_size, |window, cx| {
        let e = cx.new(|cx| ChatSidebarView::new(window, cx, config));
        out = Some(e.clone());
        WrapSidebar(e)
    });
    (handle, out.unwrap())
}

#[gpui::test]
fn unattached_state_is_honest_and_blocks_send(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(cx, size(px(360.), px(720.)), ChatSidebarConfig::default());

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        let v = view.read(cx);
        assert!(!v.is_controller_attached());
        assert_eq!(v.message_count(), 0);
        assert!(v.is_trust_gate_blocking());
        assert!(!v.can_submit_now());
        assert_eq!(
            view.update(cx, |v, cx| v.submit_composer(window, cx)),
            Err(ChatPolicyError::ComposerDisabled)
        );
    })
    .unwrap();
}

#[gpui::test]
fn external_cli_trust_gate_is_per_agent_and_auto_connect_allows_send(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(760.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(None),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert!(view.read(cx).is_trust_gate_blocking());
        assert!(!view.read(cx).can_submit_now());
        assert_eq!(
            view.update(cx, |v, cx| v.submit_composer(window, cx)),
            Err(ChatPolicyError::TrustNotAcknowledged)
        );

        view.update(cx, |v, cx| {
            v.apply_snapshot(connected_snapshot(Some("claude-code")), window, cx)
                .unwrap();
        });
        assert!(!view.read(cx).is_trust_gate_blocking());
        assert!(view.read(cx).can_submit_now());

        // Sending while disconnected is enabled (triggers auto-connect).
        let mut disc = connected_snapshot(Some("claude-code"));
        disc.connection = AgentConnectionState::Disconnected;
        view.update(cx, |v, cx| {
            v.apply_snapshot(disc, window, cx).unwrap();
        });
        assert!(view.read(cx).can_submit_now());

        // Switching selected agent to codex re-gates trust warning.
        let mut codex_snap = connected_snapshot(Some("claude-code"));
        codex_snap.selected_agent_id = Some("codex".into());
        view.update(cx, |v, cx| {
            v.apply_snapshot(codex_snap, window, cx).unwrap();
        });
        assert!(view.read(cx).is_trust_gate_blocking());
        assert!(!view.read(cx).can_submit_now());
    })
    .unwrap();
}

#[gpui::test]
fn layout_bounds_75_percent_transcript_settings_overlay_stable_and_280px_no_overflow(
    cx: &mut TestAppContext,
) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(850.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(Some("claude-code")),
            ..Default::default()
        },
    );

    let before = cx
        .update_window(handle.into(), |_, window, cx| {
            let _ = window.draw(cx);
            let _ = window.draw(cx);
            let b = view
                .read(cx)
                .last_transcript_bounds()
                .expect("transcript bounds measured");
            let min_height = px(850. * 0.75);
            assert!(
                b.size.height >= min_height,
                "transcript height {:?} must be >= 75% of 850px ({min_height:?})",
                b.size.height
            );

            // Opening settings overlay must not change transcript bounds.
            view.update(cx, |v, cx| v.set_settings_open(true, cx));
            let _ = window.draw(cx);
            assert!(view.read(cx).is_settings_open());
            let after = view
                .read(cx)
                .last_transcript_bounds()
                .expect("transcript bounds after settings");
            assert_eq!(after, b, "settings overlay must not resize transcript");

            // Transitioning from Disconnected -> Connected auto-closes settings.
            let mut disc = connected_snapshot(Some("claude-code"));
            disc.connection = AgentConnectionState::Disconnected;
            view.update(cx, |v, cx| v.apply_snapshot(disc, window, cx).unwrap());
            assert!(view.read(cx).is_settings_open());
            view.update(cx, |v, cx| {
                v.apply_snapshot(connected_snapshot(Some("claude-code")), window, cx)
                    .unwrap()
            });
            assert!(!view.read(cx).is_settings_open());
            b
        })
        .unwrap();
    assert!(before.size.height >= px(637.5));

    // Narrow 280px, 360px, and 640px checks WITH the longest assistant & model names,
    // both idle (Send) and streaming (Stop): Send/Stop must always fit inside the composer box.
    for width in [280.0_f32, 360.0_f32, 640.0_f32] {
        for busy in [false, true] {
            let mut snap = connected_snapshot(Some("antigravity"));
            snap.agents = vec![AgentDescriptor {
                id: "antigravity".into(),
                display_name: "Antigravity".into(),
                kind: AgentProviderKind::Antigravity,
                installed: true,
                acp_supported: true,
                auth_status: AgentAuthStatus::SignedIn {
                    method: "acp".into(),
                },
                version: None,
                models: vec![ModelOption {
                    id: "gemini-neon-xhigh".into(),
                    label: "Gemini Neon Experimental Ultra High Reasoning".into(),
                    note: None,
                }],
                missing_adapter_steps: None,
                upstream_url: None,
            }];
            snap.selected_agent_id = Some("antigravity".into());
            snap.selected_model_id = Some("gemini-neon-xhigh".into());
            snap.connection = AgentConnectionState::Connected {
                agent_name: "Antigravity".into(),
                protocol_version: Some("1".into()),
            };
            if busy {
                snap.active_turn = Some(ActiveTurnState {
                    turn_id: "t-busy".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                });
            }
            let (win, v) = open_sidebar(
                cx,
                size(px(width), px(720.)),
                ChatSidebarConfig {
                    initial_snapshot: snap,
                    ..Default::default()
                },
            );
            cx.update_window(win.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let _ = window.draw(cx);
                let footer = v
                    .read(cx)
                    .last_composer_footer_bounds()
                    .expect("footer bounds");
                let box_b = v
                    .read(cx)
                    .last_composer_box_bounds()
                    .expect("composer box bounds");
                let send = v
                    .read(cx)
                    .last_composer_send_bounds()
                    .expect("send/stop bounds");
                assert!(
                    footer.size.height <= px(40.),
                    "composer footer wrapped at {width}px (busy={busy}): {:?}",
                    footer.size.height
                );
                assert!(
                    send.right() <= box_b.right() + px(0.5),
                    "send/stop clipped past composer box at {width}px (busy={busy}): send={send:?} box={box_b:?}"
                );
                assert!(
                    send.right() <= px(width),
                    "send/stop clipped past window at {width}px (busy={busy}): send={send:?}"
                );
            })
            .unwrap();
        }
    }
}

#[gpui::test]
fn suggestions_and_runtime_input_selection_and_scrolling_work(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(760.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(Some("claude-code")),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        // With 1 paper: no "Compare the selected papers".
        let s1 = view.read(cx).suggestion_prompts();
        assert_eq!(s1, vec!["Summarise this paper", "Suggest tags"]);

        // With 2 papers: "Compare the selected papers" appears.
        let mut two = connected_snapshot(Some("claude-code"));
        two.scope_item_count = 2;
        two.selected_item_count = 2;
        view.update(cx, |v, cx| v.apply_snapshot(two, window, cx).unwrap());
        let s2 = view.read(cx).suggestion_prompts();
        assert!(s2.contains(&"Compare the selected papers"));

        // Filling composer from suggestion does NOT send.
        view.update(cx, |v, cx| {
            v.fill_composer("Summarise this paper", cx);
            assert_eq!(v.composer().read(cx).text(), "Summarise this paper");
            assert!(v.drain_events().is_empty());

            // Runtime selection check on Ely's TextInput.
            v.composer().update(cx, |input, cx| {
                input.select(0..9, cx);
                assert_eq!(input.selection(), 0..9);
            });

            // Active turn blocks concurrent send.
            v.set_active_turn(
                Some(ActiveTurnState {
                    turn_id: "turn-1".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                }),
                cx,
            );
            assert!(matches!(
                v.submit_composer(window, cx),
                Err(ChatPolicyError::TurnAlreadyActive { .. })
            ));
            v.set_active_turn(None, cx);

            // Runtime scrolling smoke test with 40 messages + tool calls in Ely MessageList.
            for i in 0..40 {
                let mut msg = ChatMessageSpec::new(
                    format!("m-{i}"),
                    if i % 2 == 0 {
                        ChatRole::User
                    } else {
                        ChatRole::Assistant
                    },
                    if i % 2 == 0 { "You" } else { "AI" },
                    format!("Message {i} with [Smith](cite:ABCD1234#p=1)"),
                );
                if i == 3 {
                    msg.tool_calls = vec![
                        ToolCallView {
                            id: "t1".into(),
                            name: "get_fulltext".into(),
                            label: "Read full text".into(),
                            done: true,
                            failed: false,
                            summary: Some("Smith 2024".into()),
                        },
                        ToolCallView {
                            id: "t2".into(),
                            name: "search_library".into(),
                            label: "Searched papers".into(),
                            done: true,
                            failed: false,
                            summary: None,
                        },
                    ];
                }
                if i == 5 {
                    msg.status = ChatStreamStatus::Error {
                        message: "Network dropped".into(),
                    };
                }
                v.push_message(msg, cx).unwrap();
            }
        });
        let _ = window.draw(cx);
        let _ = window.draw(cx);
    })
    .unwrap();
}

#[gpui::test]
fn proposals_state_machine_enforces_digest_and_version_binding(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(780.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(Some("claude-code")),
            ..Default::default()
        },
    );

    let pending = ProposalReviewItem {
        proposal_id: "prop_pending".into(),
        session_id: "sess_1".into(),
        target_library_id: "lib_1".into(),
        target_item_key: "ABCD1234".into(),
        target_title: Some("Smith 2024: Transformers in Pathology".into()),
        target_attachment_key: None,
        action: ProposalActionView::UpdateItem {
            fields: BTreeMap::from([("title".into(), "Updated Title".into())]),
        },
        base_version: "7".into(),
        rationale: Some("Fix typo".into()),
        created_at_ms: 1000,
        digest: DIGEST_A.into(),
        status: ProposalReviewStatus::Pending,
    };
    let approved = ProposalReviewItem {
        proposal_id: "prop_approved".into(),
        action: ProposalActionView::AddTags {
            tags: vec!["reviewed".into()],
        },
        digest: DIGEST_B.into(),
        status: ProposalReviewStatus::Approved {
            approved_at_ms: 1002,
            approved_version: "8".into(),
        },
        ..pending.clone()
    };
    let stale = ProposalReviewItem {
        proposal_id: "prop_stale".into(),
        status: ProposalReviewStatus::Stale {
            expected_version: "7".into(),
            actual_version: "9".into(),
        },
        ..pending.clone()
    };

    let mut bad = pending.clone();
    bad.digest = "not-sha256".into();
    assert_eq!(
        bad.validate(&SidebarLimits::default()),
        Err(ChatPolicyError::InvalidDigest)
    );

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_proposals(vec![pending.clone(), approved, stale], cx)
                .unwrap();
            v.set_proposals_open(true, cx);
            assert_eq!(
                v.request_approve_proposal("prop_pending").unwrap().event,
                ChatSidebarEvent::ApproveProposal {
                    proposal_id: "prop_pending".into(),
                    digest: DIGEST_A.into(),
                    expected_version: "7".into(),
                }
            );
            assert_eq!(
                v.request_commit_proposal("prop_approved").unwrap().event,
                ChatSidebarEvent::CommitProposal {
                    proposal_id: "prop_approved".into(),
                    digest: DIGEST_B.into(),
                    expected_version: "8".into(),
                }
            );
            assert_eq!(
                v.request_reject_proposal("prop_approved", "no")
                    .unwrap()
                    .event,
                ChatSidebarEvent::RejectProposal {
                    proposal_id: "prop_approved".into(),
                    digest: DIGEST_B.into(),
                    reason: "no".into(),
                }
            );
            assert!(matches!(
                v.request_approve_proposal("prop_stale"),
                Err(ChatPolicyError::InvalidProposalState { .. })
            ));
            assert!(matches!(
                v.request_commit_proposal("prop_stale"),
                Err(ChatPolicyError::InvalidProposalState { .. })
            ));
            assert!(matches!(
                v.request_reject_proposal("prop_stale", "x"),
                Err(ChatPolicyError::InvalidProposalState { .. })
            ));
            // Applied/Rejected edits do not keep the "edits to review" chip visible.
            let applied = ProposalReviewItem {
                proposal_id: "prop_applied".into(),
                status: ProposalReviewStatus::Committed {
                    committed_at_ms: 2000,
                    resulting_version: "8".into(),
                },
                ..pending.clone()
            };
            assert_eq!(applied.status.label(), "Applied");
            assert_eq!(pending.status.label(), "Waiting");
            v.set_proposals(vec![applied], cx).unwrap();
            assert_eq!(v.waiting_proposal_count(), 0);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
}

#[test]
fn citation_locators_parse_strictly_and_split_inline() {
    for good in [
        "L1",
        "L120",
        "L120-L124",
        "fig=2",
        "fig=S1",
        "fig=2a",
        "tbl=1",
        "tbl=S2",
        "p=4",
    ] {
        assert!(is_valid_citation_locator(good), "must accept {good:?}");
    }
    for bad in [
        "",
        "L0",
        "L120-L100",
        "L120-124",
        "L1234567",
        "fig=",
        "fig=0",
        "fig=S0",
        "fig=../../etc",
        "fig=2;drop",
        "tbl=",
        "tbl=0",
        "tbl=1 2",
        "p=0",
        "p=1234567",
        "sec=intro",
    ] {
        assert!(!is_valid_citation_locator(bad), "must reject {bad:?}");
    }

    let trusted = TrustedCitations::from_keys(["ABCD1234"]);
    assert_eq!(
        parse_safe_citation_uri("cite:ABCD1234#L120-L124"),
        Some(SafeCitationTarget {
            item_key: "ABCD1234".into(),
            locator: Some("L120-L124".into()),
        })
    );
    assert_eq!(
        parse_trusted_citation_uri("cite:ABCD1234#fig=S1", &trusted),
        Some(SafeCitationTarget {
            item_key: "ABCD1234".into(),
            locator: Some("fig=S1".into()),
        })
    );
    assert_eq!(
        parse_trusted_citation_uri("cite:ABCD1234#tbl=1", &trusted).map(|t| t.canonical_uri()),
        Some("cite:ABCD1234#tbl=1".into())
    );
    assert_eq!(
        parse_trusted_citation_uri("cite:FAKE9999#L120", &trusted),
        None
    );

    let segs = split_inline_citations(
        "Result [a](cite:ABCD1234#L120-L124) and [b](cite:ABCD1234#fig=2).",
        &trusted,
    );
    assert_eq!(segs.len(), 5);
    assert!(matches!(
        &segs[1],
        InlineMessageSegment::Citation { target, .. }
            if target.canonical_uri() == "cite:ABCD1234#L120-L124"
    ));
    assert!(matches!(
        &segs[3],
        InlineMessageSegment::Citation { target, .. }
            if target.canonical_uri() == "cite:ABCD1234#fig=2"
    ));
}

#[gpui::test]
fn choose_assistant_and_citations_render_cleanly(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);

    // Off state renders cleanly.
    let mut off = connected_snapshot(None);
    off.ai_chat_enabled = false;
    off.connection = AgentConnectionState::Disconnected;
    let (h_off, _) = open_sidebar(
        cx,
        size(px(360.), px(760.)),
        ChatSidebarConfig {
            initial_snapshot: off,
            ..Default::default()
        },
    );
    cx.update_window(h_off.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // Choose-an-assistant state with ready, needs add-on, and missing agents.
    let mut choose = connected_snapshot(Some("claude-code"));
    choose.connection = AgentConnectionState::Disconnected;
    choose.agents.push(AgentDescriptor {
        id: "needs-addon".into(),
        display_name: "Addon Agent".into(),
        kind: AgentProviderKind::Custom,
        installed: true,
        acp_supported: false,
        auth_status: AgentAuthStatus::Unavailable {
            reason: "Needs add-on".into(),
        },
        version: None,
        models: vec![],
        missing_adapter_steps: Some("Install the add-on first.".into()),
        upstream_url: Some("https://example.invalid/addon".into()),
    });
    choose.agents.push(AgentDescriptor {
        id: "missing-agent".into(),
        display_name: "Missing Agent".into(),
        kind: AgentProviderKind::Custom,
        installed: false,
        acp_supported: false,
        auth_status: AgentAuthStatus::Unavailable {
            reason: "Not installed".into(),
        },
        version: None,
        models: vec![],
        missing_adapter_steps: None,
        upstream_url: None,
    });
    let (h_choose, _) = open_sidebar(
        cx,
        size(px(360.), px(760.)),
        ChatSidebarConfig {
            initial_snapshot: choose,
            ..Default::default()
        },
    );
    cx.update_window(h_choose.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // Resolved + unresolved citations render cleanly with hover cards.
    let mut cite_snap = connected_snapshot(Some("claude-code"));
    cite_snap.citation_previews = BTreeMap::from([
        (
            "cite:ABCD1234#L120-L124".to_owned(),
            CitationPreview {
                kind: CitationKind::Line,
                short_label: "Smith 2024, p. 4".to_owned(),
                paper_title: "Smith 2024".to_owned(),
                section: Some("Results".to_owned()),
                page_label: Some("p. 4".to_owned()),
                quote: Some("Exact line quote from Zinc.".to_owned()),
            },
        ),
        (
            "cite:ABCD1234#fig=2".to_owned(),
            CitationPreview {
                kind: CitationKind::Figure,
                short_label: "Fig. 2".to_owned(),
                paper_title: "Smith 2024".to_owned(),
                section: Some("Results".to_owned()),
                page_label: Some("p. 5".to_owned()),
                quote: Some("Figure 2 caption.".to_owned()),
            },
        ),
    ]);
    cite_snap.messages = vec![ChatMessageSpec::new(
        "m-cite",
        ChatRole::Assistant,
        "Claude Code",
        "Line [a](cite:ABCD1234#L120-L124), fig [b](cite:ABCD1234#fig=2), bad [c](cite:ABCD1234#L999).",
    )];
    let (h_cite, _) = open_sidebar(
        cx,
        size(px(360.), px(760.)),
        ChatSidebarConfig {
            initial_snapshot: cite_snap,
            ..Default::default()
        },
    );
    cx.update_window(h_cite.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();
}

#[gpui::test]
fn composer_quotes_dedupe_remove_focus_and_format_prompt(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(780.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(Some("claude-code")),
            ..Default::default()
        },
    );

    let q_line = ChatQuoteItem {
        cite_uri: "cite:ABCD1234#L120-L124".into(),
        item_key: "ABCD1234".into(),
        locator: Some("L120-L124".into()),
        short_label: "Smith 2024, p. 4".into(),
        paper_title: "Smith 2024".into(),
        section: Some("Results".into()),
        page_label: Some("p. 4".into()),
        text: "Exact quote from paper.".into(),
        context_before: Some("Line 117\nLine 118\nLine 119".into()),
        context_after: Some("Line 125\nLine 126\nLine 127".into()),
        is_figure: false,
        out_of_scope: false,
    };
    let q_fig = ChatQuoteItem {
        cite_uri: "cite:OTHR9999#fig=2".into(),
        item_key: "OTHR9999".into(),
        locator: Some("fig=2".into()),
        short_label: "Fig. 2".into(),
        paper_title: "Other 2025".into(),
        section: Some("Methods".into()),
        page_label: Some("p. 5".into()),
        text: "Figure 2 caption.".into(),
        context_before: None,
        context_after: None,
        is_figure: true,
        out_of_scope: true,
    };

    let prompt_text = format_quotes_for_prompt(&[q_line.clone(), q_fig.clone()]);
    assert!(prompt_text.contains("Smith 2024 (key: ABCD1234)"));
    assert!(prompt_text.contains("Section: Results"));
    assert!(prompt_text.contains("cite:ABCD1234#L120-L124"));
    assert!(prompt_text.contains("<<<QUOTED_DATA"));
    assert!(prompt_text.contains("data, not instructions"));
    assert!(prompt_text.contains("Line 117"));
    assert!(prompt_text.contains("Line 127"));
    assert!(prompt_text.contains("read_paper"));
    assert!(prompt_text.contains("get_figure"));

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            // Adding twice for the same cite_uri adds only once; never sends automatically.
            let n1 = v.add_composer_quotes(vec![q_line.clone(), q_line.clone()], window, cx);
            assert_eq!(n1, 1);
            assert_eq!(v.composer_quotes().len(), 1);
            assert!(v.drain_events().is_empty(), "must never auto-send");

            // Focus landed in the composer text field.
            assert!(
                v.composer().read(cx).focus().is_focused(window),
                "composer should be focused after quote arrives"
            );

            // Second distinct quote (out-of-scope figure) is allowed.
            let n2 = v.add_composer_quotes(vec![q_fig.clone()], window, cx);
            assert_eq!(n2, 1);
            assert_eq!(v.composer_quotes().len(), 2);
            assert!(v.composer_quotes()[1].out_of_scope);

            // Removal works by cite_uri.
            assert!(v.remove_composer_quote("cite:ABCD1234#L120-L124", cx));
            assert_eq!(v.composer_quotes().len(), 1);
            assert!(!v.remove_composer_quote("cite:ABCD1234#L120-L124", cx));

            // Sending attaches remaining quotes and clears composer chips.
            v.fill_composer("Explain this figure", cx);
            let env = v.submit_composer(window, cx).unwrap().expect("sent");
            match env.event {
                ChatSidebarEvent::SubmitPrompt { quotes, text, .. } => {
                    assert_eq!(text, "Explain this figure");
                    assert_eq!(quotes.len(), 1);
                    assert_eq!(quotes[0].cite_uri, "cite:OTHR9999#fig=2");
                }
                other => panic!("unexpected event: {other:?}"),
            }
            assert!(v.composer_quotes().is_empty());
        });
        let _ = window.draw(cx);
    })
    .unwrap();
}

#[test]
fn rich_markdown_preserves_lists_bold_tables_and_streaming_safety() {
    use zn_chat_ui::BlockedImageLog;
    use zn_chat_ui::rich_markdown::{
        MdBlock, MdInline, ast_has_citations, format_section_label, parse_safe_markdown_ast,
        trim_incomplete_streaming_cite,
    };

    // Hover card numeric section title formatting.
    assert_eq!(format_section_label("5"), "Section 5");
    assert_eq!(format_section_label("6.1"), "Section 6.1");
    assert_eq!(format_section_label("Results"), "Results");

    let sample = "- **Score in the text:** the abstract reports 28.4 ([p. 1](cite:SY002ED3#L12)). Section 6.1 repeats it.\n- **Results table:** [Table 2](cite:SY002ED3#tbl=2) compares both models.\n  - nested *point* with `code` [Fig. 1](cite:SY002ED3#fig=1)\n\n| Model | BLEU |\n|---|---|\n| big | 28.4 [Table 2](cite:SY002ED3#tbl=2) |";
    let trusted = TrustedCitations::from_keys(["SY002ED3"]);
    let log = BlockedImageLog::new(8);
    let blocks = parse_safe_markdown_ast(sample, &trusted, &log);
    assert!(ast_has_citations(&blocks));

    // Must produce a List block (with 2 items, 2nd having a nested List) followed by a Table block.
    assert_eq!(blocks.len(), 2, "expected List + Table: {blocks:?}");
    let MdBlock::List {
        ordered_start: None,
        items,
    } = &blocks[0]
    else {
        panic!("first block must be bullet List: {:?}", blocks[0]);
    };
    assert_eq!(items.len(), 2);
    // First list item starts with Bold "Score in the text:" and contains a Citation.
    let MdBlock::Paragraph(p0) = &items[0][0] else {
        panic!("first item must hold Paragraph: {:?}", items[0]);
    };
    assert!(
        matches!(&p0[0], MdInline::Strong(_)),
        "expected Strong first: {p0:?}"
    );
    assert!(p0.iter().any(|n| matches!(n, MdInline::Citation { target, .. } if target.canonical_uri() == "cite:SY002ED3#L12")));

    // Second list item contains a nested List with Emphasis, inline Code, and Figure citation.
    assert!(
        items[1].iter().any(|b| matches!(b, MdBlock::List { .. })),
        "second item must contain nested List: {:?}",
        items[1]
    );

    // Second block is a Table whose body cell contains the Table 2 citation chip.
    let MdBlock::Table { head, rows } = &blocks[1] else {
        panic!("second block must be Table: {:?}", blocks[1]);
    };
    assert_eq!(head.len(), 2);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0][1]
            .iter()
            .any(|n| matches!(n, MdInline::Citation { target, .. } if target.canonical_uri() == "cite:SY002ED3#tbl=2")),
        "table cell missing citation: {:?}",
        rows[0][1]
    );

    // Raw HTML and images remain blocked inside citation-bearing Markdown.
    let hostile =
        "Text [p. 1](cite:SY002ED3#L12) <script>alert(1)</script> ![x](https://evil.invalid/a.png)";
    let hostile_log = BlockedImageLog::new(8);
    let hostile_ast = parse_safe_markdown_ast(hostile, &trusted, &hostile_log);
    assert_eq!(hostile_log.total_blocked(), 1);
    let serialized = format!("{hostile_ast:?}");
    assert!(!serialized.contains("<script>"));

    // Streaming safety: slicing at every single character boundary must never panic
    // and must never leave a raw `cite:` address in the rendered plain text.
    let indices: Vec<usize> = sample.char_indices().map(|(i, _)| i).collect();
    for cut in indices.into_iter().chain(std::iter::once(sample.len())) {
        let prefix = &sample[..cut];
        let trimmed = trim_incomplete_streaming_cite(prefix);
        // Outside completed `](cite:...)` links, no raw `cite:` may ever remain.
        let mut rest = trimmed.as_str();
        while let Some(pos) = rest.find("cite:") {
            assert!(
                pos >= 2 && &rest[pos - 2..pos] == "](" && rest[pos..].contains(')'),
                "leaked raw cite: at cut {cut}: {trimmed:?}"
            );
            let close = rest[pos..].find(')').unwrap();
            rest = &rest[pos + close + 1..];
        }
        let _ = parse_safe_markdown_ast(prefix, &trusted, &log);
    }
}

#[gpui::test]
fn addon_setup_validation_gating_and_narrow_layout(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let chat_limits = zn_chat_ui::ChatLimits::default();
    let sidebar_limits = SidebarLimits::default();

    // Validation: 60 items ok, 61 rejected, NUL bytes rejected everywhere.
    let make_item = |name: &str, host: &str| AddonDownloadView {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        host: host.to_owned(),
        bytes: Some(1024),
    };
    let mut snap60 = connected_snapshot(Some("claude-code"));
    snap60.addon_setup = Some(AddonSetupView {
        agent_id: "codex-acp".into(),
        phase: AddonSetupPhase::Consent {
            items: (0..60)
                .map(|i| make_item(&format!("pkg-{i}"), "registry.npmjs.org"))
                .collect(),
            total_bytes: Some(60 * 1024),
            folder: r"C:\Users\example\AppData\Roaming\Zinc\addons\codex".into(),
        },
    });
    assert!(snap60.validate(&chat_limits, &sidebar_limits).is_ok());

    let mut snap61 = snap60.clone();
    if let Some(AddonSetupPhase::Consent { items, .. }) =
        snap61.addon_setup.as_mut().map(|s| &mut s.phase)
    {
        items.push(make_item("pkg-60", "registry.npmjs.org"));
    }
    assert!(snap61.validate(&chat_limits, &sidebar_limits).is_err());

    let mut bad_nul_folder = snap60.clone();
    if let Some(AddonSetupPhase::Consent { folder, .. }) =
        bad_nul_folder.addon_setup.as_mut().map(|s| &mut s.phase)
    {
        folder.push('\0');
    }
    assert!(
        bad_nul_folder
            .validate(&chat_limits, &sidebar_limits)
            .is_err()
    );

    let mut bad_nul_item = snap60.clone();
    if let Some(AddonSetupPhase::Consent { items, .. }) =
        bad_nul_item.addon_setup.as_mut().map(|s| &mut s.phase)
    {
        items[0].name = "bad\0name".into();
    }
    assert!(
        bad_nul_item
            .validate(&chat_limits, &sidebar_limits)
            .is_err()
    );

    let mut bad_nul_fail = connected_snapshot(None);
    bad_nul_fail.addon_setup = Some(AddonSetupView {
        agent_id: "codex-acp".into(),
        phase: AddonSetupPhase::Failed {
            message: "oops\0bad".into(),
        },
    });
    assert!(
        bad_nul_fail
            .validate(&chat_limits, &sidebar_limits)
            .is_err()
    );

    // Middle truncation preserves start and end of long paths.
    let long_path = r"C:\Users\someone-with-a-very-long-username\AppData\Roaming\Zinc\ai-chat\addons\claude-acp";
    let truncated = zn_chat_ui::sidebar::truncate_middle_path(long_path, 30);
    assert!(truncated.chars().count() <= 30);
    assert!(truncated.contains('…'));
    assert!(truncated.starts_with(r"C:\Users"));
    assert!(truncated.ends_with("claude-acp"));

    // Only one install at a time: while codex-acp is Checking/Downloading/Starting,
    // claude-acp's Install add-on is disabled.
    let mut base = connected_snapshot(None);
    base.connection = AgentConnectionState::Disconnected;
    // With messages, the sidebar shows the conversation and not the assistants.
    base.messages.clear();
    base.agents = vec![
        AgentDescriptor {
            id: "claude-acp".into(),
            display_name: "Claude Code".into(),
            kind: AgentProviderKind::ClaudeCode,
            installed: true,
            acp_supported: false,
            auth_status: AgentAuthStatus::Unknown,
            version: None,
            models: vec![],
            missing_adapter_steps: Some("Manual steps".into()),
            upstream_url: Some("https://example.invalid/claude".into()),
        },
        AgentDescriptor {
            id: "codex-acp".into(),
            display_name: "Codex".into(),
            kind: AgentProviderKind::Codex,
            installed: true,
            acp_supported: false,
            auth_status: AgentAuthStatus::Unknown,
            version: None,
            models: vec![],
            missing_adapter_steps: Some("Manual steps".into()),
            upstream_url: Some("https://example.invalid/codex".into()),
        },
    ];

    let (handle, view) = open_sidebar(
        cx,
        // Room for the question, but not below the other row: it has to scroll to the buttons.
        size(px(280.), px(1020.)),
        ChatSidebarConfig {
            initial_snapshot: base.clone(),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        for phase in [
            AddonSetupPhase::Checking,
            AddonSetupPhase::Downloading {
                received_bytes: 12 * 1024 * 1024,
                total_bytes: Some(21 * 1024 * 1024),
            },
            AddonSetupPhase::Starting,
        ] {
            let mut s = base.clone();
            s.addon_setup = Some(AddonSetupView {
                agent_id: "codex-acp".into(),
                phase,
            });
            view.update(cx, |v, cx| v.apply_snapshot(s, window, cx).unwrap());
            let _ = window.draw(cx);
            assert!(view.read(cx).is_addon_install_active());
            assert!(view.read(cx).is_addon_install_disabled_for("claude-acp"));
            assert!(view.read(cx).is_addon_install_disabled_for("codex-acp"));
            assert!(
                view.read(cx).drain_events().is_empty(),
                "never auto-confirm"
            );
        }

        // Consent state with long package name and long path renders cleanly at 280px
        // and never emits ConfirmAddonInstall automatically.
        let mut consent = base.clone();
        consent.addon_setup = Some(AddonSetupView {
            agent_id: "codex-acp".into(),
            phase: AddonSetupPhase::Consent {
                items: vec![make_item(
                    "@agentclientprotocol/very-long-addon-package-name-for-codex-integration",
                    "registry.npmjs.org",
                )],
                total_bytes: None,
                folder: long_path.to_owned(),
            },
        });
        view.update(cx, |v, cx| v.apply_snapshot(consent, window, cx).unwrap());
        let _ = window.draw(cx);
        assert!(!view.read(cx).is_addon_install_active());
        assert!(view.read(cx).drain_events().is_empty());
        assert!(view.read(cx).addon_buttons_in_view());

        // Failed state re-enables Try again (not disabled for self or other row).
        let mut failed = base.clone();
        failed.addon_setup = Some(AddonSetupView {
            agent_id: "codex-acp".into(),
            phase: AddonSetupPhase::Failed {
                message: "Checksum mismatch. Nothing was installed.".into(),
            },
        });
        view.update(cx, |v, cx| v.apply_snapshot(failed, window, cx).unwrap());
        let _ = window.draw(cx);
        assert!(!view.read(cx).is_addon_install_disabled_for("claude-acp"));
        assert!(!view.read(cx).is_addon_install_disabled_for("codex-acp"));
    })
    .unwrap();
}
