//! Research Chat: optional Zinc WASM plugin for source-scoped research workflows.
//!
//! Capabilities:
//! - Declares only `library.read` (no `library.write`, no `net`, no `fs`, no `shell`, no `secrets`).
//! - Uses the host-mediated `zinc:plugin/research@0.1.0` bridge, which is deny-by-default and
//!   never grants arbitrary plugins agent-launch authority or raw secrets.
//! - Supports comparing selected sources, synthesizing findings, and asking questions.
//! - Saves output strictly via `research::stage_note_proposal` (`status = pending-approval`),
//!   never via direct `library.apply` writes.

pub mod workflow;

use std::cell::RefCell;
use std::collections::HashMap;

use zinc_plugin::host::extend::{self, MenuTarget};
use zinc_plugin::host::library;
use zinc_plugin::host::prefs;
use zinc_plugin::host::research::{
    self, NoteProposal, ProposalStatus, ResearchCapabilities, WorkflowKind, WorkflowResult,
};
use zinc_plugin::host::types::{ItemKey, LibraryId};
use zinc_plugin::json::string_field;
use zinc_plugin::menu::ConditionExt;
use zinc_plugin::prelude::*;

use crate::workflow::{
    build_note_proposal_draft, build_workflow_request, filter_scoped_citations,
    format_citation_tag, parse_workflow_kind, proposal_status_label, workflow_kind_id,
    workflow_kind_label, SourceSummary,
};

const SECTION_ID: &str = "research-chat-section";
const ITEM_MENU_ID: &str = "research-chat-item-menu";
const ITEM_MENU_COMPARE: &str = "compare-selected";
const TOOLS_MENU_ID: &str = "research-chat-tools-menu";
const TOOLS_MENU_OPEN: &str = "open-research-chat";
const PREFS_PANE_ID: &str = "research-chat-prefs";

const PREF_WORKFLOW: &str = "defaultWorkflow";
const PREF_CRITERIA: &str = "defaultCriteria";
const PREF_AGENT: &str = "preferredAgent";

const HANDLER_WORKFLOW_CHANGE: &str = "workflow.change";
const HANDLER_PROMPT_INPUT: &str = "prompt.input";
const HANDLER_CRITERIA_INPUT: &str = "criteria.input";
const HANDLER_AGENT_CHANGE: &str = "agent.change";
const HANDLER_RUN: &str = "workflow.run";
const HANDLER_PROPOSE_NOTE: &str = "note.propose";
const HANDLER_REFRESH_CAPS: &str = "caps.refresh";

const DEFAULT_CRITERIA: &str = "Method, Sample, Key findings, Limitations";

#[derive(Clone)]
struct ViewState {
    library_id: LibraryId,
    sources: Vec<SourceSummary>,
    workflow: WorkflowKind,
    prompt: String,
    criteria: String,
    preferred_agent: String,
    last_result: Option<WorkflowResult>,
    last_sources: Vec<String>,
    staged_proposal: Option<NoteProposal>,
    last_error: Option<String>,
    capabilities: Option<ResearchCapabilities>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            library_id: 1,
            sources: Vec::new(),
            workflow: read_pref_text(PREF_WORKFLOW)
                .map(|s| parse_workflow_kind(&s))
                .unwrap_or(WorkflowKind::CompareSources),
            prompt: "Compare the methodology, evidence quality, and limitations across these sources."
                .to_owned(),
            criteria: read_pref_text(PREF_CRITERIA).unwrap_or_else(|| DEFAULT_CRITERIA.to_owned()),
            preferred_agent: read_pref_text(PREF_AGENT).unwrap_or_default(),
            last_result: None,
            last_sources: Vec::new(),
            staged_proposal: None,
            last_error: None,
            capabilities: None,
        }
    }
}

thread_local! {
    static VIEWS: RefCell<HashMap<InstanceId, ViewState>> = RefCell::new(HashMap::new());
}

fn read_pref_text(key: &str) -> Option<String> {
    match prefs::get(key) {
        Some(PrefValue::Text(s)) => Some(s),
        _ => None,
    }
}

fn load_source_summaries(keys: &[ItemKey]) -> Vec<SourceSummary> {
    if keys.is_empty() {
        return Vec::new();
    }
    match library::get_summaries(keys, &[], library::ItemInclude::empty(), false) {
        Ok(list) => keys
            .iter()
            .zip(list)
            .filter_map(|(k, maybe)| {
                let s = maybe?;
                Some(SourceSummary {
                    key: k.clone(),
                    title: if s.title.trim().is_empty() {
                        k.clone()
                    } else {
                        s.title
                    },
                    year: s.year,
                    creators: s.creators_summary,
                })
            })
            .collect(),
        Err(_) => keys
            .iter()
            .map(|k| SourceSummary {
                key: k.clone(),
                title: k.clone(),
                year: None,
                creators: String::new(),
            })
            .collect(),
    }
}

fn refresh_selection(state: &mut ViewState, fallback_item: Option<&str>) {
    if let Ok(ctx) = extend::get_context(None) {
        if let Some(lib) = ctx.library {
            state.library_id = lib;
        }
        if !ctx.items.is_empty() {
            state.sources = load_source_summaries(&ctx.items);
            return;
        }
    }
    if let Some(key) = fallback_item.filter(|k| !k.trim().is_empty()) {
        state.sources = load_source_summaries(&[key.to_owned()]);
    }
}

fn refresh_caps(state: &mut ViewState) {
    match research::capabilities() {
        Ok(caps) => {
            state.capabilities = Some(caps);
        }
        Err(e) => {
            state.capabilities = None;
            state.last_error = Some(err::message(&e));
        }
    }
}

fn event_text(payload: &EventPayload) -> Option<String> {
    match payload {
        EventPayload::Value(ui::Value::Text(s)) => Some(s.clone()),
        EventPayload::Form(fields) => fields.iter().find_map(|f| match &f.value {
            ui::Value::Text(s) => Some(s.clone()),
            _ => None,
        }),
        _ => None,
    }
}

fn render_status_banner(state: &ViewState) -> El {
    match &state.capabilities {
        Some(caps) if caps.available && caps.authorized => {
            let agents = if caps.agent_labels.is_empty() {
                "Host chooses installed ACP agent".to_owned()
            } else {
                format!("Eligible agents: {}", caps.agent_labels.join(", "))
            };
            ui::row()
                .gap(2)
                .child(ui::badge("Ready", Tone::Success))
                .child(ui::caption(agents))
        }
        Some(caps) if !caps.available => ui::callout(
            Tone::Info,
            "Research workflow bridge is not enabled in this Zinc build yet. Connect an ACP research controller to run comparisons.",
        ),
        Some(_) => ui::callout(
            Tone::Warning,
            "This plugin is not authorized to invoke research workflows. An app controller must grant research workflow access explicitly.",
        ),
        None => ui::callout(
            Tone::Warning,
            "Research workflow status is unavailable.",
        ),
    }
}

fn render_results_section(state: &ViewState) -> El {
    let Some(result) = &state.last_result else {
        return ui::caption("Run a workflow to see structured comparisons and citations.");
    };
    let mut col = ui::column().gap(2);

    let header_label = match &result.agent_label {
        Some(agent) => format!("Result via {agent}"),
        None => "Research result".to_owned(),
    };
    col = col.child(ui::heading(header_label));

    if !result.summary_markdown.trim().is_empty() {
        col = col.child(ui::text(result.summary_markdown.trim()).key("summary"));
    }

    if !result.comparison.is_empty() {
        col = col.child(ui::separator());
        for (row_idx, row) in result.comparison.iter().enumerate() {
            let mut card = ui::column().gap(1).child(ui::label(&row.criterion));
            for cell in &row.cells {
                if !state.last_sources.iter().any(|k| k == &cell.item_key) {
                    continue;
                }
                let src_title = state
                    .sources
                    .iter()
                    .find(|s| s.key == cell.item_key)
                    .map(SourceSummary::display_label)
                    .unwrap_or_else(|| cell.item_key.clone());
                let cites: Vec<String> =
                    filter_scoped_citations(&cell.citations, &state.last_sources)
                        .into_iter()
                        .map(format_citation_tag)
                        .collect();
                let line = if cites.is_empty() {
                    format!("{src_title}: {}", cell.value.trim())
                } else {
                    format!("{src_title}: {} [{}]", cell.value.trim(), cites.join(", "))
                };
                card = card.child(ui::text(line));
            }
            if let Some(syn) = row.synthesis.as_deref().filter(|s| !s.trim().is_empty()) {
                card = card.child(ui::caption(format!("Synthesis: {syn}")));
            }
            col = col.child(ui::card().key(&format!("cmp-{row_idx}")).child(card));
        }
    }

    let scoped_cites = filter_scoped_citations(&result.citations, &state.last_sources);
    if !scoped_cites.is_empty() {
        let joined = scoped_cites
            .into_iter()
            .map(format_citation_tag)
            .collect::<Vec<_>>()
            .join("  ");
        col = col.child(ui::caption(format!("Citations: {joined}")));
    }

    let propose_disabled = state.last_sources.is_empty();
    col = col.child(
        ui::row()
            .gap(2)
            .child(
                ui::button("Save as note (proposal)")
                    .key("propose-note-btn")
                    .icon("file-plus")
                    .disabled(propose_disabled)
                    .on(EventKind::Press, HANDLER_PROPOSE_NOTE),
            )
            .child(ui::caption("Creates a review proposal; never writes directly.")),
    );

    if let Some(prop) = &state.staged_proposal {
        let tone = match prop.status {
            ProposalStatus::PendingApproval => Tone::Info,
            ProposalStatus::Approved | ProposalStatus::Committed => Tone::Success,
            ProposalStatus::Rejected | ProposalStatus::Stale => Tone::Warning,
            ProposalStatus::Draft => Tone::Neutral,
        };
        let mut detail = format!(
            "{} on {} — {}",
            prop.title,
            prop.target_item,
            proposal_status_label(prop.status)
        );
        if let Some(id) = &prop.proposal_id {
            detail.push_str(&format!(" ({id})"));
        }
        col = col.child(
            ui::row()
                .gap(2)
                .child(ui::badge(proposal_status_label(prop.status), tone))
                .child(ui::caption(detail)),
        );
    }

    col
}

fn render_view(state: &ViewState) -> RenderResult {
    let source_summary = if state.sources.is_empty() {
        "No sources selected. Select one or more library items.".to_owned()
    } else if state.sources.len() == 1 {
        format!("1 selected source: {}", state.sources[0].display_label())
    } else {
        let names = state
            .sources
            .iter()
            .map(SourceSummary::display_label)
            .collect::<Vec<_>>()
            .join("; ");
        format!("{} selected sources: {names}", state.sources.len())
    };

    let can_run = state
        .capabilities
        .as_ref()
        .is_some_and(|c| c.available && c.authorized)
        && !state.sources.is_empty();

    let workflow_options = [
        ("compare-sources", "Compare sources"),
        ("synthesize-sources", "Synthesize"),
        ("ask-sources", "Ask selected sources"),
    ];
    let agent_options = [
        ("", "Auto (host default)"),
        ("claude-code", "Claude Code"),
        ("codex", "Codex"),
        ("antigravity", "Antigravity"),
    ];

    let mut root = ui::column()
        .gap(2)
        .padding(2)
        .child(render_status_banner(state))
        .child(ui::caption(source_summary).key("selected-sources"))
        .child(
            ui::select(&workflow_options, Some(workflow_kind_id(state.workflow)))
                .key("workflow-select")
                .on(EventKind::Change, HANDLER_WORKFLOW_CHANGE),
        )
        .child(
            ui::text_input(&state.prompt)
                .key("prompt-input")
                .placeholder("Ask a question or describe what to compare...")
                .multiline(2)
                .on(EventKind::Input, HANDLER_PROMPT_INPUT),
        );

    if state.workflow == WorkflowKind::CompareSources {
        root = root.child(
            ui::text_input(&state.criteria)
                .key("criteria-input")
                .placeholder("Comparison criteria (comma-separated)")
                .on(EventKind::Input, HANDLER_CRITERIA_INPUT),
        );
    }

    root = root
        .child(
            ui::select(&agent_options, Some(state.preferred_agent.as_str()))
                .key("agent-select")
                .on(EventKind::Change, HANDLER_AGENT_CHANGE),
        )
        .child(
            ui::row()
                .gap(2)
                .child(
                    ui::button(format!("Run {}", workflow_kind_label(state.workflow)))
                        .key("run-workflow-btn")
                        .look(ui::ButtonLook::Primary)
                        .disabled(!can_run)
                        .on(EventKind::Press, HANDLER_RUN),
                )
                .child(
                    ui::button("Check status")
                        .key("refresh-caps-btn")
                        .on(EventKind::Press, HANDLER_REFRESH_CAPS),
                ),
        );

    if let Some(err_msg) = &state.last_error {
        root = root.child(ui::callout(Tone::Error, err_msg.as_str()).key("error-callout"));
    }

    root = root.child(ui::separator()).child(render_results_section(state));
    ui::render(root)
}

fn handle_run_workflow(state: &mut ViewState) {
    state.last_error = None;
    state.staged_proposal = None;
    let source_keys: Vec<ItemKey> = state.sources.iter().map(|s| s.key.clone()).collect();
    let request = match build_workflow_request(
        state.workflow,
        state.library_id,
        &source_keys,
        &state.prompt,
        &state.criteria,
        false,
        None,
        &state.preferred_agent,
    ) {
        Ok(req) => req,
        Err(msg) => {
            state.last_error = Some(msg);
            return;
        }
    };

    match research::run_workflow(&request) {
        Ok(result) => {
            state.last_sources = request.sources;
            state.staged_proposal = result
                .note_proposal
                .as_ref()
                .filter(|p| p.status == ProposalStatus::PendingApproval)
                .cloned();
            state.last_result = Some(result);
        }
        Err(e) => {
            state.last_error = Some(err::message(&e));
        }
    }
}

fn handle_stage_note_proposal(state: &mut ViewState) {
    state.last_error = None;
    let Some(result) = &state.last_result else {
        state.last_error = Some("Run a research workflow before proposing a note.".to_owned());
        return;
    };
    let Some(target) = state.last_sources.first().cloned() else {
        state.last_error = Some("No target source available for the note proposal.".to_owned());
        return;
    };

    let draft = match build_note_proposal_draft(
        state.workflow,
        result,
        &state.last_sources,
        &state.sources,
        &target,
    ) {
        Ok(d) => d,
        Err(msg) => {
            state.last_error = Some(msg);
            return;
        }
    };

    match research::stage_note_proposal(state.library_id, &draft) {
        Ok(staged) => {
            state.staged_proposal = Some(staged);
        }
        Err(e) => {
            state.last_error = Some(err::message(&e));
        }
    }
}

struct ResearchChat;

impl Plugin for ResearchChat {
    fn startup(_data: PluginData, _why: Reason) -> Result<(), Error> {
        reg::register_section(&reg::section(SECTION_ID, "Research Chat", "sparkles"))?;

        let item_entries = vec![menu::MenuEntryBuilder::item(
            ITEM_MENU_COMPARE,
            "Compare selected sources...",
        )
        .icon("sparkles")
        .visible_when(menu::when().with_min_items(1))
        .build()];
        reg::register_menu(&menu::registration(
            ITEM_MENU_ID,
            MenuTarget::LibraryItem,
            item_entries,
        ))?;

        let tools_entries = vec![menu::MenuEntryBuilder::item(
            TOOLS_MENU_OPEN,
            "Open Research Chat",
        )
        .icon("sparkles")
        .build()];
        reg::register_menu(&menu::registration(
            TOOLS_MENU_ID,
            MenuTarget::MenubarTools,
            tools_entries,
        ))?;

        reg::register_pref_pane(&reg::pref_pane(
            PREFS_PANE_ID,
            "Research Chat",
            vec![
                reg::setting(
                    "default-workflow",
                    "Default workflow",
                    extend::SettingControl::Choice(extend::ChoiceSetting {
                        pref: PREF_WORKFLOW.to_owned(),
                        options: vec![
                            extend::ChoiceOption {
                                value: "compare-sources".to_owned(),
                                label: plain("Compare sources"),
                            },
                            extend::ChoiceOption {
                                value: "synthesize-sources".to_owned(),
                                label: plain("Synthesize"),
                            },
                            extend::ChoiceOption {
                                value: "ask-sources".to_owned(),
                                label: plain("Ask selected sources"),
                            },
                        ],
                    }),
                ),
                reg::setting(
                    "default-criteria",
                    "Default comparison criteria",
                    extend::SettingControl::Text(extend::TextSetting {
                        pref: PREF_CRITERIA.to_owned(),
                        placeholder: Some(plain(DEFAULT_CRITERIA)),
                        secret: false,
                        multiline: false,
                    }),
                ),
                reg::setting(
                    "preferred-agent",
                    "Preferred ACP agent",
                    extend::SettingControl::Choice(extend::ChoiceSetting {
                        pref: PREF_AGENT.to_owned(),
                        options: vec![
                            extend::ChoiceOption {
                                value: String::new(),
                                label: plain("Auto (host default)"),
                            },
                            extend::ChoiceOption {
                                value: "claude-code".to_owned(),
                                label: plain("Claude Code"),
                            },
                            extend::ChoiceOption {
                                value: "codex".to_owned(),
                                label: plain("Codex"),
                            },
                            extend::ChoiceOption {
                                value: "antigravity".to_owned(),
                                label: plain("Antigravity"),
                            },
                        ],
                    }),
                ),
            ],
        ))?;

        prefs::observe(prefs::PrefScope::PluginOwn, PREF_WORKFLOW, false)?;
        prefs::observe(prefs::PrefScope::PluginOwn, PREF_CRITERIA, false)?;
        prefs::observe(prefs::PrefScope::PluginOwn, PREF_AGENT, false)?;
        log::info("research-chat started (proposal-only, deny-by-default host bridge)");
        Ok(())
    }

    fn on_menu_command(
        menu_id: String,
        entry_id: String,
        _checked: Option<bool>,
        ctx: extend::Context,
    ) -> Result<(), Error> {
        if (menu_id == ITEM_MENU_ID && entry_id == ITEM_MENU_COMPARE)
            || (menu_id == TOOLS_MENU_ID && entry_id == TOOLS_MENU_OPEN)
        {
            let _ = extend::set_panel_visible(extend::Panel::ItemPane, true);
            if !ctx.items.is_empty() {
                let summaries = load_source_summaries(&ctx.items);
                VIEWS.with(|v| {
                    for state in v.borrow_mut().values_mut() {
                        if let Some(lib) = ctx.library {
                            state.library_id = lib;
                        }
                        state.sources = summaries.clone();
                        state.workflow = WorkflowKind::CompareSources;
                        refresh_caps(state);
                    }
                });
            }
        }
        Ok(())
    }

    fn on_pref_changed(
        _subscription: u32,
        _scope: PrefScope,
        name: String,
        value: Option<PrefValue>,
    ) {
        let Some(PrefValue::Text(text)) = value else {
            return;
        };
        VIEWS.with(|v| {
            for state in v.borrow_mut().values_mut() {
                match name.as_str() {
                    PREF_WORKFLOW => state.workflow = parse_workflow_kind(&text),
                    PREF_CRITERIA => state.criteria = text.clone(),
                    PREF_AGENT => state.preferred_agent = text.clone(),
                    _ => {}
                }
            }
        });
    }

    fn mount(instance: InstanceId, ctx: ViewContext) -> RenderResult {
        if ctx.view != SECTION_ID {
            return ui::unchanged();
        }
        let mut state = ViewState::default();
        let fallback = string_field(&ctx.params, "itemKey");
        refresh_selection(&mut state, fallback.as_deref());
        refresh_caps(&mut state);
        let rendered = render_view(&state);
        VIEWS.with(|v| v.borrow_mut().insert(instance, state));
        rendered
    }

    fn update_context(instance: InstanceId, ctx: ViewContext) -> RenderResult {
        if ctx.view != SECTION_ID {
            return ui::unchanged();
        }
        let fallback = string_field(&ctx.params, "itemKey");
        VIEWS.with(|v| {
            let mut map = v.borrow_mut();
            let state = map.entry(instance).or_default();
            refresh_selection(state, fallback.as_deref());
            refresh_caps(state);
            render_view(state)
        })
    }

    fn unmount(instance: InstanceId) {
        VIEWS.with(|v| v.borrow_mut().remove(&instance));
    }

    fn on_ui_event(instance: InstanceId, event: UiEvent) -> RenderResult {
        VIEWS.with(|v| {
            let mut map = v.borrow_mut();
            let Some(state) = map.get_mut(&instance) else {
                return ui::unchanged();
            };
            match event.handler.as_str() {
                HANDLER_WORKFLOW_CHANGE => {
                    if let Some(val) = event_text(&event.payload) {
                        state.workflow = parse_workflow_kind(&val);
                    }
                }
                HANDLER_PROMPT_INPUT => {
                    if let Some(val) = event_text(&event.payload) {
                        state.prompt = val;
                    }
                }
                HANDLER_CRITERIA_INPUT => {
                    if let Some(val) = event_text(&event.payload) {
                        state.criteria = val;
                    }
                }
                HANDLER_AGENT_CHANGE => {
                    if let Some(val) = event_text(&event.payload) {
                        state.preferred_agent = val;
                    }
                }
                HANDLER_REFRESH_CAPS => {
                    state.last_error = None;
                    refresh_caps(state);
                }
                HANDLER_RUN => handle_run_workflow(state),
                HANDLER_PROPOSE_NOTE => handle_stage_note_proposal(state),
                _ => return ui::unchanged(),
            }
            render_view(state)
        })
    }
}

zinc_plugin::export_plugin!(ResearchChat);

#[cfg(test)]
mod tests {
    use super::workflow::*;
    use zinc_plugin::host::research::{
        CitationRef, ComparisonCell, ComparisonRow, NoteProposal, ProposalStatus, WorkflowKind,
        WorkflowResult,
    };

    fn disposable_sources() -> Vec<SourceSummary> {
        vec![
            SourceSummary {
                key: "SRC00001".to_owned(),
                title: "Randomized Trial A".to_owned(),
                year: Some(2024),
                creators: "Smith".to_owned(),
            },
            SourceSummary {
                key: "SRC00002".to_owned(),
                title: "Cohort Study B".to_owned(),
                year: Some(2025),
                creators: "Patel".to_owned(),
            },
        ]
    }

    #[test]
    fn compare_requires_two_sources_and_normalizes_criteria_and_agent() {
        let single = vec!["SRC00001".to_owned()];
        let err = build_workflow_request(
            WorkflowKind::CompareSources,
            1,
            &single,
            "Compare methods",
            "Method, Sample, method",
            false,
            None,
            "Claude-Code",
        )
        .expect_err("compare needs >= 2 sources");
        assert!(err.contains("at least two"));

        let both = vec!["SRC00001".to_owned(), "SRC00002".to_owned()];
        let req = build_workflow_request(
            WorkflowKind::CompareSources,
            1,
            &both,
            "Compare methods",
            "Method, Sample, method, , Limitations",
            true,
            Some("SRC00002"),
            "Codex",
        )
        .expect("valid compare request");
        assert_eq!(req.criteria, vec!["Method", "Sample", "Limitations"]);
        assert_eq!(req.preferred_agent.as_deref(), Some("codex"));
        assert_eq!(req.target_item.as_deref(), Some("SRC00002"));
    }

    #[test]
    fn rejects_command_like_agent_hint_and_out_of_scope_target() {
        let both = vec!["SRC00001".to_owned(), "SRC00002".to_owned()];
        let err = build_workflow_request(
            WorkflowKind::AskSources,
            1,
            &both,
            "Question",
            "",
            false,
            None,
            "C:\\agents\\claude.exe --dangerously-skip-permissions",
        )
        .expect_err("must reject executable path/flag");
        assert!(err.contains("short identifier"));

        let err = build_workflow_request(
            WorkflowKind::SynthesizeSources,
            1,
            &both,
            "Summarize",
            "",
            true,
            Some("OUTSIDE9"),
            "antigravity",
        )
        .expect_err("must reject out-of-scope target item");
        assert!(err.contains("selected sources"));
    }

    #[test]
    fn formats_comparison_markdown_and_filters_out_of_scope_citations() {
        let sources = disposable_sources();
        let allowed = vec!["SRC00001".to_owned(), "SRC00002".to_owned()];
        let result = WorkflowResult {
            request_id: "req_1".to_owned(),
            agent_label: Some("Claude Code".to_owned()),
            summary_markdown: "Both studies investigate intervention effectiveness.".to_owned(),
            comparison: vec![ComparisonRow {
                criterion: "Method".to_owned(),
                cells: vec![
                    ComparisonCell {
                        item_key: "SRC00001".to_owned(),
                        value: "Double-blind RCT".to_owned(),
                        citations: vec![CitationRef {
                            item_key: "SRC00001".to_owned(),
                            locator: Some("p=3".to_owned()),
                            excerpt: Some("randomly assigned".to_owned()),
                        }],
                    },
                    ComparisonCell {
                        item_key: "LEAKED99".to_owned(),
                        value: "Should never appear".to_owned(),
                        citations: Vec::new(),
                    },
                ],
                synthesis: Some("RCT offers stronger causal identification.".to_owned()),
            }],
            citations: vec![
                CitationRef {
                    item_key: "SRC00002".to_owned(),
                    locator: Some("p=7".to_owned()),
                    excerpt: Some("adjusted hazard ratio".to_owned()),
                },
                CitationRef {
                    item_key: "LEAKED99".to_owned(),
                    locator: None,
                    excerpt: Some("out of scope".to_owned()),
                },
            ],
            note_proposal: None,
        };

        let md = format_result_markdown(WorkflowKind::CompareSources, &result, &allowed, &sources);
        assert!(md.contains("Double-blind RCT"));
        assert!(md.contains("cite:SRC00001#p=3"));
        assert!(md.contains("cite:SRC00002#p=7"));
        assert!(!md.contains("LEAKED99"));
        assert!(!md.contains("Should never appear"));
    }

    #[test]
    fn builds_draft_note_proposal_never_committed() {
        let sources = disposable_sources();
        let allowed = vec!["SRC00001".to_owned(), "SRC00002".to_owned()];
        let result = WorkflowResult {
            request_id: "req_2".to_owned(),
            agent_label: Some("Antigravity".to_owned()),
            summary_markdown: "Key convergence on primary endpoint.".to_owned(),
            comparison: Vec::new(),
            citations: Vec::new(),
            note_proposal: Some(NoteProposal {
                proposal_id: Some("spoofed-id".to_owned()),
                target_item: "SRC00001".to_owned(),
                title: "Research Synthesis".to_owned(),
                body_markdown: "## Synthesis\n\n- Agreed endpoint".to_owned(),
                rationale: None,
                base_revision: Some(5),
                digest: Some("spoofed-digest".to_owned()),
                status: ProposalStatus::Committed,
            }),
        };

        let draft = build_note_proposal_draft(
            WorkflowKind::SynthesizeSources,
            &result,
            &allowed,
            &sources,
            "SRC00001",
        )
        .expect("draft built");
        assert_eq!(draft.status, ProposalStatus::Draft);
        assert!(draft.proposal_id.is_none());
        assert!(draft.digest.is_none());
        assert_eq!(draft.base_revision, Some(5));
        assert_eq!(draft.target_item, "SRC00001");

        let err = build_note_proposal_draft(
            WorkflowKind::SynthesizeSources,
            &result,
            &allowed,
            &sources,
            "OUTSIDE9",
        )
        .expect_err("target outside sources rejected");
        assert!(err.contains("selected sources"));
    }

    #[test]
    fn manifest_requests_only_library_read_and_no_write_or_secret_caps() {
        let manifest_text = include_str!("../manifest.json");
        let parsed: zinc_plugin::json::Value =
            zinc_plugin::json::parse(manifest_text).expect("valid manifest JSON");
        assert_eq!(parsed["id"], "research-chat@zinc.example");
        assert_eq!(parsed["main"]["world"], "plugin-ui");
        let caps = parsed["permissions"]["capabilities"]
            .as_array()
            .expect("capabilities array");
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0], "library.read");
    }
}
