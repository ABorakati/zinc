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
    AppContext as _, Context, Entity, IntoElement, Render, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, Window, WindowHandle, point, px, size,
};
use gpui::{Bounds, InteractiveElement as _, Modifiers, MouseButton, ParentElement as _, Pixels};
use gpui::{Point, Styled as _, div};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use zn_ui_theme::{ARM_AFTER, ElasticScroll};

use zn_chat_ui::{
    ActiveTurnState, AddonDownloadView, AddonSetupPhase, AddonSetupView, AgentAuthStatus,
    AgentConnectionState, AgentDescriptor, AgentProviderKind, CatalogEntryState, CatalogEntryView,
    CatalogView, ChatContextSnapshot, ChatMessageSpec, ChatPolicyError, ChatQuoteItem, ChatRole,
    ChatScopeMode, ChatSidebarConfig, ChatSidebarEvent, ChatSidebarSnapshot, ChatSidebarView,
    ChatSourceSpec, ChatStreamStatus, CitationKind, CitationPreview, ContextChipKind,
    ContextChipView, QueuedQuestionView, DynamicConfigChoiceView, DynamicConfigKindView, DynamicConfigOptionView,
    InlineMessageSegment, PendingChangeView,
    PendingPermissionRequest, PendingQuestionView, PermissionChoiceKind, PermissionChoiceView,
    PermissionPosture, PluginPrompt, PluginPrompts, PromptPapers, ProposalActionView,
    ProposalReviewItem, ProposalReviewStatus,
    QuestionFieldKindView, QuestionFieldView, QuestionOptionView, QuestionReply, ReaderContextRef,
    SafeCitationTarget, SelectionItemRef, SidebarLimits, SignInMethodView, SignInView,
    ToolCallView, TrustWarningState, TrustedCitations, TurnPhase, format_quotes_for_prompt,
    is_valid_citation_locator, is_valid_page_locator, is_valid_sha256_hex, parse_safe_citation_uri,
    parse_trusted_citation_uri, sanitize_display_text,
    scrollbar::{MIN_THUMB, offset_for_thumb_top, offset_for_track_click, thumb_geometry},
    sidebar::{
        filter_and_sort_catalog_entries, format_elapsed, present_tense_tool_label,
        truncate_detail_lines, turn_phase_label,
    },
    split_inline_citations,
};

const DIGEST_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DIGEST_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

/// An option whose first value is the current one, named after its id.
fn select(id: &str, category: &str, values: &[(&str, &str)]) -> DynamicConfigOptionView {
    DynamicConfigOptionView {
        id: id.into(),
        name: format!("{}{}", id[..1].to_uppercase(), &id[1..]),
        description: None,
        category: (!category.is_empty()).then(|| category.to_owned()),
        kind: DynamicConfigKindView::Select {
            current_value: values[0].0.into(),
            choices: values
                .iter()
                .map(|(value, label)| DynamicConfigChoiceView {
                    value: (*value).into(),
                    label: (*label).into(),
                    description: None,
                    group: None,
                })
                .collect(),
        },
    }
}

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
            programs: Vec::new(),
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
            programs: Vec::new(),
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
        config_options: vec![select(
            "model",
            "model",
            &[("default-sonnet", "Sonnet"), ("default-opus", "Opus")],
        )],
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

const CONVERSATION: usize = 0;
const SETTINGS: usize = 1;
const CHOOSE: usize = 2;
const CATALOG: usize = 3;

fn wheel(cx: &mut VisualTestContext, at: (f32, f32), dy: f32) {
    cx.simulate_event(ScrollEvent {
        position: point(px(at.0), px(at.1)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        ..Default::default()
    });
    cx.run_until_parked();
}

/// Lets every bounce finish: each frame advances by real clock time.
fn settle(cx: &mut VisualTestContext, view: &Entity<ChatSidebarView>) {
    for _ in 0..60 {
        cx.executor().advance_clock(Duration::from_millis(16));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

/// Opens a sidebar and returns it with the four elastic areas.
fn open_elastic(
    cx: &mut TestAppContext,
    snapshot: ChatSidebarSnapshot,
) -> (
    &mut VisualTestContext,
    Entity<ChatSidebarView>,
    [ElasticScroll; 4],
) {
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(320.), px(480.)),
        ChatSidebarConfig {
            initial_snapshot: snapshot,
            ..Default::default()
        },
    );
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    cx.run_until_parked();
    let areas = view.read_with(cx, |v, _| v.elastic_areas_for_test());
    (cx, view, areas)
}

/// Stretches past the top, then past the bottom, and finds everything at rest after each.
fn bounces_at_both_ends(
    cx: &mut VisualTestContext,
    view: &Entity<ChatSidebarView>,
    area: &ElasticScroll,
    at: (f32, f32),
) {
    wheel(cx, at, 100_000.); // to the top
    area.reset();
    wheel(cx, at, 30.);
    assert!(area.stretch() > 0., "past the top: {}", area.stretch());
    settle(cx, view);
    assert!(!area.is_active());

    wheel(cx, at, -100_000.); // to the bottom
    area.reset();
    wheel(cx, at, -30.);
    assert!(area.stretch() < 0., "past the bottom: {}", area.stretch());
    settle(cx, view);
    assert!(!area.is_active());
}

fn long_conversation() -> ChatSidebarSnapshot {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = (0..30)
        .map(|i| {
            ChatMessageSpec::new(
                format!("m-{i}"),
                ChatRole::Assistant,
                "AI",
                "A paragraph long enough to wrap over several lines in a narrow sidebar.",
            )
        })
        .collect();
    snap.messages.last_mut().unwrap().status = ChatStreamStatus::Streaming;
    snap.active_turn = Some(ActiveTurnState {
        turn_id: "t".into(),
        streaming_message_id: Some("m-29".into()),
        phase: TurnPhase::Streaming,
        cancellable: true,
    });
    snap
}

fn many_agents() -> Vec<AgentDescriptor> {
    (0..12)
        .map(|i| {
            let mut agent = sample_agents().remove(0);
            agent.id = format!("agent-{i}");
            agent.display_name = format!("Assistant {i}");
            agent
        })
        .collect()
}

#[gpui::test]
fn conversation_bounces_without_changing_follow_or_blocking_the_stream(cx: &mut TestAppContext) {
    let (cx, view, areas) = open_elastic(cx, long_conversation());
    let area = &areas[CONVERSATION];
    let at = (160., 100.);
    let stream = |cx: &mut VisualTestContext| {
        view.update(cx, |v, cx| {
            v.append_stream_chunk("m-29", "\n\nMore text arriving.", cx)
                .unwrap();
        });
        cx.run_until_parked();
    };

    // Streaming alone never starts a bounce.
    stream(cx);
    assert!(!area.is_active());

    // Stream while bouncing at the bottom: still following.
    wheel(cx, at, -30.);
    assert!(area.stretch() < 0.);
    stream(cx);
    view.read_with(cx, |v, _| assert!(!v.is_transcript_scrolled_away()));
    settle(cx, &view);
    assert!(!area.is_active());

    // Stream while bouncing at the top: still scrolled away, and the top stays put.
    view.update(cx, |v, cx| {
        v.transcript_list().scroll_to(gpui::ListOffset::default());
        cx.notify();
    });
    cx.run_until_parked();
    wheel(cx, at, 30.);
    assert!(area.stretch() > 0.);
    stream(cx);
    view.read_with(cx, |v, _| {
        assert!(v.is_transcript_scrolled_away());
        assert_eq!(v.transcript_list().logical_scroll_top().item_ix, 0);
    });
    settle(cx, &view);
    assert!(!area.is_active());
}

#[gpui::test]
fn short_conversation_does_not_stretch(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new("m", ChatRole::User, "You", "Hi")];
    let (cx, _view, areas) = open_elastic(cx, snap);
    wheel(cx, (160., 100.), 30.);
    wheel(cx, (160., 100.), -30.);
    assert!(!areas[CONVERSATION].is_active());
}

#[gpui::test]
fn settings_bounce_and_do_not_scroll_the_conversation_underneath(cx: &mut TestAppContext) {
    let (cx, view, areas) = open_elastic(cx, long_conversation());
    view.update(cx, |v, cx| v.set_settings_open(true, cx));
    cx.run_until_parked();
    let at = (160., 200.);
    bounces_at_both_ends(cx, &view, &areas[SETTINGS], at);
    assert!(!areas[CONVERSATION].is_active());
    view.read_with(cx, |v, _| assert!(!v.is_transcript_scrolled_away()));
}

#[gpui::test]
fn assistant_list_bounces_and_follows_setting_and_reduced_motion(cx: &mut TestAppContext) {
    // Acknowledged: the privacy notice would squeeze the list to one row at this height.
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.connection = AgentConnectionState::Disconnected;
    snap.agents = many_agents();
    let (cx, view, areas) = open_elastic(cx, snap);
    let area = &areas[CHOOSE];
    let at = (160., 120.);
    bounces_at_both_ends(cx, &view, area, at);

    // The list is at its bottom. Off: a live stretch drops and no new one starts.
    wheel(cx, at, -30.);
    view.update(cx, |v, cx| v.set_elastic_scrolling(false, cx));
    cx.run_until_parked();
    assert!(!area.is_active());
    wheel(cx, at, -30.);
    assert!(!area.is_active());

    view.update(cx, |v, cx| v.set_elastic_scrolling(true, cx));
    cx.update(|_, cx| cx.set_reduce_motion(true));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    wheel(cx, at, -30.);
    assert!(!area.is_active());
}

#[gpui::test]
fn catalog_bounces_at_both_ends(cx: &mut TestAppContext) {
    let mut snap = long_conversation();
    snap.catalog = Some(CatalogView::Ready {
        entries: (0..30)
            .map(|i| CatalogEntryView {
                id: format!("agent-{i}"),
                name: format!("Assistant {i}"),
                publisher: "Publisher".into(),
                description: "Reads papers.".into(),
                state: CatalogEntryState::Available,
            })
            .collect(),
    });
    let (cx, view, areas) = open_elastic(cx, snap);
    bounces_at_both_ends(cx, &view, &areas[CATALOG], (160., 220.));
    assert!(!areas[CONVERSATION].is_active());
}

#[gpui::test]
fn pending_change_details_still_scroll_by_themselves(cx: &mut TestAppContext) {
    let mut snap = long_conversation();
    snap.pending_changes = vec![PendingChangeView {
        id: "c1".into(),
        title: "Add tags".into(),
        details: (0..20)
            .map(|i| (format!("Tag {i}"), "alpha".into()))
            .collect(),
        destructive: false,
        alone: false,
        plugin: false,
    }];
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(320.), px(700.)),
        ChatSidebarConfig {
            initial_snapshot: snap,
            ..Default::default()
        },
    );
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    cx.run_until_parked();
    let areas = view.read_with(cx, |v, _| v.elastic_areas_for_test());
    let details = view.read_with(cx, |v, _| v.change_details_scroll_for_test());
    let bounds = details.bounds();
    let at = (f32::from(bounds.center().x), f32::from(bounds.center().y));
    assert!(details.max_offset().y > px(0.), "details overflow");
    wheel(cx, at, -40.);
    assert_eq!(details.offset().y, px(-40.));
    assert!(areas.iter().all(|area| !area.is_active()));
}

/// A window whose ancestor records every key that gets past the pane.
struct Host {
    view: Entity<ChatSidebarView>,
    heard: Rc<RefCell<Vec<String>>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let heard = self.heard.clone();
        div()
            .size_full()
            .on_key_down(move |ev, _, _| heard.borrow_mut().push(ev.keystroke.key.clone()))
            .child(self.view.clone())
    }
}

fn open_hosted(
    cx: &mut TestAppContext,
    snapshot: ChatSidebarSnapshot,
) -> (
    &mut VisualTestContext,
    Entity<ChatSidebarView>,
    Rc<RefCell<Vec<String>>>,
) {
    cx.update(ely_core::init_for_tests);
    let heard = Rc::new(RefCell::new(Vec::new()));
    let log = heard.clone();
    let mut out = None;
    let handle = cx.open_window(size(px(320.), px(480.)), |window, cx| {
        let view = cx.new(|cx| {
            ChatSidebarView::new(
                window,
                cx,
                ChatSidebarConfig {
                    initial_snapshot: snapshot,
                    ..Default::default()
                },
            )
        });
        out = Some(view.clone());
        Host { view, heard: log }
    });
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    cx.run_until_parked();
    (cx, out.unwrap(), heard)
}

fn click(cx: &mut VisualTestContext, at: (f32, f32)) {
    cx.simulate_click(point(px(at.0), px(at.1)), Modifiers::default());
    cx.run_until_parked();
}

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

fn composer_text(cx: &mut VisualTestContext, view: &Entity<ChatSidebarView>) -> String {
    view.read_with(cx, |v, cx| v.composer().read(cx).text().to_string())
}

#[gpui::test]
fn keys_in_the_pane_scroll_the_conversation_and_stop_there(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, long_conversation());
    let top = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| v.transcript_list().logical_scroll_top())
    };
    click(cx, (5., 150.));
    cx.update(|window, cx| assert!(view.read(cx).pane_focus().is_focused(window)));

    keys(cx, "home");
    assert_eq!(top(cx).item_ix, 0);
    keys(cx, "down");
    assert_eq!(top(cx).offset_in_item, px(40.));
    keys(cx, "up");
    assert_eq!(top(cx).offset_in_item, px(0.));
    keys(cx, "pagedown");
    let paged = top(cx).item_ix;
    assert!(paged > 0);
    keys(cx, "pageup space");
    assert_eq!(top(cx).item_ix, paged);
    keys(cx, "end");
    view.read_with(cx, |v, _| assert!(!v.is_transcript_scrolled_away()));
    keys(cx, "delete backspace");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());

    // Typing moves to the message box and types there.
    keys(cx, "m");
    assert_eq!(composer_text(cx, &view), "m");
    keys(cx, "space / + - 7");
    assert_eq!(composer_text(cx, &view), "m /+-7");
}

#[gpui::test]
fn a_short_conversation_starts_at_the_top_and_follows_once_it_is_long(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new("m", ChatRole::User, "You", "Hi")];
    let (cx, view, _) = open_hosted(cx, snap);
    view.read_with(cx, |v, _| {
        let list = v.transcript_list();
        let first = list.bounds_for_item(0).unwrap();
        assert!(first.top() - list.viewport_bounds().top() < px(1.));
    });
    for i in 0..30 {
        view.update(cx, |v, cx| {
            v.push_message(
                ChatMessageSpec::new(format!("n{i}"), ChatRole::User, "You", "Another message"),
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
    }
    view.read_with(cx, |v, _| {
        assert!(v.transcript_list().logical_scroll_top().item_ix > 0);
        assert!(!v.is_transcript_scrolled_away());
    });
}

#[gpui::test]
fn a_running_tool_is_named_once(cx: &mut TestAppContext) {
    let mut snap = long_conversation();
    snap.messages.last_mut().unwrap().tool_calls = vec![ToolCallView {
        id: "t1".into(),
        name: "search".into(),
        label: "Searched your papers".into(),
        summary: None,
        done: false,
        failed: false,
    }];
    snap.active_turn.as_mut().unwrap().phase = TurnPhase::WaitingTool {
        label: "Searched your papers".into(),
    };
    let (cx, view, _) = open_hosted(cx, snap);
    view.read_with(cx, |v, cx| {
        assert_eq!(v.working_status_text(cx).as_deref(), Some("Working…"));
    });
}

#[gpui::test]
fn waiting_sign_in_offers_only_cancel(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.sign_in = Some(SignInView {
        agent_name: "Claude Code".into(),
        methods: vec![SignInMethodView {
            id: "browser".into(),
            name: "Sign in with browser".into(),
            description: None,
        }],
        waiting: true,
        error: None,
    });
    let (cx, view, _) = open_hosted(cx, snap);
    view.update(cx, |v, _| v.drain_events());
    // Tab to each control in turn and press it. Some open a page that takes the keyboard.
    let mut events = Vec::new();
    for steps in 1..14 {
        keys(cx, "escape");
        click(cx, (5., 150.));
        for _ in 0..steps {
            keys(cx, "tab");
        }
        let space = gpui::Keystroke::parse("space").unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: space.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: space });
        cx.run_until_parked();
        events.extend(view.update(cx, |v, _| v.drain_events()));
    }
    assert!(
        events
            .iter()
            .any(|e| e.event == ChatSidebarEvent::DisconnectAgent)
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event, ChatSidebarEvent::SignIn { .. }))
    );
}

#[gpui::test]
fn escape_closes_the_open_page_and_tab_stays_in_the_pane(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    view.update(cx, |v, cx| v.set_settings_open(true, cx));
    cx.run_until_parked();
    click(cx, (5., 150.));
    keys(cx, "escape");
    view.read_with(cx, |v, _| assert!(!v.is_settings_open()));
    for _ in 0..20 {
        keys(cx, "tab");
        cx.update(|window, cx| {
            let pane = view.read(cx).pane_focus().clone();
            assert!(pane.contains_focused(window, cx));
        });
    }
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn enter_in_the_assistant_search_sends_nothing(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.catalog = Some(CatalogView::Ready { entries: vec![] });
    let (cx, view, _) = open_hosted(cx, snap);
    view.update(cx, |v, cx| {
        v.fill_composer("A question", cx);
        v.drain_events();
    });
    let search = view.read_with(cx, |v, cx| v.catalog_search_input().read(cx).focus().clone());
    cx.update(|window, cx| window.focus(&search, cx));
    keys(cx, "enter");
    let events = view.update(cx, |v, _| v.drain_events());
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(composer_text(cx, &view), "A question");
}

#[gpui::test]
fn ctrl_c_copies_the_text_selected_in_the_conversation(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new(
        "m",
        ChatRole::Assistant,
        "AI",
        "Kappa stayed high.",
    )];
    let (cx, view, heard) = open_hosted(cx, snap);
    let row = view.read_with(cx, |v, _| v.transcript_list().bounds_for_item(0).unwrap());
    let y = row.top() + px(10.);
    let (from, to) = (point(row.left(), y), point(row.right() - px(1.), y));
    cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    keys(cx, "secondary-c");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("Kappa stayed high."));
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

const CITED: &str = "As shown [Vaswani 2017, p. 4](cite:ABCD1234#p=4).\n\n- one\n- two\n\n\
| a | b |\n|---|---|\n| 1 | 2 |\n\nSee [here](cite:ZZZZ0000).";

/// What `CITED` reads as.
const CITED_TEXT: &str =
    "As shown (Vaswani 2017, p. 4).\n- one\n- two\n\na\tb\n1\t2\n\nSee here.";

fn cited_answer() -> ChatSidebarSnapshot {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.citation_previews = BTreeMap::from([(
        "cite:ABCD1234#p=4".to_owned(),
        CitationPreview {
            short_label: "Vaswani 2017, p. 4".into(),
            paper_title: "Attention is all you need".into(),
            section: None,
            page_label: Some("p. 4".into()),
            quote: None,
            kind: CitationKind::Page,
        },
    )]);
    snap.messages = vec![ChatMessageSpec::new("m", ChatRole::Assistant, "AI", CITED)];
    snap
}

fn row_bounds(cx: &mut VisualTestContext, view: &Entity<ChatSidebarView>) -> Bounds<Pixels> {
    view.read_with(cx, |v, _| v.transcript_list().bounds_for_item(0).unwrap())
}

fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

/// Space, as a press and a release: what presses the focused button.
fn press_space(cx: &mut VisualTestContext) {
    let space = gpui::Keystroke::parse("space").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: space.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: space });
    cx.run_until_parked();
}

#[gpui::test]
fn an_answer_with_citations_can_be_selected_and_copied(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, cited_answer());
    let row = row_bounds(cx, &view);
    click(cx, (f32::from(row.left()) + 3., f32::from(row.top()) + 8.));
    keys(cx, "secondary-a secondary-c");
    assert_eq!(clipboard(cx).as_deref(), Some(CITED_TEXT));

    // A drag along the first line takes the chip as its label.
    let y = row.top() + px(8.);
    drag(cx, point(row.left(), y), point(row.right() - px(1.), y));
    keys(cx, "secondary-c");
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("As shown (Vaswani 2017, p. 4).")
    );
}

#[gpui::test]
fn a_drag_goes_on_outside_the_message(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, cited_answer());
    let row = row_bounds(cx, &view);
    // To a place far below the answer: everything after the start is selected.
    drag(
        cx,
        point(row.left(), row.top() + px(8.)),
        point(row.left() + px(20.), row.bottom() + px(60.)),
    );
    keys(cx, "secondary-c");
    assert_eq!(clipboard(cx).as_deref(), Some(CITED_TEXT));
}

#[gpui::test]
fn the_copy_button_copies_readable_text_and_keeps_the_keyboard(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, cited_answer());
    let mut copied = None;
    for steps in 1..14 {
        keys(cx, "escape");
        click(cx, (5., 150.));
        for _ in 0..steps {
            keys(cx, "tab");
        }
        press_space(cx);
        copied = view.read_with(cx, |v, _| v.copied_message_for_test().map(str::to_owned));
        if copied.is_some() {
            break;
        }
    }
    assert_eq!(copied.as_deref(), Some("m"));
    let text = clipboard(cx).unwrap();
    assert_eq!(text, CITED_TEXT);
    assert!(!text.contains("cite:"));
    // Still on the button: the keys stay in the chat.
    cx.update(|window, cx| {
        assert!(view.read(cx).pane_focus().contains_focused(window, cx));
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert_eq!(v.copied_message_for_test(), None));
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn the_users_own_message_can_be_selected_and_copied(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new(
        "m",
        ChatRole::User,
        "You",
        "Compare them.",
    )];
    let (cx, view, _) = open_hosted(cx, snap);
    let row = row_bounds(cx, &view);
    // Inside the bubble, which sits at the right, above the copy button.
    click(
        cx,
        (f32::from(row.right()) - 30., f32::from(row.top()) + 16.),
    );
    keys(cx, "secondary-a secondary-c");
    assert_eq!(clipboard(cx).as_deref(), Some("Compare them."));
}

#[gpui::test]
fn a_clicked_message_scrolled_out_of_view_keeps_the_keys(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, long_conversation());
    let top = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| v.transcript_list().logical_scroll_top())
    };
    click(cx, (100., 150.));
    let start = top(cx).item_ix;
    keys(cx, "home");
    assert!(start > 3, "the clicked message is far from the top: {start}");
    assert_eq!(top(cx).item_ix, 0);
    keys(cx, "down");
    assert_eq!(top(cx).offset_in_item, px(40.));
    keys(cx, "delete");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn scrolling_keys_move_the_open_page(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, long_conversation());
    let settings = view.read_with(cx, |v, _| v.page_scrolls_for_test()[0].clone());
    view.update(cx, |v, cx| v.set_settings_open(true, cx));
    cx.run_until_parked();
    click(cx, (5., 150.));
    let max = settings.max_offset().y;
    assert!(max > px(40.), "the settings overflow");
    let before = view.read_with(cx, |v, _| v.transcript_list().logical_scroll_top().item_ix);
    keys(cx, "down");
    assert_eq!(settings.offset().y, px(-40.));
    keys(cx, "up");
    assert_eq!(settings.offset().y, px(0.));
    keys(cx, "pagedown");
    assert!(settings.offset().y < px(0.));
    keys(cx, "pageup");
    assert_eq!(settings.offset().y, px(0.));
    keys(cx, "end");
    assert_eq!(settings.offset().y, -max);
    keys(cx, "home");
    assert_eq!(settings.offset().y, px(0.));
    let after = view.read_with(cx, |v, _| v.transcript_list().logical_scroll_top().item_ix);
    assert_eq!(after, before);
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn page_keys_scroll_the_catalog_from_its_search_box(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.catalog = Some(CatalogView::Ready {
        entries: (0..30)
            .map(|i| CatalogEntryView {
                id: format!("agent-{i}"),
                name: format!("Assistant {i}"),
                publisher: "Publisher".into(),
                description: "Reads papers.".into(),
                state: CatalogEntryState::Available,
            })
            .collect(),
    });
    let (cx, view, _) = open_hosted(cx, snap);
    let catalog = view.read_with(cx, |v, _| v.page_scrolls_for_test()[1].clone());
    let search = view.read_with(cx, |v, cx| v.catalog_search_input().read(cx).focus().clone());
    cx.update(|window, cx| window.focus(&search, cx));
    keys(cx, "pagedown");
    assert!(catalog.offset().y < px(0.));
    keys(cx, "pageup");
    assert_eq!(catalog.offset().y, px(0.));
}

#[gpui::test]
fn escape_in_the_message_box_moves_out_on_the_second_press(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    let composer = view.read_with(cx, |v, cx| v.composer().read(cx).focus().clone());
    cx.update(|window, cx| window.focus(&composer, cx));
    keys(cx, "h i");
    heard.borrow_mut().clear();
    let in_box = |cx: &mut VisualTestContext| cx.update(|window, _| composer.is_focused(window));

    view.update(cx, |v, cx| v.set_scope_menu_open(true, cx));
    keys(cx, "escape");
    view.read_with(cx, |v, _| assert!(!v.is_scope_menu_open()));
    assert!(in_box(cx));
    keys(cx, "escape");
    assert!(!in_box(cx));
    cx.update(|window, cx| assert!(view.read(cx).pane_focus().is_focused(window)));
    assert_eq!(composer_text(cx, &view), "hi");

    // With nothing open the first press does nothing, and typing starts the count again.
    cx.update(|window, cx| window.focus(&composer, cx));
    keys(cx, "escape");
    assert!(in_box(cx));
    keys(cx, "x");
    keys(cx, "escape");
    assert!(in_box(cx));
    keys(cx, "escape");
    assert!(!in_box(cx));
    assert_eq!(composer_text(cx, &view), "hix");
    assert!(!heard.borrow().contains(&"escape".to_owned()));
}

#[gpui::test]
fn editing_keys_act_on_the_text_of_the_message_box(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    let composer = view.read_with(cx, |v, cx| v.composer().read(cx).focus().clone());
    cx.update(|window, cx| window.focus(&composer, cx));
    keys(cx, "h e l l o space w o r l d");
    assert_eq!(composer_text(cx, &view), "hello world");
    heard.borrow_mut().clear();

    keys(cx, "secondary-a secondary-c");
    assert_eq!(clipboard(cx).as_deref(), Some("hello world"));
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("-".into()));
    keys(cx, "secondary-x");
    assert_eq!(composer_text(cx, &view), "");
    assert_eq!(clipboard(cx).as_deref(), Some("hello world"));
    keys(cx, "secondary-v");
    assert_eq!(composer_text(cx, &view), "hello world");
    keys(cx, "secondary-z");
    assert_eq!(composer_text(cx, &view), "");
    keys(cx, "secondary-shift-z");
    assert_eq!(composer_text(cx, &view), "hello world");
    keys(cx, "home delete");
    assert_eq!(composer_text(cx, &view), "ello world");
    keys(cx, "end backspace");
    assert_eq!(composer_text(cx, &view), "ello worl");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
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
                programs: Vec::new(),
                missing_adapter_steps: None,
                upstream_url: None,
            }];
            snap.selected_agent_id = Some("antigravity".into());
            snap.config_options = vec![select(
                "model",
                "model",
                &[("gemini-neon-xhigh", "Gemini Neon Experimental Ultra High Reasoning")],
            )];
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
        // The open PDF has no question of its own without its chip.
        let s1 = view.read(cx).suggestion_prompts();
        assert_eq!(s1.len(), 3);
        assert!(!s1.contains(&"Summarise the open PDF"));

        let mut pdf = connected_snapshot(Some("claude-code"));
        pdf.context_chips = vec![ContextChipView {
            id: "pdf".into(),
            kind: ContextChipKind::OpenPdf,
            label: "Smith 2024.pdf".into(),
            detail: None,
            image: None,
        }];
        view.update(cx, |v, cx| v.apply_snapshot(pdf, window, cx).unwrap());
        let s2 = view.read(cx).suggestion_prompts();
        assert_eq!(s2.len(), 4);
        assert!(s2.contains(&"Summarise the open PDF"));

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

            // A question during an answer is sent too: it waits in the controller's queue.
            v.set_active_turn(
                Some(ActiveTurnState {
                    turn_id: "turn-1".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                }),
                cx,
            );
            assert!(v.can_submit_now());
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
        programs: Vec::new(),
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
        programs: Vec::new(),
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
    let MdBlock::Paragraph(p0) = &items[0].blocks[0] else {
        panic!("first item must hold Paragraph: {:?}", items[0]);
    };
    assert!(
        matches!(&p0[0], MdInline::Strong(_)),
        "expected Strong first: {p0:?}"
    );
    assert!(p0.iter().any(|n| matches!(n, MdInline::Citation { target, .. } if target.canonical_uri() == "cite:SY002ED3#L12")));

    // Second list item contains a nested List with Emphasis, inline Code, and Figure citation.
    assert!(
        items[1]
            .blocks
            .iter()
            .any(|b| matches!(b, MdBlock::List { .. })),
        "second item must contain nested List: {:?}",
        items[1]
    );

    // Second block is a Table whose body cell contains the Table 2 citation chip.
    let MdBlock::Table { head, rows, .. } = &blocks[1] else {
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
            programs: Vec::new(),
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
            programs: Vec::new(),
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

#[test]
fn working_phase_labels_elapsed_and_detail_truncation() {
    assert_eq!(turn_phase_label(&TurnPhase::Starting), "Starting…");
    assert_eq!(turn_phase_label(&TurnPhase::Thinking), "Thinking…");
    assert_eq!(turn_phase_label(&TurnPhase::Streaming), "Writing…");
    assert_eq!(turn_phase_label(&TurnPhase::Cancelling), "Stopping…");
    assert_eq!(
        turn_phase_label(&TurnPhase::WaitingTool {
            label: "Searched your papers".into()
        }),
        "Searching your papers…"
    );
    assert_eq!(
        turn_phase_label(&TurnPhase::WaitingTool {
            label: "Read paper".into()
        }),
        "Reading paper…"
    );
    assert_eq!(
        turn_phase_label(&TurnPhase::WaitingTool {
            label: "Viewed figure".into()
        }),
        "Viewing figure…"
    );
    assert_eq!(
        turn_phase_label(&TurnPhase::WaitingTool {
            label: "Suggested tags".into()
        }),
        "Suggesting tags…"
    );
    assert_eq!(
        present_tense_tool_label("custom_tool"),
        "custom_tool…"
    );
    assert_eq!(present_tense_tool_label("   "), "Working…");

    assert_eq!(format_elapsed(Duration::from_secs(0)), None);
    assert_eq!(format_elapsed(Duration::from_secs(1)), None);
    assert_eq!(format_elapsed(Duration::from_secs(2)), Some("2s".into()));
    assert_eq!(format_elapsed(Duration::from_secs(12)), Some("12s".into()));
    assert_eq!(
        format_elapsed(Duration::from_secs(65)),
        Some("1m 05s".into())
    );
    assert_eq!(
        format_elapsed(Duration::from_secs(120)),
        Some("2m 00s".into())
    );

    let short = "One short line.";
    assert_eq!(truncate_detail_lines(short, 6, 30), (short.into(), false));
    let long = (0..10)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (cut, was_cut) = truncate_detail_lines(&long, 6, 30);
    assert!(was_cut);
    assert!(cut.ends_with('…'));
    assert!(cut.lines().count() <= 6);
}

#[gpui::test]
fn turn_timer_ticks_keeps_start_and_stops_when_turn_ends(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new("u-1", ChatRole::User, "You", "Hello")];
    snap.active_turn = Some(ActiveTurnState {
        turn_id: "turn-42".into(),
        streaming_message_id: None,
        phase: TurnPhase::Thinking,
        cancellable: true,
    });
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(720.)),
        ChatSidebarConfig {
            initial_snapshot: snap.clone(),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert!(view.read(cx).is_turn_timer_running());
        assert_eq!(
            view.read(cx).working_status_text(cx).as_deref(),
            Some("Thinking…")
        );
    })
    .unwrap();

    // Advance clock past 2 seconds without sending any new snapshot.
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            view.read(cx).working_status_text(cx).as_deref(),
            Some("Thinking… 5s")
        );

        // New snapshot with the SAME turn_id preserves elapsed start.
        let mut s2 = snap.clone();
        s2.active_turn.as_mut().unwrap().phase = TurnPhase::Streaming;
        view.update(cx, |v, cx| v.apply_snapshot(s2, window, cx).unwrap());
        assert_eq!(
            view.read(cx).working_status_text(cx).as_deref(),
            Some("Writing… 5s")
        );

        // Pending change pauses the timer and shows "Waiting for your approval".
        let mut s_wait = snap.clone();
        s_wait.pending_changes = vec![PendingChangeView {
            id: "chg-1".into(),
            title: "Add tags".into(),
            details: vec![("Tags".into(), "ai".into())],
            destructive: false,
            alone: false,
            plugin: false,
        }];
        view.update(cx, |v, cx| v.apply_snapshot(s_wait, window, cx).unwrap());
        let _ = window.draw(cx);
        assert!(!view.read(cx).is_turn_timer_running());
        assert_eq!(
            view.read(cx).working_status_text(cx).as_deref(),
            Some("Waiting for your approval")
        );

        // Ending the turn stops the timer completely.
        let mut s_done = snap.clone();
        s_done.active_turn = None;
        view.update(cx, |v, cx| v.apply_snapshot(s_done, window, cx).unwrap());
        assert!(!view.read(cx).is_turn_timer_running());
        assert_eq!(view.read(cx).working_status_text(cx), None);

        // Connecting with user's question shows "Connecting to <assistant>…".
        let mut s_conn = connected_snapshot(Some("claude-code"));
        s_conn.connection = AgentConnectionState::Connecting;
        s_conn.messages = vec![ChatMessageSpec::new("u-1", ChatRole::User, "You", "Hi")];
        view.update(cx, |v, cx| v.apply_snapshot(s_conn, window, cx).unwrap());
        let _ = window.draw(cx);
        assert_eq!(
            view.read(cx).working_status_text(cx).as_deref(),
            Some("Connecting to Claude Code…")
        );
    })
    .unwrap();
}

#[gpui::test]
fn enter_sends_while_the_assistant_is_still_connecting(cx: &mut TestAppContext) {
    let mut connecting = connected_snapshot(Some("claude-code"));
    connecting.connection = AgentConnectionState::Connecting;
    let (cx, view, _) = open_hosted(cx, connecting);
    cx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    cx.simulate_input("Which papers are about sleep?");
    keys(cx, "enter");
    let sent = view.update(cx, |v, _| v.drain_events());
    assert!(
        sent.iter().any(|e| matches!(&e.event, ChatSidebarEvent::SubmitPrompt { text, .. }
            if text == "Which papers are about sleep?")),
        "{sent:?}"
    );
    assert_eq!(composer_text(cx, &view), "");
}

#[gpui::test]
fn questions_sent_during_an_answer_are_shown_and_can_go_first(cx: &mut TestAppContext) {
    let mut busy = connected_snapshot(Some("claude-code"));
    busy.active_turn = Some(ActiveTurnState {
        turn_id: "turn-1".into(),
        streaming_message_id: None,
        phase: TurnPhase::Streaming,
        cancellable: true,
    });
    let (cx, view, _) = open_hosted(cx, busy.clone());
    cx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    cx.simulate_input("And in children?");
    keys(cx, "enter");
    let sent = view.update(cx, |v, _| v.drain_events());
    assert!(matches!(&sent[0].event, ChatSidebarEvent::SubmitPrompt { text, .. } if text == "And in children?"));
    assert_eq!(composer_text(cx, &view), "");

    busy.rev += 1;
    busy.queued = vec![QueuedQuestionView { id: "q-7".into(), text: "And in children?".into() }];
    cx.update(|window, cx| view.update(cx, |v, cx| v.apply_snapshot(busy, window, cx).unwrap()));
    cx.run_until_parked();
    for (button, event) in [
        ("queued-send-0", ChatSidebarEvent::SendQueued { id: "q-7".into() }),
        ("queued-rm-0", ChatSidebarEvent::RemoveQueued { id: "q-7".into() }),
    ] {
        let bounds = cx.debug_bounds(button).expect(button);
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
        let events = view.update(cx, |v, _| v.drain_events());
        assert_eq!(events.iter().map(|e| &e.event).collect::<Vec<_>>(), [&event]);
    }
}

/// Waits until an approval on screen can be given.
fn arm(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.executor().advance_clock(ARM_AFTER);
    cx.run_until_parked();
}

fn changing(rev: u64, ids: &[&str]) -> ChatSidebarSnapshot {
    let mut snapshot = connected_snapshot(Some("claude-code"));
    snapshot.rev += rev;
    snapshot.scope_mode = ChatScopeMode::WholeLibrary;
    snapshot.pending_changes = ids
        .iter()
        .map(|id| PendingChangeView {
            id: (*id).into(),
            title: format!("Change {id}"),
            details: vec![("Tags".into(), "alpha".into())],
            destructive: id.starts_with("destroy"),
            alone: id.starts_with("plugin"),
            plugin: id.starts_with("plugin"),
        })
        .collect();
    snapshot
}

/// The changes answered since the last call, and how.
fn answered(cx: &mut VisualTestContext, view: &Entity<ChatSidebarView>) -> Vec<(String, bool)> {
    sent(cx, view)
        .into_iter()
        .filter_map(|event| match event {
            ChatSidebarEvent::AnswerChange { id, allow } => Some((id, allow)),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn pending_changes_approval_events_and_destructive_guard(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, changing(0, &["c1", "c2"]));
    arm(cx);
    view.update(cx, |v, cx| {
        assert!(v.answer_change("c1", false, cx));
        assert!(!v.answer_change("c1", true, cx), "must not double-answer");
    });
    assert_eq!(answered(cx, &view), [("c1".into(), false)]);
    apply(cx, &view, changing(1, &["c1", "c2"]));
    let kept = view.read_with(cx, |v, _| v.answered_change("c1"));
    assert_eq!(kept, Some(false), "the answer survives a new snapshot with the same change");

    // Allow all answers what is left.
    arm(cx);
    assert_eq!(view.update(cx, |v, cx| v.answer_all_changes_allow(cx)), 1);
    assert_eq!(answered(cx, &view), [("c2".into(), true)]);

    apply(cx, &view, changing(2, &["a1", "a2"]));
    arm(cx);
    press(cx, "change-allow-all");
    assert_eq!(answered(cx, &view), [("a1".into(), true), ("a2".into(), true)]);

    // Not when one of them destroys something.
    apply(cx, &view, changing(3, &["d1", "destroy"]));
    arm(cx);
    assert!(cx.debug_bounds("change-allow-all").is_none());
    assert_eq!(view.update(cx, |v, cx| v.answer_all_changes_allow(cx)), 0);
    assert!(answered(cx, &view).is_empty());

    // A plugin's tool is answered alone, wherever it is in the list.
    for (rev, ids) in [(4, ["p1", "plugin"]), (5, ["plugin", "p1"])] {
        apply(cx, &view, changing(rev, &ids));
        arm(cx);
        assert!(cx.debug_bounds("change-allow-all").is_none());
        assert_eq!(view.update(cx, |v, cx| v.answer_all_changes_allow(cx)), 0);
        assert!(answered(cx, &view).is_empty());
        press(cx, "change-allow");
        assert_eq!(answered(cx, &view), [(ids[0].into(), true)]);
    }
}

#[gpui::test]
fn an_approval_takes_no_click_that_was_meant_for_something_else(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, changing(0, &["c1", "c2", "c3"]));
    cx.simulate_resize(size(px(360.), px(720.)));
    cx.run_until_parked();
    press(cx, "change-allow");
    press(cx, "change-allow-all");
    assert!(answered(cx, &view).is_empty(), "the card has just appeared");

    // The second click of a double-click meets the next change.
    arm(cx);
    press(cx, "change-allow");
    press(cx, "change-allow");
    assert_eq!(answered(cx, &view), [("c1".into(), true)]);

    // One more change came, which "Allow all" would answer too.
    arm(cx);
    apply(cx, &view, changing(1, &["c1", "c2", "c3", "c4"]));
    press(cx, "change-allow-all");
    assert!(answered(cx, &view).is_empty(), "nobody can have read the new one");

    // The card moves up when the message box grows.
    arm(cx);
    let before = cx.debug_bounds("change-allow").unwrap();
    view.update(cx, |v, cx| v.fill_composer("one\ntwo\nthree\nfour", cx));
    cx.run_until_parked();
    let after = cx.debug_bounds("change-allow").unwrap();
    assert_ne!(before, after);
    press(cx, "change-allow");
    assert!(answered(cx, &view).is_empty(), "the card has just moved");

    // The click that brings the window to the front.
    arm(cx);
    cx.deactivate_window();
    cx.run_until_parked();
    press(cx, "change-allow");
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    press(cx, "change-allow");
    assert!(answered(cx, &view).is_empty());

    // Saying no works at once.
    press(cx, "change-deny");
    assert_eq!(answered(cx, &view), [("c2".into(), false)]);
    arm(cx);
    press(cx, "change-allow");
    assert_eq!(answered(cx, &view), [("c3".into(), true)]);
}

#[gpui::test]
fn typing_gives_no_approval(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, changing(0, &["c1"]));
    arm(cx);
    cx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    cx.run_until_parked();
    keys(cx, "a");
    press(cx, "change-allow");
    assert!(answered(cx, &view).is_empty(), "somebody typed a moment ago");

    // With the keyboard the card can be answered on purpose. A letter takes the focus back, so
    // that an Enter after it is not an answer.
    let reach = |cx: &mut VisualTestContext| {
        arm(cx);
        cx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
        // The last button of the card is the one before the message box.
        keys(cx, "shift-tab");
    };
    reach(cx);
    keys(cx, "b");
    arm(cx);
    tap(cx, "enter");
    assert!(answered(cx, &view).is_empty());
    reach(cx);
    tap(cx, "enter");
    assert_eq!(answered(cx, &view), [("c1".into(), true)]);
}

#[gpui::test]
fn whole_library_allows_sending_with_zero_papers_and_trusts_valid_keys(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.scope_mode = ChatScopeMode::WholeLibrary;
    snap.scope_item_count = 0;
    snap.selected_item_count = 0;
    snap.context.selected_items.clear();
    snap.context.active_reader = None;
    snap.trusted_citations = TrustedCitations::whole_library();
    snap.sources = vec![
        ChatSourceSpec {
            item_key: "ZZZZ9999".into(),
            title: "Any library paper".into(),
            locator: Some("p=3".into()),
            snippet: None,
            creators_summary: None,
            year: Some(2025),
        },
        ChatSourceSpec {
            item_key: "bad".into(),
            title: "Invalid key".into(),
            locator: None,
            snippet: None,
            creators_summary: None,
            year: None,
        },
    ];
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(720.)),
        ChatSidebarConfig {
            initial_snapshot: snap,
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(ChatScopeMode::default(), ChatScopeMode::WholeLibrary);
        assert_eq!(ChatScopeMode::ALL[0], ChatScopeMode::WholeLibrary);
        view.update(cx, |v, cx| {
            assert!(v.can_submit_now());
            assert_eq!(v.trusted_source_count(), 1);
            assert!(
                parse_trusted_citation_uri("cite:ZZZZ9999#p=3", &TrustedCitations::whole_library())
                    .is_some()
            );
            assert!(
                parse_trusted_citation_uri("cite:badkey#p=1", &TrustedCitations::whole_library())
                    .is_none()
            );
            v.fill_composer("What papers do I have about transformers?", cx);
            let env = v.submit_composer(window, cx).unwrap().expect("sent");
            assert!(matches!(env.event, ChatSidebarEvent::SubmitPrompt { .. }));
        });
    })
    .unwrap();
}

#[test]
fn catalog_filter_and_sort_order() {
    let entries = vec![
        CatalogEntryView {
            id: "u-z".into(),
            name: "Zeta Unavail".into(),
            publisher: "Pub".into(),
            description: "desc".into(),
            state: CatalogEntryState::Unavailable {
                reason: "macOS only".into(),
            },
        },
        CatalogEntryView {
            id: "av-b".into(),
            name: "Bravo Avail".into(),
            publisher: "Anthropic".into(),
            description: "Research tool".into(),
            state: CatalogEntryState::Available,
        },
        CatalogEntryView {
            id: "av-a".into(),
            name: "Alpha Avail".into(),
            publisher: "OpenAI".into(),
            description: "Coding agent".into(),
            state: CatalogEntryState::Available,
        },
        CatalogEntryView {
            id: "ad-b".into(),
            name: "Echo Added".into(),
            publisher: "Google".into(),
            description: "Added agent".into(),
            state: CatalogEntryState::Added,
        },
        CatalogEntryView {
            id: "f-b".into(),
            name: "Delta Found".into(),
            publisher: "Local".into(),
            description: "Installed".into(),
            state: CatalogEntryState::Found,
        },
        CatalogEntryView {
            id: "f-a".into(),
            name: "Charlie Found".into(),
            publisher: "Local".into(),
            description: "Installed".into(),
            state: CatalogEntryState::Found,
        },
    ];

    let ordered: Vec<&str> = filter_and_sort_catalog_entries(&entries, "")
        .into_iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(ordered, vec!["f-a", "f-b", "ad-b", "av-a", "av-b", "u-z"]);

    let by_pub: Vec<&str> = filter_and_sort_catalog_entries(&entries, "ANTHROPIC")
        .into_iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(by_pub, vec!["av-b"]);

    let by_desc: Vec<&str> = filter_and_sort_catalog_entries(&entries, "coding")
        .into_iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(by_desc, vec!["av-a"]);

    assert!(filter_and_sort_catalog_entries(&entries, "no-such-agent").is_empty());
}

#[gpui::test]
fn catalog_60_entries_focus_scroll_280px_and_sign_in_render(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let entries: Vec<CatalogEntryView> = (0..60)
        .map(|i| CatalogEntryView {
            id: format!("agent-{i:02}"),
            name: format!("Assistant {i:02}"),
            publisher: format!("Publisher {}", i % 5),
            description: "Reads papers, answers questions, and suggests careful edits.".into(),
            state: match i % 4 {
                0 => CatalogEntryState::Found,
                1 => CatalogEntryState::Added,
                2 => CatalogEntryState::Available,
                _ => CatalogEntryState::Unavailable {
                    reason: "Unsupported".into(),
                },
            },
        })
        .collect();

    let mut snap = connected_snapshot(Some("claude-code"));
    snap.catalog = Some(CatalogView::Ready { entries });
    let (handle, view) = open_sidebar(
        cx,
        size(px(280.), px(640.)),
        ChatSidebarConfig {
            initial_snapshot: snap.clone(),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            view.read(cx)
                .catalog_search_input()
                .read(cx)
                .focus()
                .is_focused(window),
            "catalog search field should receive focus when catalog opens"
        );

        // Consent panel inside a catalog row renders cleanly at 280px.
        let mut with_install = snap.clone();
        with_install.addon_setup = Some(AddonSetupView {
            agent_id: "agent-02".into(),
            phase: AddonSetupPhase::Consent {
                items: vec![AddonDownloadView {
                    name: "agent-adapter".into(),
                    version: "1.0.0".into(),
                    host: "registry.npmjs.org".into(),
                    bytes: Some(1024 * 1024),
                }],
                total_bytes: Some(1024 * 1024),
                folder: r"C:\Zinc\addons\agent-02".into(),
            },
        });
        view.update(cx, |v, cx| v.apply_snapshot(with_install, window, cx).unwrap());
        let _ = window.draw(cx);

        // Sign-in card with waiting + error renders cleanly alongside transcript.
        let mut si = connected_snapshot(Some("claude-code"));
        si.messages = vec![ChatMessageSpec::new("u-1", ChatRole::User, "You", "Hello")];
        si.sign_in = Some(SignInView {
            agent_name: "Claude Code".into(),
            methods: vec![SignInMethodView {
                id: "browser".into(),
                name: "Sign in with browser".into(),
                description: Some("Opens your browser.".into()),
            }],
            waiting: true,
            error: Some("Timed out.".into()),
        });
        view.update(cx, |v, cx| v.apply_snapshot(si, window, cx).unwrap());
        let _ = window.draw(cx);
        assert!(view.read(cx).sign_in().is_some());
    })
    .unwrap();
}

#[test]
fn scrollbar_geometry_top_middle_end_and_drag() {
    // Fits completely -> no scrollbar.
    assert_eq!(thumb_geometry(300.0, 400.0, 0.0, 394.0), None);
    assert_eq!(thumb_geometry(400.0, 400.0, 0.0, 394.0), None);

    // Top, middle, and end positions.
    let top = thumb_geometry(1000.0, 200.0, 0.0, 200.0).unwrap();
    assert!((top.len - 40.0).abs() < 0.01);
    assert!((top.top - 0.0).abs() < 0.01);
    assert!((top.travel - 160.0).abs() < 0.01);
    assert!((top.max_offset - 800.0).abs() < 0.01);

    let mid = thumb_geometry(1000.0, 200.0, 400.0, 200.0).unwrap();
    assert!((mid.top - 80.0).abs() < 0.01);

    let end = thumb_geometry(1000.0, 200.0, 800.0, 200.0).unwrap();
    assert!((end.top - 160.0).abs() < 0.01);

    // Dragging back from thumb top yields exact scroll offset.
    assert!((offset_for_thumb_top(&mid, 0.0) - 0.0).abs() < 0.01);
    assert!((offset_for_thumb_top(&mid, 80.0) - 400.0).abs() < 0.01);
    assert!((offset_for_thumb_top(&mid, 160.0) - 800.0).abs() < 0.01);
    assert!((offset_for_thumb_top(&mid, 999.0) - 800.0).abs() < 0.01);

    // Clicking empty track centers thumb on click position.
    let click_mid = offset_for_track_click(&mid, 100.0);
    assert!((click_mid - 400.0).abs() < 0.01);

    // Huge list clamps thumb to MIN_THUMB.
    let huge = thumb_geometry(100_000.0, 200.0, 0.0, 200.0).unwrap();
    assert!((huge.len - MIN_THUMB).abs() < 0.01);
}

#[gpui::test]
fn context_chips_paste_drop_and_highlight(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let paste_dir = std::env::temp_dir().join(format!(
        "zn-chat-ui-paste-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&paste_dir);

    let mut snap = connected_snapshot(Some("claude-code"));
    snap.scope_mode = ChatScopeMode::WholeLibrary;
    snap.context_chips = vec![
        ContextChipView {
            id: "c-1".into(),
            kind: ContextChipKind::Papers,
            label: "3 papers".into(),
            detail: Some("Paper A; Paper B; Paper C".into()),
            image: None,
        },
        ContextChipView {
            id: "c-2".into(),
            kind: ContextChipKind::OpenPdf,
            label: "Vaswani 2017, p. 4".into(),
            detail: Some("Attention Is All You Need".into()),
            image: None,
        },
        ContextChipView {
            id: "c-3".into(),
            kind: ContextChipKind::Selection,
            label: "2 lines selected".into(),
            detail: Some("Exact quoted highlight text".into()),
            image: None,
        },
        ContextChipView {
            id: "c-4".into(),
            kind: ContextChipKind::File,
            label: "very-long-attachment-filename-that-should-truncate-nicely.md".into(),
            detail: None,
            image: None,
        },
        ContextChipView {
            id: "c-5".into(),
            kind: ContextChipKind::Collection,
            label: "Digital Pathology".into(),
            detail: None,
            image: None,
        },
    ];
    let (handle, view) = open_sidebar(
        cx,
        size(px(280.), px(640.)),
        ChatSidebarConfig {
            initial_snapshot: snap.clone(),
            paste_dir: Some(paste_dir.clone()),
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        view.update(cx, |v, cx| {
            // Order preserved verbatim as supplied by controller.
            let ids: Vec<&str> = v.context_chips().iter().map(|c| c.id.as_str()).collect();
            assert_eq!(ids, vec!["c-1", "c-2", "c-3", "c-4", "c-5"]);

            // Dismissing emits DismissChip.
            v.dismiss_chip("c-2", cx);
            assert_eq!(
                v.drain_events()[0].event,
                ChatSidebarEvent::DismissChip { id: "c-2".into() }
            );

            // Typing and sending works with chips present.
            v.fill_composer("Summarize these", cx);
            assert!(v.submit_composer(window, cx).unwrap().is_some());

            // Typing and sending works with no chips.
            let mut empty_chips = snap.clone();
            empty_chips.context_chips.clear();
            v.apply_snapshot(empty_chips, window, cx).unwrap();
            assert!(v.context_chips().is_empty());
            v.fill_composer("Hello library", cx);
            assert!(v.submit_composer(window, cx).unwrap().is_some());

            // Paste of text is NOT swallowed (returns false).
            let text_clip = gpui::ClipboardItem::new_string("hello".into());
            assert!(!v.handle_clipboard_paste(Some(text_clip), cx));

            // Paste of image writes PNG to paste_dir and emits AttachPaths.
            let png = vec![
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x00,
            ];
            let img_clip = gpui::ClipboardItem::new_image(&gpui::Image {
                format: gpui::ImageFormat::Png,
                bytes: png.clone(),
                id: 7,
            });
            assert!(v.handle_clipboard_paste(Some(img_clip), cx));
            let evs = v.drain_events();
            match &evs.last().unwrap().event {
                ChatSidebarEvent::AttachPaths { paths } => {
                    assert_eq!(paths.len(), 1);
                    assert!(paths[0].starts_with(&paste_dir));
                    assert_eq!(paths[0].extension().and_then(|e| e.to_str()), Some("png"));
                    assert_eq!(std::fs::read(&paths[0]).unwrap(), png);
                }
                other => panic!("expected AttachPaths, got {other:?}"),
            }

            // Drop of ExternalPaths emits AttachPaths.
            let dropped = std::path::PathBuf::from(r"C:\tmp\paper.pdf");
            assert!(v.handle_external_paths_drop(vec![dropped.clone()], cx));
            assert_eq!(
                v.drain_events().last().unwrap().event,
                ChatSidebarEvent::AttachPaths {
                    paths: vec![dropped]
                }
            );

            // External drop highlight toggle.
            assert!(!v.is_drop_highlighted());
            v.set_drop_highlight(true, cx);
            assert!(v.is_drop_highlighted());
            v.set_drop_highlight(false, cx);
            assert!(!v.is_drop_highlighted());
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    // Without paste_dir, image paste is ignored.
    let (h2, v2) = open_sidebar(
        cx,
        size(px(360.), px(640.)),
        ChatSidebarConfig {
            initial_snapshot: connected_snapshot(Some("claude-code")),
            paste_dir: None,
            ..Default::default()
        },
    );
    cx.update_window(h2.into(), |_, _, cx| {
        v2.update(cx, |v, cx| {
            let img_clip = gpui::ClipboardItem::new_image(&gpui::Image {
                format: gpui::ImageFormat::Png,
                bytes: vec![1, 2, 3],
                id: 9,
            });
            assert!(!v.handle_clipboard_paste(Some(img_clip), cx));
            assert!(v.drain_events().is_empty());
        });
    })
    .unwrap();

    let _ = std::fs::remove_dir_all(&paste_dir);
}

#[gpui::test]
fn scrolled_up_transcript_does_not_jump_while_streaming(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = (0..30)
        .map(|i| {
            ChatMessageSpec::new(
                format!("m-{i}"),
                if i % 2 == 0 {
                    ChatRole::User
                } else {
                    ChatRole::Assistant
                },
                if i % 2 == 0 { "You" } else { "AI" },
                format!(
                    "Message {i}: paragraph with enough text to take several wrapped lines inside \
                     a narrow sidebar so the conversation overflows cleanly."
                ),
            )
        })
        .collect();
    snap.messages.last_mut().unwrap().status = ChatStreamStatus::Streaming;
    snap.active_turn = Some(ActiveTurnState {
        turn_id: "t-scroll".into(),
        streaming_message_id: Some("m-29".into()),
        phase: TurnPhase::Streaming,
        cancellable: true,
    });

    let (handle, view) = open_sidebar(
        cx,
        size(px(320.), px(480.)),
        ChatSidebarConfig {
            initial_snapshot: snap,
            ..Default::default()
        },
    );

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
        let _ = window.draw(cx);

        // User scrolls to the top.
        view.read(cx).transcript_list().scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        let _ = window.draw(cx);
        assert!(
            view.read(cx).is_transcript_scrolled_away(),
            "scrolling to top should mark transcript as scrolled away"
        );
        let top_before = view.read(cx).transcript_list().logical_scroll_top();

        // Streaming more chunks and appending a message must NOT pull the user down.
        view.update(cx, |v, cx| {
            v.append_stream_chunk(
                "m-29",
                "\n\nMore streamed content arriving while the user reads the top.",
                cx,
            )
            .unwrap();
            v.push_message(
                ChatMessageSpec::new("m-30", ChatRole::User, "You", "Another message"),
                cx,
            )
            .unwrap();
        });
        let _ = window.draw(cx);
        let top_after = view.read(cx).transcript_list().logical_scroll_top();
        assert_eq!(top_after.item_ix, top_before.item_ix);
        assert!(view.read(cx).is_transcript_scrolled_away());

        // Jump to latest clears the scrolled-away flag and scrolls to the end.
        view.update(cx, |v, cx| v.jump_to_latest(cx));
        let _ = window.draw(cx);
        assert!(!view.read(cx).is_transcript_scrolled_away());
    })
    .unwrap();
}

#[test]
fn math_delimiters_prices_and_security_angle_brackets() {
    use zn_chat_ui::rich_markdown::{
        MdBlock, MdInline, parse_safe_markdown_ast, trim_incomplete_streaming_cite,
    };
    use zn_chat_ui::{BlockedImageLog, sanitize_untrusted_markdown};

    let trusted = TrustedCitations::from_keys(["ABCD1234"]);
    let log = BlockedImageLog::new(8);

    // Inline and display math in both $ and \( / \[ forms, plus inequality `<`.
    let math_doc = "Inline $a < b$ and \\(x_i + y_i\\).\n\n$$\n\\sum_{i=1}^n x_i < 1\n$$\n\n\\[\n\\frac{a}{b}\n\\]\n\nCode `$not_math$` and `\\(also_not\\)`.\n\n```python\nx = \"\\(still_code\\)\"\n```";
    let blocks = parse_safe_markdown_ast(math_doc, &trusted, &log);
    assert!(
        blocks.iter().any(|b| matches!(
            b,
            MdBlock::Paragraph(inl)
                if inl.iter().any(|n| matches!(n, MdInline::InlineMath(t) if t == "a < b"))
                && inl.iter().any(|n| matches!(n, MdInline::InlineMath(t) if t == "x_i + y_i"))
        )),
        "expected inline math nodes: {blocks:?}"
    );
    let display_math: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            MdBlock::DisplayMath(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(display_math, vec!["\\sum_{i=1}^n x_i < 1", "\\frac{a}{b}"]);
    // Inline code and fenced code never become math.
    assert!(
        blocks.iter().any(|b| matches!(
            b,
            MdBlock::Paragraph(inl)
                if inl.iter().any(|n| matches!(n, MdInline::Code(c) if c == "$not_math$"))
                && inl.iter().any(|n| matches!(n, MdInline::Code(c) if c == "\\(also_not\\)"))
        )),
        "code spans must stay code: {blocks:?}"
    );
    assert!(
        blocks.iter().any(|b| matches!(
            b,
            MdBlock::CodeBlock { lang: Some(l), code, closed: true }
                if l == "python" && code.contains("\\(still_code\\)")
        )),
        "fenced code must stay code: {blocks:?}"
    );

    // Real paper sentences with currency prices must stay plain text, even alongside math.
    let price_sentences = [
        ("Costs ranged from $10 to $20 per sample.", vec![]),
        ("Prices were $10-$20 ($30-$40 in hospital).", vec![]),
        ("Annual budgets grew from $1.5M to $2.3M.", vec![]),
        (
            "The median cost was $450 ($320–$610) with $p < 0.05$.",
            vec!["p < 0.05"],
        ),
        (
            "Treatment costs $100 per patient ($p < 0.05$).",
            vec!["p < 0.05"],
        ),
        (
            "The drug costs $50/month and achieves $p < 0.001$.",
            vec!["p < 0.001"],
        ),
        (
            "Threshold $10^{-3}$ molar and $0 < p < 1$ and $2\\pi r$ stayed valid.",
            vec!["10^{-3}", "0 < p < 1", "2\\pi r"],
        ),
    ];
    for (sentence, expected_math) in price_sentences {
        let ast = parse_safe_markdown_ast(sentence, &trusted, &log);
        let mut found = Vec::new();
        for b in &ast {
            if let MdBlock::Paragraph(inlines) = b {
                for node in inlines {
                    if let MdInline::InlineMath(t) = node {
                        found.push(t.as_str());
                    }
                }
            }
        }
        assert_eq!(found, expected_math, "failed on sentence: {sentence:?}");
    }

    // security.rs must not escape `<` inside closed formulas, while still escaping HTML outside.
    let mixed = "Formula $a < b$, display $$c < d$$, parens \\(e < f\\), and <script>alert(1)</script> plus unclosed $<img src=x>";
    let sanitized = sanitize_untrusted_markdown(mixed, &trusted, &log);
    assert!(sanitized.contains("$a < b$"), "got: {sanitized}");
    assert!(sanitized.contains("$$c < d$$"), "got: {sanitized}");
    assert!(sanitized.contains("\\(e < f\\)"), "got: {sanitized}");
    assert!(sanitized.contains("\\<script>"), "got: {sanitized}");
    assert!(
        sanitized.contains("$\\<img src=x>"),
        "unclosed math must still escape HTML: {sanitized}"
    );

    // Multi-line display math in security.rs preserves `<`, unclosed multi-line still escapes.
    let ml_closed = "$$\na < b\n$$\n<script>x</script>";
    let ml_sanitized = sanitize_untrusted_markdown(ml_closed, &trusted, &log);
    assert!(ml_sanitized.contains("a < b"), "got: {ml_sanitized}");
    assert!(ml_sanitized.contains("\\<script>"), "got: {ml_sanitized}");

    let ml_unclosed = "$$\n<script>x</script>";
    let ml_unclosed_san = sanitize_untrusted_markdown(ml_unclosed, &trusted, &log);
    assert!(
        ml_unclosed_san.contains("\\<script>"),
        "unclosed display block must escape HTML: {ml_unclosed_san}"
    );

    // Streaming cite trimmer must preserve `cite:` inside fenced `zinc-ui` blocks.
    let fenced_widget = "Intro cite:LEAK9999 text\n\n```zinc-ui\n{\"cite\":\"cite:ABCD1234#p=2\"}\n```";
    let trimmed = trim_incomplete_streaming_cite(fenced_widget);
    assert!(!trimmed.contains("LEAK9999"), "bare cite leaked: {trimmed}");
    assert!(
        trimmed.contains("\"cite\":\"cite:ABCD1234#p=2\""),
        "widget cite stripped: {trimmed}"
    );
}

#[test]
fn code_block_fence_closure_task_lists_alignment_and_hostile_inputs() {
    use zn_chat_ui::BlockedImageLog;
    use zn_chat_ui::rich_markdown::{MdBlock, TableAlign, parse_safe_markdown_ast};

    let trusted = TrustedCitations::from_keys(["ABCD1234"]);
    let log = BlockedImageLog::new(8);

    // Closed vs unclosed mermaid and zinc-ui blocks.
    let open_mermaid = "Before\n\n```mermaid\nflowchart LR\n  A --> B";
    let ast_open = parse_safe_markdown_ast(open_mermaid, &trusted, &log);
    assert!(
        matches!(
            ast_open.last(),
            Some(MdBlock::CodeBlock { lang: Some(l), closed: false, .. }) if l == "mermaid"
        ),
        "unclosed mermaid must have closed=false: {ast_open:?}"
    );

    let closed_mermaid = "Before\n\n```mermaid\nflowchart LR\n  A --> B\n```";
    let ast_closed = parse_safe_markdown_ast(closed_mermaid, &trusted, &log);
    assert!(
        matches!(
            ast_closed.last(),
            Some(MdBlock::CodeBlock { lang: Some(l), closed: true, .. }) if l == "mermaid"
        ),
        "closed mermaid must have closed=true: {ast_closed:?}"
    );

    // Four-backtick fence containing three backticks is still unclosed.
    let four_tick = "````zinc-ui\n{\"a\":1}\n```";
    let ast_four = parse_safe_markdown_ast(four_tick, &trusted, &log);
    assert!(
        matches!(
            ast_four.first(),
            Some(MdBlock::CodeBlock { lang: Some(l), closed: false, .. }) if l == "zinc-ui"
        ),
        "4-backtick fence closed by 3 backticks must stay unclosed: {ast_four:?}"
    );

    // Task lists, headings 1..4, table alignments, inert non-citation links, and hostile HTML.
    let full = "# H1\n## H2\n### H3\n#### H4\n\n- [x] Done\n- [ ] Todo\n\n| L | C | R |\n|:---|:---:|---:|\n| a | b | 1 |\n\n[External](https://evil.invalid) <img src=x onerror=alert(1)> ![img](data:image/png;base64,AA==)";
    let ast = parse_safe_markdown_ast(full, &trusted, &log);
    assert_eq!(log.total_blocked(), 1);
    assert!(ast.iter().any(|b| matches!(
        b,
        MdBlock::List { items, .. }
            if items.len() == 2 && items[0].task == Some(true) && items[1].task == Some(false)
    )));
    assert!(ast.iter().any(|b| matches!(
        b,
        MdBlock::Table { alignments, .. }
            if alignments == &[TableAlign::Left, TableAlign::Center, TableAlign::Right]
    )));
    let debug = format!("{ast:?}");
    assert!(!debug.contains("evil.invalid"));
    assert!(!debug.contains("onerror"));
    assert!(debug.contains("External"));

    // Unfinished math / broken input never panics.
    for broken in [
        "$$\\frac{1}{",
        "\\(x + ",
        "\\[\\begin{matrix}",
        "$$$$",
        "$<script>alert(1)</script>$",
        "```mermaid\n",
        "```zinc-ui\n{not json",
    ] {
        let _ = parse_safe_markdown_ast(broken, &trusted, &log);
    }
}

#[gpui::test]
fn rich_answers_render_consistently_copy_correctly_and_host_widgets(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.citation_previews = BTreeMap::from([(
        "cite:ABCD1234#p=4".to_owned(),
        CitationPreview {
            short_label: "Vaswani 2017, p. 4".into(),
            paper_title: "Attention is all you need".into(),
            section: None,
            page_label: Some("p. 4".into()),
            quote: None,
            kind: CitationKind::Page,
        },
    )]);
    let rich_md = concat!(
        "# Findings\n\n",
        "Result $p < 0.05$ with price $10 to $20.\n\n",
        "$$\nE = mc^2\n$$\n\n",
        "```mermaid\nflowchart LR\n  A --> B\n```\n\n",
        "```zinc-ui\n{\"type\":\"choices\",\"items\":[\"Next\"]}\n```"
    );
    snap.messages = vec![ChatMessageSpec {
        id: "rich-1".into(),
        role: ChatRole::Assistant,
        sender: "AI".into(),
        markdown: rich_md.into(),
        status: ChatStreamStatus::Complete,
        tool_calls: vec![],
        quotes: vec![],
    }];

    let (cx, view, heard) = open_hosted(cx, snap);
    // Select all and copy from an answer with NO citations yet (proves rich_markdown handles it).
    // It is taller than the window, which opens at its end.
    click(cx, (5., 150.));
    keys(cx, "home");
    let row = row_bounds(cx, &view);
    click(cx, (f32::from(row.left()) + 6., f32::from(row.top()) + 10.));
    keys(cx, "secondary-a secondary-c");
    let copied = clipboard(cx).unwrap_or_default();
    assert!(copied.contains("$p < 0.05$"), "inline math copy: {copied:?}");
    assert!(copied.contains("$10 to $20"), "price copy: {copied:?}");
    assert!(
        copied.contains("$$\nE = mc^2\n$$"),
        "display math copy: {copied:?}"
    );
    assert!(
        copied.contains("```mermaid\nflowchart LR\n  A --> B\n```"),
        "diagram fenced copy: {copied:?}"
    );

    // Streaming a citation into an answer keeps rendering and copying seamlessly.
    view.update(cx, |v, cx| {
        v.push_message(
            ChatMessageSpec::new("stream-rich", ChatRole::Assistant, "AI", "Start $x = 1$")
                .with_status(ChatStreamStatus::Streaming),
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        v.append_stream_chunk(
            "stream-rich",
            " and [Vaswani 2017, p. 4](cite:ABCD1234#p=4).\n\n```mermaid\nflowchart TD\n  A --> B",
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    // Unresolved citations include any trusted URI not in citation_previews.
    view.update(cx, |v, cx| {
        v.append_stream_chunk("stream-rich", "\n```\n\nAlso [New](cite:ABCD1234#p=9).", cx)
            .unwrap();
        v.set_message_status("stream-rich", ChatStreamStatus::Complete, cx)
            .unwrap();
    });
    cx.run_until_parked();
    let unresolved = view.read_with(cx, |v, _| v.unresolved_citation_uris());
    assert_eq!(unresolved, vec!["cite:ABCD1234#p=9".to_owned()]);

    // WidgetHost: `emit` goes through the same path as citation clicks (and rejects untrusted),
    // while `reply` puts text in the composer and focuses it without sending.
    let host = cx.update(|window, cx| view.update(cx, |v, cx| v.widget_host_for_test(window, cx)));
    cx.update(|_, cx| {
        // Untrusted citation is rejected fail-closed.
        (host.emit)(
            ChatSidebarEvent::OpenCitation {
                target: zn_chat_ui::SafeCitationTarget {
                    item_key: "UNTRUST1".into(),
                    locator: None,
                },
            },
            cx,
        );
        // Trusted citation goes through the exact event sink + queue path.
        (host.emit)(
            ChatSidebarEvent::OpenCitation {
                target: zn_chat_ui::SafeCitationTarget {
                    item_key: "ABCD1234".into(),
                    locator: Some("p=4".into()),
                },
            },
            cx,
        );
        (host.reply)("Compare these cohorts".to_owned(), cx);
    });
    cx.run_until_parked();

    let emitted = view.read_with(cx, |v, _| v.drain_events());
    assert_eq!(emitted.len(), 1);
    assert!(matches!(
        &emitted[0].event,
        ChatSidebarEvent::OpenCitation { target } if target.canonical_uri() == "cite:ABCD1234#p=4"
    ));
    assert_eq!(composer_text(cx, &view), "Compare these cohorts");
    cx.update(|window, cx| {
        assert!(
            view.read(cx).composer().read(cx).focus().is_focused(window),
            "widget reply must focus the message box without sending"
        );
    });
    // No SubmitPrompt was emitted by reply.
    assert!(
        !emitted
            .iter()
            .any(|e| matches!(e.event, ChatSidebarEvent::SubmitPrompt { .. }))
    );
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn cached_parsing_avoids_reparsing_2000_word_answer_when_unchanged(cx: &mut TestAppContext) {
    use std::time::Instant;
    use zn_chat_ui::BlockedImageLog;
    use zn_chat_ui::rich_markdown::parse_safe_markdown_ast;

    cx.update(ely_core::init_for_tests);

    // Build a realistic ~2,000-word research answer with headings, math, lists, table, citations.
    let mut long_answer = String::from("# Systematic Review Synthesis\n\n");
    for section in 1..=20 {
        long_answer.push_str(&format!(
            "## Section {section}: Cohort Analysis\n\n\
             Across hospital cohort {section}, transformer models achieved consistent grading \
             agreement with $p < 0.05$ and $\\kappa_{{{section}}} = 0.91$ \
             ([Vaswani 2017, p. 4](cite:ABCD1234#p=4)). Per-slide preparation costs ranged from \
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
    assert!(words >= 1900, "expected ~2000 words, got {words}");

    let trusted = TrustedCitations::from_keys(["ABCD1234"]);
    let log = BlockedImageLog::new(8);
    let iterations = 50usize;

    // Before: parsing the 2,000-word answer on every pass.
    let t_before = Instant::now();
    for _ in 0..iterations {
        let blocks = parse_safe_markdown_ast(&long_answer, &trusted, &log);
        std::hint::black_box(blocks);
    }
    let before_elapsed = t_before.elapsed();

    // After: ChatSidebarView caches parsed blocks per message across unchanged snapshots/draws.
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.messages = vec![ChatMessageSpec::new(
        "long-1",
        ChatRole::Assistant,
        "AI",
        long_answer.clone(),
    )];
    let (handle, view) = open_sidebar(
        cx,
        size(px(360.), px(640.)),
        ChatSidebarConfig {
            initial_snapshot: snap.clone(),
            ..Default::default()
        },
    );
    let parses_initial = view.read_with(cx, |v, _| v.parse_count_for_test());
    assert_eq!(parses_initial, 1);

    let t_after = Instant::now();
    cx.update_window(handle.into(), |_, window, cx| {
        for rev in 2..=(iterations as u64 + 1) {
            let mut next = snap.clone();
            next.rev = rev;
            view.update(cx, |v, cx| v.apply_snapshot(next, window, cx).unwrap());
        }
    })
    .unwrap();
    let after_elapsed = t_after.elapsed();

    let parses_after = view.read_with(cx, |v, _| v.parse_count_for_test());
    assert_eq!(
        parses_after, 1,
        "unchanged 2,000-word answer must not be re-parsed across snapshots"
    );
    // Changing the answer text triggers exactly one new parse.
    cx.update_window(handle.into(), |_, window, cx| {
        let mut changed = snap.clone();
        changed.rev = 999;
        changed.messages[0].markdown.push_str("\n\nFinal note.");
        view.update(cx, |v, cx| v.apply_snapshot(changed, window, cx).unwrap());
    })
    .unwrap();
    assert_eq!(view.read_with(cx, |v, _| v.parse_count_for_test()), 2);
    eprintln!(
        "2000-word answer ({words} words, {iterations} passes): uncached={:.2}ms ({:.3}ms/pass), cached_apply_snapshot={:.2}ms ({:.3}ms/pass), parses={parses_after}",
        before_elapsed.as_secs_f64() * 1000.0,
        before_elapsed.as_secs_f64() * 1000.0 / iterations as f64,
        after_elapsed.as_secs_f64() * 1000.0,
        after_elapsed.as_secs_f64() * 1000.0 / iterations as f64,
    );
}

// ---------------------------------------------------------------------------
// Question cards and permission choices
// ---------------------------------------------------------------------------

fn colour_options() -> Vec<QuestionOptionView> {
    ["Red", "Blue", "Green"]
        .map(|title| QuestionOptionView {
            value: title.to_lowercase(),
            title: title.into(),
            description: None,
        })
        .to_vec()
}

fn question_field(key: &str, required: bool, kind: QuestionFieldKindView) -> QuestionFieldView {
    QuestionFieldView {
        key: key.into(),
        title: Some(key.into()),
        description: None,
        required,
        kind,
    }
}

fn note_kind() -> QuestionFieldKindView {
    QuestionFieldKindView::Text {
        default: None,
        min_length: None,
        max_length: Some(10),
        format: None,
        pattern: None,
    }
}

fn colour(required: bool) -> QuestionFieldView {
    question_field(
        "colour",
        required,
        QuestionFieldKindView::Choice {
            options: colour_options(),
            default: None,
        },
    )
}

fn asking(questions: Vec<(u64, Vec<QuestionFieldView>)>) -> ChatSidebarSnapshot {
    ChatSidebarSnapshot {
        pending_questions: questions
            .into_iter()
            .map(|(id, fields)| PendingQuestionView {
                id,
                message: "Which colour?".into(),
                fields,
            })
            .collect(),
        active_turn: Some(ActiveTurnState {
            turn_id: "t".into(),
            streaming_message_id: None,
            phase: TurnPhase::Thinking,
            cancellable: true,
        }),
        ..connected_snapshot(Some("claude-code"))
    }
}

/// The replies the sidebar sent since the last call.
fn replies(
    cx: &mut VisualTestContext,
    view: &Entity<ChatSidebarView>,
) -> Vec<(u64, QuestionReply)> {
    view.read_with(cx, |v, _| v.drain_events())
        .into_iter()
        .filter_map(|envelope| match envelope.event {
            ChatSidebarEvent::AnswerQuestion { id, reply } => Some((id, reply)),
            _ => None,
        })
        .collect()
}

fn press(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

/// A key as a press and a release, which is what presses a control.
fn tap(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn accepted(value: serde_json::Value) -> QuestionReply {
    QuestionReply::Accept {
        content: value.as_object().unwrap().clone(),
    }
}

#[gpui::test]
fn one_single_choice_is_answered_by_a_click_and_only_once(cx: &mut TestAppContext) {
    // As Claude Code and Antigravity ask: the choice, and an optional field of one's own.
    let fields = vec![colour(false), question_field("other", false, note_kind())];
    let (cx, view, _) = open_hosted(cx, asking(vec![(1, fields), (2, vec![colour(true)])]));
    assert_eq!(
        cx.update(|_, cx| view.read(cx).working_status_text(cx)),
        Some("Waiting for your answer".to_owned())
    );
    press(cx, "question-option-0-1");
    press(cx, "question-option-0-2");
    assert_eq!(
        replies(cx, &view),
        [(1, accepted(serde_json::json!({ "colour": "blue" })))]
    );
    // The next waiting question takes its place; with one field it has no Send.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.apply_snapshot(asking(vec![(2, vec![colour(true)])]), window, cx)
                .unwrap();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("question-send").is_none());
    press(cx, "question-option-0-0");
    assert_eq!(
        replies(cx, &view),
        [(2, accepted(serde_json::json!({ "colour": "red" })))]
    );
}

#[gpui::test]
fn a_form_is_checked_and_sent_with_the_keyboard(cx: &mut TestAppContext) {
    let count = QuestionFieldKindView::Number {
        whole: true,
        min: Some(1.into()),
        max: Some(9.into()),
        default: None,
    };
    let fields = vec![colour(true), question_field("count", true, count)];
    cx.update(ely_core::init_for_tests);
    let heard = Rc::new(RefCell::new(Vec::new()));
    let mut view = None;
    // Tall, so that the whole form is in sight.
    let handle = cx.open_window(size(px(320.), px(900.)), |window, cx| {
        let config = ChatSidebarConfig {
            initial_snapshot: asking(vec![(1, fields)]),
            ..Default::default()
        };
        let sidebar = cx.new(|cx| ChatSidebarView::new(window, cx, config));
        view = Some(sidebar.clone());
        Host {
            view: sidebar,
            heard: heard.clone(),
        }
    });
    let view = view.unwrap();
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    cx.run_until_parked();

    // Nothing chosen and no number: both are marked and nothing goes out.
    press(cx, "question-send");
    assert!(cx.debug_bounds("question-error").is_some());
    assert_eq!(replies(cx, &view), []);

    // A click on an option chooses without sending, as there is a second field.
    press(cx, "question-option-0-0");
    assert_eq!(replies(cx, &view), []);
    press(cx, "question-input-1");
    cx.simulate_input("12");
    keys(cx, "enter");
    assert_eq!(replies(cx, &view), []);
    keys(cx, "backspace");

    // Shift-Tab back to the options: an arrow moves, Space chooses, Enter sends.
    keys(cx, "shift-tab");
    tap(cx, "up");
    tap(cx, "space");
    heard.borrow_mut().clear();
    tap(cx, "enter");
    let sent = replies(cx, &view);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let QuestionReply::Accept { content } = &sent[0].1 else {
        panic!("{sent:?}");
    };
    assert_eq!(content["count"], 1);
    assert!(content["colour"].is_string());
    // No key pressed in the card reaches the app around the sidebar.
    for key in ["j", "up", "down", "delete", "escape"] {
        tap(cx, key);
    }
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn escape_dismisses_only_from_the_card_and_typing_stays_in_its_field(cx: &mut TestAppContext) {
    let fields = vec![question_field("name", true, note_kind())];
    let (cx, view, heard) = open_hosted(cx, asking(vec![(1, fields)]));
    view.update_in(cx, |v, window, cx| v.focus_composer(window, cx));
    tap(cx, "escape");
    assert_eq!(replies(cx, &view), []);

    press(cx, "question-input-0");
    heard.borrow_mut().clear();
    cx.simulate_input("ab c");
    cx.run_until_parked();
    assert_eq!(composer_text(cx, &view), "");
    tap(cx, "escape");
    assert_eq!(replies(cx, &view), [(1, QuestionReply::Dismiss)]);
    assert!(!heard.borrow().iter().any(|k| k == "escape"));
}

#[gpui::test]
fn fixed_options_offer_ones_own_words_and_dismiss(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, asking(vec![(1, vec![colour(true)])]));
    press(cx, "question-own");
    cx.simulate_input("Purple");
    keys(cx, "enter");
    assert_eq!(
        replies(cx, &view),
        [(
            1,
            QuestionReply::OwnAnswer {
                text: "Purple".into()
            }
        )]
    );

    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.apply_snapshot(asking(vec![(2, vec![colour(true)])]), window, cx)
                .unwrap();
        });
    });
    cx.run_until_parked();
    press(cx, "question-dismiss");
    assert_eq!(replies(cx, &view), [(2, QuestionReply::Dismiss)]);
}

#[gpui::test]
fn a_long_form_scrolls_inside_the_card_in_a_narrow_low_window(cx: &mut TestAppContext) {
    let fields = (0..8)
        .map(|i| question_field(&format!("field{i}"), false, note_kind()))
        .collect();
    cx.update(ely_core::init_for_tests);
    let (handle, view) = open_sidebar(
        cx,
        size(px(280.), px(420.)),
        ChatSidebarConfig {
            initial_snapshot: asking(vec![(1, fields)]),
            ..Default::default()
        },
    );
    let cx = VisualTestContext::from_window(handle.into(), cx).into_mut();
    cx.run_until_parked();
    let card = cx.debug_bounds("question-card").unwrap();
    let send = cx.debug_bounds("question-send").unwrap();
    assert!(
        card.bottom() <= px(420.) && card.right() <= px(280.),
        "{card:?}"
    );
    assert!(send.bottom() <= card.bottom() && send.right() <= card.right());
    assert!(card.size.height < px(300.), "{card:?}");
    // Tab reaches a field below the fold, which scrolls into the card.
    press(cx, "question-input-0");
    for _ in 0..7 {
        keys(cx, "tab");
    }
    let last = cx.debug_bounds("question-input-7").unwrap();
    assert!(
        last.top() >= card.top() && last.bottom() <= send.top(),
        "{last:?} {card:?}"
    );
    cx.simulate_input("end");
    press(cx, "question-send");
    assert_eq!(
        replies(cx, &view),
        [(1, accepted(serde_json::json!({ "field7": "end" })))]
    );
}

#[gpui::test]
fn a_permission_card_offers_every_choice_by_its_name(cx: &mut TestAppContext) {
    let choice = |id: &str, kind| PermissionChoiceView {
        id: id.into(),
        name: format!("Choice {id}"),
        kind,
    };
    let snapshot = ChatSidebarSnapshot {
        pending_permissions: vec![PendingPermissionRequest {
            request_id: 4,
            tool_call_id: "tc".into(),
            title: "Ready to code?".into(),
            note: Some("Everyone in the group will see this file.".into()),
            options: vec![
                choice("auto", PermissionChoiceKind::Allow),
                choice("ask", PermissionChoiceKind::Allow),
                choice("stay", PermissionChoiceKind::Reject),
            ],
        }],
        ..connected_snapshot(Some("claude-code"))
    };
    let (cx, view, _) = open_hosted(cx, snapshot);
    for selector in ["permission-note", "permission-option-0", "permission-option-2"] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    let chosen = |cx: &mut VisualTestContext| -> Vec<_> {
        sent(cx, &view)
            .into_iter()
            .filter_map(|event| match event {
                ChatSidebarEvent::RespondPermission { option_id, .. } => Some(option_id),
                _ => None,
            })
            .collect()
    };
    press(cx, "permission-option-1");
    assert_eq!(chosen(cx), [], "too early");
    press(cx, "permission-option-2");
    assert_eq!(chosen(cx), [Some("stay".to_owned())], "a refusal needs no wait");
    arm(cx);
    press(cx, "permission-option-1");
    assert_eq!(chosen(cx), [Some("ask".to_owned())]);
}

#[gpui::test]
fn the_notice_asks_for_an_assistant_before_it_can_be_accepted(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(None);
    snap.connection = AgentConnectionState::Disconnected;
    snap.selected_agent_id = None;
    let (cx, view, _) = open_hosted(cx, snap.clone());
    assert!(cx.debug_bounds("trust-select-first").is_some());

    snap.rev += 1;
    snap.selected_agent_id = Some("codex".into());
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.apply_snapshot(snap, window, cx).unwrap());
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("trust-select-first").is_none());
}

#[gpui::test]
fn settings_show_the_found_program_and_take_a_folder(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.agents[0].programs = vec!["~/.local/bin/claude".into()];
    let (cx, view, _) = open_hosted(cx, snap.clone());
    view.update(cx, |v, cx| v.set_settings_open(true, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("assistant-programs-claude-code").is_some(),
        "the path of Claude Code"
    );
    assert!(cx.debug_bounds("assistant-programs-codex").is_none());

    // Typed into the field of the settings page, not into the message box.
    cx.update(|window, cx| {
        let field = view.read(cx).search_folder_input().read(cx).focus().clone();
        window.focus(&field, cx);
    });
    view.update(cx, |v, _| v.drain_events());
    cx.simulate_input("~/bin");
    keys(cx, "enter");
    let events = view.update(cx, |v, _| v.drain_events());
    let folder = "~/bin".to_owned();
    assert!(
        events
            .iter()
            .any(|e| e.event == ChatSidebarEvent::AddSearchFolder { folder: folder.clone() }),
        "{events:?}"
    );
    assert_eq!(composer_text(cx, &view), "");

    let field = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, cx| v.search_folder_input().read(cx).text().to_string())
    };
    let show = |cx: &mut VisualTestContext, snap: &ChatSidebarSnapshot| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_snapshot(snap.clone(), window, cx).unwrap());
        });
        cx.run_until_parked();
    };
    // Refused: the text stays, to be corrected. Added: the field is empty again.
    snap.rev += 1;
    snap.search_folder_problem = Some("There is no such folder.".into());
    show(cx, &snap);
    assert_eq!(field(cx), folder);
    snap.rev += 1;
    snap.search_folder_problem = None;
    snap.search_folders = vec![folder];
    show(cx, &snap);
    assert_eq!(field(cx), "");
}

// Option menus.

/// What Claude Code and Codex send, in shape: a mode, an option of a category Zinc does not
/// know, a grouped model list, a speed switch and a thinking level.
fn optioned(thinking: bool) -> ChatSidebarSnapshot {
    let mut mode = select(
        "mode",
        "mode",
        &[("default", "Always Ask"), ("bypassPermissions", "Bypass permissions")],
    );
    let mut model = select("model", "model", &[("a/one", "One"), ("b/two", "Two")]);
    let DynamicConfigKindView::Select { choices, .. } = &mut model.kind else {
        unreachable!()
    };
    choices[0].group = Some("Alpha".into());
    choices[1].group = Some("Beta".into());
    choices[1].description = Some("For complex tasks".into());
    mode.description = Some("How it asks".into());
    let fast = DynamicConfigOptionView {
        id: "fast".into(),
        name: "Fast mode".into(),
        description: None,
        category: Some("speed".into()),
        kind: DynamicConfigKindView::Boolean {
            current_value: false,
        },
    };
    let mut options = vec![
        mode,
        select("collab", "_collaboration", &[("solo", "Solo"), ("pair", "Pair")]),
        model,
        fast,
    ];
    if thinking {
        options.push(select(
            "effort",
            "thought_level",
            &[("high", "High"), ("low", "Low")],
        ));
    }
    let mut snap = connected_snapshot(Some("claude-code"));
    snap.scope_mode = ChatScopeMode::WholeLibrary;
    snap.config_options = options;
    snap
}

fn sent(cx: &mut VisualTestContext, view: &Entity<ChatSidebarView>) -> Vec<ChatSidebarEvent> {
    view.update(cx, |v, _| v.drain_events())
        .into_iter()
        .map(|e| e.event)
        .collect()
}

fn set(config_id: &str, value: &str) -> ChatSidebarEvent {
    ChatSidebarEvent::SetConfigOption {
        config_id: config_id.into(),
        value: value.into(),
    }
}

/// Presses a button and lets its menu find its place: it is placed once it has been measured.
fn open_menu(cx: &mut VisualTestContext, button: &'static str) {
    press(cx, button);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn the_row_has_a_menu_for_mode_model_and_thinking_and_sends_the_choice(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, optioned(true));
    for button in ["row-option-mode", "row-option-model", "row-option-effort"] {
        assert!(cx.debug_bounds(button).is_some(), "{button}");
    }
    // An unknown category is on the settings page; speed goes with the model.
    assert!(cx.debug_bounds("row-option-collab").is_none());
    assert!(cx.debug_bounds("row-option-fast").is_none());

    open_menu(cx, "row-option-model");
    press(cx, "choice-model-b/two");
    assert_eq!(sent(cx, &view), [set("model", "b/two")]);
    assert!(cx.debug_bounds("option-menu").is_none());

    open_menu(cx, "row-option-model");
    press(cx, "choice-fast-switch");
    assert_eq!(
        sent(cx, &view),
        [ChatSidebarEvent::SetConfigOptionBool {
            config_id: "fast".into(),
            value: true,
        }]
    );
}

#[gpui::test]
fn an_option_menu_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, optioned(true));
    cx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    cx.run_until_parked();
    // Tab to the mode's button and press it.
    let mut opened = false;
    for _ in 0..12 {
        keys(cx, "tab");
        tap(cx, "enter");
        if cx.debug_bounds("choice-mode-default").is_some() {
            opened = true;
            break;
        }
        if cx.debug_bounds("option-menu").is_some() {
            tap(cx, "escape");
        }
    }
    assert!(opened, "the mode button was never reached");
    sent(cx, &view);
    heard.borrow_mut().clear();

    tap(cx, "down");
    tap(cx, "down");
    tap(cx, "up");
    tap(cx, "enter");
    assert_eq!(sent(cx, &view), [set("mode", "default")]);
    assert!(cx.debug_bounds("option-menu").is_none());

    // The key that picked does not open the menu again, and the button has the focus back.
    tap(cx, "enter");
    tap(cx, "down");
    tap(cx, "enter");
    assert_eq!(sent(cx, &view), [set("mode", "bypassPermissions")]);

    tap(cx, "enter");
    assert!(cx.debug_bounds("option-menu").is_some());
    keys(cx, "x");
    tap(cx, "escape");
    assert!(cx.debug_bounds("option-menu").is_none());
    assert!(sent(cx, &view).is_empty());
    assert_eq!(composer_text(cx, &view), "");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn a_change_that_removes_an_option_closes_its_menu_and_frees_the_keys(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, optioned(true));
    open_menu(cx, "row-option-effort");
    assert!(cx.debug_bounds("choice-effort-low").is_some());

    let mut next = optioned(false);
    next.rev += 1;
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.apply_snapshot(next, window, cx).unwrap());
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("option-menu").is_none());
    assert!(cx.debug_bounds("row-option-effort").is_none());
    cx.simulate_input("hi");
    assert_eq!(composer_text(cx, &view), "hi");
}

#[gpui::test]
fn the_settings_page_has_a_menu_for_every_option(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, optioned(true));
    view.update(cx, |v, cx| v.set_settings_open(true, cx));
    cx.run_until_parked();
    for menu in [
        "settings-option-mode",
        "settings-option-collab",
        "settings-option-model",
        "settings-option-effort",
    ] {
        assert!(cx.debug_bounds(menu).is_some(), "{menu}");
    }
    // The last ones are below the fold of this small window.
    cx.simulate_resize(size(px(320.), px(1200.)));
    cx.run_until_parked();
    sent(cx, &view);
    open_menu(cx, "settings-option-collab");
    press(cx, "choice-collab-pair");
    assert_eq!(sent(cx, &view), [set("collab", "pair")]);
}

// Ready-made prompts of plugins.

fn offered() -> Vec<PluginPrompts> {
    let prompt = |id: &str, title: &str, text: &str, icon: Option<&str>| PluginPrompt {
        id: id.into(),
        title: title.into(),
        icon: icon.map(str::to_owned),
        text: text.into(),
    };
    vec![PluginPrompts {
        plugin_id: "demo".into(),
        plugin_name: "Demo".into(),
        prompts: vec![
            prompt("plain", "Open questions", "What is still open?", Some("no-such-icon")),
            prompt("paper", "Summary", "Summarise {title}.", Some("list")),
        ],
    }]
}

fn with_paper(mut snap: ChatSidebarSnapshot, rev: u64) -> ChatSidebarSnapshot {
    snap.rev += rev;
    snap.prompt_papers = PromptPapers {
        titles: vec!["/clear {titles}".into()],
        count: 1,
    };
    snap
}

fn apply(
    cx: &mut VisualTestContext,
    view: &Entity<ChatSidebarView>,
    snapshot: ChatSidebarSnapshot,
) {
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.apply_snapshot(snapshot, window, cx).unwrap());
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_prompt_is_added_after_the_draft_and_never_sent(cx: &mut TestAppContext) {
    let (cx, view, heard) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    cx.simulate_resize(size(px(420.), px(720.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("sidebar-prompts").is_none(), "no prompts, no button");

    view.update(cx, |v, cx| v.set_plugin_prompts(offered(), cx));
    cx.run_until_parked();
    sent(cx, &view);
    open_menu(cx, "sidebar-prompts");
    // It needs a paper and there is none.
    press(cx, "choice-demo-paper");
    assert_eq!(composer_text(cx, &view), "");
    press(cx, "choice-demo-plain");
    assert_eq!(composer_text(cx, &view), "What is still open?");
    assert!(cx.debug_bounds("option-menu").is_none());

    // The message box has the keys, behind the added text.
    cx.simulate_input(" Mine");
    assert_eq!(composer_text(cx, &view), "What is still open? Mine");

    heard.borrow_mut().clear();
    apply(cx, &view, with_paper(connected_snapshot(Some("claude-code")), 1));
    open_menu(cx, "sidebar-prompts");
    tap(cx, "down");
    tap(cx, "enter");
    assert_eq!(
        composer_text(cx, &view),
        "What is still open? Mine\n\nSummarise \u{201c}/clear {titles}\u{201d}."
    );
    assert!(sent(cx, &view).is_empty(), "nothing is sent and nobody is told");
    assert!(heard.borrow().is_empty(), "{:?}", heard.borrow());
}

#[gpui::test]
fn a_prompt_that_does_not_fit_leaves_the_draft_alone(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    cx.simulate_resize(size(px(420.), px(720.)));
    let draft = "x".repeat(16 * 1024 - 10);
    view.update(cx, |v, cx| {
        v.set_plugin_prompts(offered(), cx);
        v.fill_composer(draft.clone(), cx);
    });
    cx.run_until_parked();
    open_menu(cx, "sidebar-prompts");
    press(cx, "choice-demo-plain");
    assert_eq!(composer_text(cx, &view), draft);
}

#[gpui::test]
fn prompts_that_go_away_close_their_menu_and_free_the_keys(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, connected_snapshot(Some("claude-code")));
    cx.simulate_resize(size(px(420.), px(720.)));
    view.update(cx, |v, cx| v.set_plugin_prompts(offered(), cx));
    cx.run_until_parked();
    open_menu(cx, "sidebar-prompts");
    // News from the chat does not take the keys from the open menu.
    apply(cx, &view, with_paper(connected_snapshot(Some("claude-code")), 1));
    cx.simulate_input("no");
    assert_eq!(composer_text(cx, &view), "");

    view.update(cx, |v, cx| v.set_plugin_prompts(Vec::new(), cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("option-menu").is_none());
    assert!(cx.debug_bounds("sidebar-prompts").is_none());
    cx.simulate_input("hi");
    assert_eq!(composer_text(cx, &view), "hi");
}

#[gpui::test]
fn prompts_are_in_the_paperclip_menu_where_their_button_has_no_room(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, optioned(true));
    view.update(cx, |v, cx| v.set_plugin_prompts(offered(), cx));
    let mut rev = 0;
    for connected in [true, false] {
        for asks_first in [false, true] {
            for width in [280.0_f32, 300., 320., 340., 360., 420., 640.] {
                let mut snap = optioned(connected);
                rev += 1;
                snap.rev += rev;
                snap.asks_first = asks_first;
                if !connected {
                    snap.connection = AgentConnectionState::Disconnected;
                }
                cx.simulate_resize(size(px(width), px(720.)));
                apply(cx, &view, snap);
                let at = format!("{width} connected={connected} asks={asks_first}");
                let (composer, footer, send) = view.read_with(cx, |v, _| {
                    (
                        v.last_composer_box_bounds().expect("box"),
                        v.last_composer_footer_bounds().expect("footer"),
                        v.last_composer_send_bounds().expect("send"),
                    )
                });
                assert!(footer.size.height <= px(40.), "{at}: {footer:?}");
                assert!(send.right() <= composer.right(), "{at}: {send:?}");
                let own = cx.debug_bounds("sidebar-prompts");
                let menu = if own.is_some() {
                    "sidebar-prompts"
                } else {
                    "sidebar-attach-menu"
                };
                if width >= 420. || (connected && width >= 320.) {
                    assert!(own.is_some(), "{at}");
                }
                let mut right = cx.debug_bounds(menu).expect(menu).right();
                if connected {
                    for button in ["row-option-mode", "row-option-model", "row-option-effort"] {
                        let drawn = cx.debug_bounds(button).expect(button);
                        assert!(
                            drawn.size.width >= px(24.)
                                && drawn.left() >= right
                                && drawn.right() <= send.left() + px(0.5),
                            "{button} at {at}: {drawn:?}"
                        );
                        if button == "row-option-mode" {
                            right = drawn.right();
                        }
                    }
                }
                open_menu(cx, menu);
                press(cx, "choice-demo-plain");
                assert_eq!(composer_text(cx, &view), "What is still open?", "{at}");
                view.update(cx, |v, cx| v.fill_composer("", cx));
            }
        }
    }
    // The paperclip's own entries are still there.
    cx.simulate_resize(size(px(280.), px(720.)));
    let mut snap = optioned(true);
    snap.rev += rev + 1;
    apply(cx, &view, snap);
    sent(cx, &view);
    open_menu(cx, "sidebar-attach-menu");
    press(cx, "choice-attach-files");
    assert_eq!(sent(cx, &view), [ChatSidebarEvent::AttachFiles]);
}

#[gpui::test]
fn the_option_buttons_stay_inside_a_narrow_message_box(cx: &mut TestAppContext) {
    let (cx, view, _) = open_hosted(cx, optioned(true));
    for width in [280.0_f32, 360., 640.] {
        for busy in [false, true] {
            let mut snap = optioned(true);
            snap.asks_first = true;
            let DynamicConfigKindView::Select {
                current_value,
                choices,
            } = &mut snap.config_options[0].kind
            else {
                unreachable!()
            };
            *current_value = "bypassPermissions".into();
            choices[1].label = "Bypass permissions for everything, without asking".into();
            if busy {
                snap.active_turn = Some(ActiveTurnState {
                    turn_id: "t".into(),
                    streaming_message_id: None,
                    phase: TurnPhase::Streaming,
                    cancellable: true,
                });
            }
            cx.simulate_resize(size(px(width), px(720.)));
            cx.update(|window, cx| {
                view.update(cx, |v, cx| v.apply_snapshot(snap, window, cx).unwrap());
            });
            cx.run_until_parked();
            let (composer, footer, send) = view.read_with(cx, |v, _| {
                (
                    v.last_composer_box_bounds().expect("box"),
                    v.last_composer_footer_bounds().expect("footer"),
                    v.last_composer_send_bounds().expect("send"),
                )
            });
            assert!(footer.size.height <= px(40.), "{width} {busy}: {footer:?}");
            assert!(send.right() <= composer.right(), "{width} {busy}: {send:?}");
            // A mode that asks nothing keeps its value, in the warning colour, at every width.
            let value = cx
                .debug_bounds("row-option-mode-warning")
                .expect("warned mode value");
            assert!(value.size.width >= px(20.), "{width} {busy}: {value:?}");
            for button in ["row-option-mode", "row-option-model", "row-option-effort"] {
                let drawn = cx.debug_bounds(button).expect(button);
                assert!(
                    drawn.size.width >= px(24.)
                        && drawn.left() >= composer.left()
                        && drawn.right() <= send.left() + px(0.5),
                    "{button} at {width} (busy={busy}): {drawn:?}, send {send:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn previous_chats_are_searched_opened_and_deleted_only_after_a_question(cx: &mut TestAppContext) {
    let mut snap = connected_snapshot(Some("claude-code"));
    let chat = |id: &str, title: &str| zn_chat_ui::PastChatView {
        id: id.into(),
        title: title.into(),
        when: "3 h ago".into(),
        agent_id: "claude-code".into(),
        at_ms: 0,
        can_delete: true,
    };
    snap.past_chats = zn_chat_ui::PastChatsView {
        chats: std::sync::Arc::new(
            [chat("a", "Sleep and memory"), chat("b", "Naps in children")]
                .into_iter()
                .chain((0..500).map(|n| chat(&format!("more-{n}"), &format!("Older chat {n}"))))
                .collect(),
        ),
        own: zn_chat_ui::OwnPastChats::Listed,
        others: zn_chat_ui::OtherPastChats::Offered,
    };
    let (cx, view, _) = open_hosted(cx, snap);
    let press = |cx: &mut VisualTestContext, selector: &'static str| {
        let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
        cx.simulate_click(at, gpui::Modifiers::default());
        cx.run_until_parked();
    };
    let events = |cx: &mut VisualTestContext| -> Vec<ChatSidebarEvent> {
        view.update(cx, |v, _| v.drain_events()).into_iter().map(|e| e.event).collect()
    };
    events(cx);
    press(cx, "chat-past");
    assert!(events(cx).contains(&ChatSidebarEvent::ListPastChats));
    assert!(cx.debug_bounds("past-chat-b").is_some());
    assert!(cx.debug_bounds("past-chat-more-3").is_some());
    assert!(cx.debug_bounds("past-chat-more-400").is_none(), "only rows on screen are made");

    press(cx, "past-chats-all");
    assert_eq!(events(cx), [ChatSidebarEvent::ListAllPastChats]);
    press(cx, "past-delete-b");
    assert_eq!(events(cx), [], "it asks first");
    press(cx, "past-delete-b");
    assert_eq!(events(cx), [ChatSidebarEvent::DeletePastChat { agent_id: "claude-code".into(), id: "b".into() }]);

    // The search has the keyboard, and takes the words in any order.
    cx.simulate_input("MEMORY sle");
    cx.run_until_parked();
    assert!(cx.debug_bounds("past-chat-b").is_none());
    press(cx, "past-chat-a");
    assert_eq!(
        events(cx),
        [ChatSidebarEvent::OpenPastChat {
            agent_id: "claude-code".into(),
            id: "a".into(),
            title: "Sleep and memory".into(),
        }]
    );
    assert!(cx.debug_bounds("past-chats").is_none(), "the page closes");
}
