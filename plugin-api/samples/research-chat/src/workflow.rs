//! Pure, target-independent research workflow helpers.
//!
//! Keeps source validation, comparison formatting, citation scoping, and
//! save-as-note proposal drafting testable without requiring live host imports.

use zinc_plugin::host::research::{
    CitationRef, ComparisonRow, NoteProposal, ProposalStatus, WorkflowKind, WorkflowRequest,
    WorkflowResult,
};
use zinc_plugin::host::types::{ItemKey, LibraryId};

/// Maximum sources enforced client-side before crossing the host bridge.
pub const CLIENT_MAX_SOURCES: usize = 32;
/// Maximum prompt bytes enforced client-side.
pub const CLIENT_MAX_PROMPT_BYTES: usize = 16 * 1024;
/// Maximum comparison criteria entries.
pub const CLIENT_MAX_CRITERIA: usize = 16;

/// Validated metadata summary for a selected library source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSummary {
    pub key: ItemKey,
    pub title: String,
    pub year: Option<i32>,
    pub creators: String,
}

impl SourceSummary {
    pub fn display_label(&self) -> String {
        match (self.year, self.creators.trim().is_empty()) {
            (Some(y), false) => format!("{} ({}, {})", self.title, self.creators.trim(), y),
            (Some(y), true) => format!("{} ({})", self.title, y),
            (None, false) => format!("{} ({})", self.title, self.creators.trim()),
            (None, true) => self.title.clone(),
        }
    }
}

/// Validates an opaque item key before putting it in a workflow request or citation link.
pub fn is_valid_source_key(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw != "."
        && raw != ".."
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parses a comma- or newline-separated criteria string into deduplicated non-empty entries.
pub fn parse_criteria(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c| c == ',' || c == '\n') {
        let trimmed = part.trim();
        if trimmed.is_empty() || trimmed.as_bytes().contains(&0) || trimmed.len() > 128 {
            continue;
        }
        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_owned());
        }
        if out.len() >= CLIENT_MAX_CRITERIA {
            break;
        }
    }
    out
}

/// Normalizes an optional preferred ACP agent hint into a safe advisory slug.
///
/// Never accepts executable paths, CLI flags, whitespace, or arbitrary commands.
pub fn normalize_preferred_agent(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.len() > 32
        || !lowered
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(
            "Preferred agent must be a short identifier like 'claude-code', 'codex', or 'antigravity'."
                .to_owned(),
        );
    }
    Ok(Some(lowered))
}

/// Parses workflow kind from UI selector or preference string.
pub fn parse_workflow_kind(raw: &str) -> WorkflowKind {
    match raw.trim() {
        "synthesize-sources" => WorkflowKind::SynthesizeSources,
        "ask-sources" => WorkflowKind::AskSources,
        _ => WorkflowKind::CompareSources,
    }
}

/// Stable string value for a [`WorkflowKind`].
pub fn workflow_kind_id(kind: WorkflowKind) -> &'static str {
    match kind {
        WorkflowKind::CompareSources => "compare-sources",
        WorkflowKind::SynthesizeSources => "synthesize-sources",
        WorkflowKind::AskSources => "ask-sources",
    }
}

/// Human-readable label for a [`WorkflowKind`].
pub fn workflow_kind_label(kind: WorkflowKind) -> &'static str {
    match kind {
        WorkflowKind::CompareSources => "Compare sources",
        WorkflowKind::SynthesizeSources => "Synthesize",
        WorkflowKind::AskSources => "Ask selected sources",
    }
}

/// Builds a validated [`WorkflowRequest`] for the host research bridge.
pub fn build_workflow_request(
    workflow: WorkflowKind,
    library: LibraryId,
    sources: &[ItemKey],
    prompt: &str,
    criteria_raw: &str,
    propose_note: bool,
    target_item: Option<&str>,
    preferred_agent_raw: &str,
) -> Result<WorkflowRequest, String> {
    if library == 0 {
        return Err("Select a valid library before running research.".to_owned());
    }
    let mut clean_sources = Vec::new();
    for key in sources {
        let k = key.trim();
        if !is_valid_source_key(k) {
            return Err(format!("Invalid source item key: {k}"));
        }
        if !clean_sources.iter().any(|existing: &String| existing == k) {
            clean_sources.push(k.to_owned());
        }
    }
    if clean_sources.is_empty() {
        return Err("Select at least one library source first.".to_owned());
    }
    if clean_sources.len() > CLIENT_MAX_SOURCES {
        return Err(format!(
            "Select at most {CLIENT_MAX_SOURCES} sources at a time."
        ));
    }
    if workflow == WorkflowKind::CompareSources && clean_sources.len() < 2 {
        return Err("Select at least two sources to compare.".to_owned());
    }

    let trimmed_prompt = prompt.trim();
    if trimmed_prompt.is_empty() {
        return Err("Enter a research question or comparison goal.".to_owned());
    }
    if trimmed_prompt.as_bytes().contains(&0) {
        return Err("Prompt must not contain NUL bytes.".to_owned());
    }
    if trimmed_prompt.len() > CLIENT_MAX_PROMPT_BYTES {
        return Err(format!(
            "Prompt exceeds {CLIENT_MAX_PROMPT_BYTES} bytes."
        ));
    }

    let resolved_target = match target_item.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => {
            if !clean_sources.iter().any(|k| k == t) {
                return Err("Note target item must be one of the selected sources.".to_owned());
            }
            Some(t.to_owned())
        }
        None if propose_note => clean_sources.first().cloned(),
        None => None,
    };

    let criteria = if workflow == WorkflowKind::CompareSources {
        parse_criteria(criteria_raw)
    } else {
        Vec::new()
    };
    let preferred_agent = normalize_preferred_agent(preferred_agent_raw)?;

    Ok(WorkflowRequest {
        workflow,
        library,
        sources: clean_sources,
        prompt: trimmed_prompt.to_owned(),
        criteria,
        propose_note,
        target_item: resolved_target,
        preferred_agent,
    })
}

/// Filters citations so only keys inside `allowed_sources` are ever rendered or saved.
pub fn filter_scoped_citations<'a>(
    citations: &'a [CitationRef],
    allowed_sources: &[String],
) -> Vec<&'a CitationRef> {
    citations
        .iter()
        .filter(|c| allowed_sources.iter().any(|k| k == &c.item_key))
        .collect()
}

/// Formats a structured citation label like `cite:ABCD1234#p=4`.
pub fn format_citation_tag(c: &CitationRef) -> String {
    match c.locator.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(loc) => format!("cite:{}#{loc}", c.item_key),
        None => format!("cite:{}", c.item_key),
    }
}

/// Formats a structured [`WorkflowResult`] into readable Markdown suitable for a proposed note.
pub fn format_result_markdown(
    workflow: WorkflowKind,
    result: &WorkflowResult,
    allowed_sources: &[String],
    sources: &[SourceSummary],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", workflow_kind_label(workflow)));
    if let Some(agent) = &result.agent_label {
        out.push_str(&format!("_Generated via {agent} (saved for review as a proposal)._\n\n"));
    }

    if !result.summary_markdown.trim().is_empty() {
        out.push_str(result.summary_markdown.trim());
        out.push_str("\n\n");
    }

    if !result.comparison.is_empty() {
        out.push_str("## Comparison\n\n");
        for row in &result.comparison {
            append_comparison_row(&mut out, row, allowed_sources, sources);
        }
    }

    let scoped = filter_scoped_citations(&result.citations, allowed_sources);
    if !scoped.is_empty() {
        out.push_str("## Citations\n\n");
        for c in scoped {
            out.push_str(&format!("- `{}`", format_citation_tag(c)));
            if let Some(excerpt) = c.excerpt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.push_str(&format!(": \"{excerpt}\""));
            }
            out.push('\n');
        }
    }

    out.trim_end().to_owned()
}

fn source_label(item_key: &str, sources: &[SourceSummary]) -> String {
    sources
        .iter()
        .find(|s| s.key == item_key)
        .map(SourceSummary::display_label)
        .unwrap_or_else(|| item_key.to_owned())
}

fn append_comparison_row(
    out: &mut String,
    row: &ComparisonRow,
    allowed_sources: &[String],
    sources: &[SourceSummary],
) {
    out.push_str(&format!("### {}\n\n", row.criterion));
    for cell in &row.cells {
        if !allowed_sources.iter().any(|k| k == &cell.item_key) {
            continue;
        }
        let label = source_label(&cell.item_key, sources);
        let cites: Vec<String> = filter_scoped_citations(&cell.citations, allowed_sources)
            .into_iter()
            .map(format_citation_tag)
            .collect();
        if cites.is_empty() {
            out.push_str(&format!("- **{label}**: {}\n", cell.value.trim()));
        } else {
            out.push_str(&format!(
                "- **{label}**: {} ({})\n",
                cell.value.trim(),
                cites.join(", ")
            ));
        }
    }
    if let Some(syn) = row.synthesis.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\n_Synthesis:_ {syn}\n"));
    }
    out.push('\n');
}

/// Composes a `Draft` save-as-note proposal from a workflow result.
///
/// The returned proposal is NEVER written directly; it must be passed to
/// `research::stage_note_proposal` so the trusted host broker stores it as
/// `PendingApproval` for explicit user confirmation.
pub fn build_note_proposal_draft(
    workflow: WorkflowKind,
    result: &WorkflowResult,
    allowed_sources: &[String],
    sources: &[SourceSummary],
    target_item: &str,
) -> Result<NoteProposal, String> {
    if !allowed_sources.iter().any(|k| k == target_item) {
        return Err("Note target item must be one of the selected sources.".to_owned());
    }

    // If the host workflow already prepared an in-scope proposal draft, keep its
    // body and title while forcing Draft status so staging always goes through
    // host broker approval.
    if let Some(existing) = &result.note_proposal {
        if existing.target_item == target_item && !existing.body_markdown.trim().is_empty() {
            return Ok(NoteProposal {
                proposal_id: None,
                target_item: target_item.to_owned(),
                title: existing.title.clone(),
                body_markdown: existing.body_markdown.clone(),
                rationale: existing
                    .rationale
                    .clone()
                    .or_else(|| Some("Save research output as a child note for review".to_owned())),
                base_revision: existing.base_revision,
                digest: None,
                status: ProposalStatus::Draft,
            });
        }
    }

    let body = format_result_markdown(workflow, result, allowed_sources, sources);
    if body.trim().is_empty() {
        return Err("No research output available to save as a note proposal.".to_owned());
    }

    let title = format!(
        "{}: {} source(s)",
        workflow_kind_label(workflow),
        allowed_sources.len()
    );

    Ok(NoteProposal {
        proposal_id: None,
        target_item: target_item.to_owned(),
        title,
        body_markdown: body,
        rationale: Some(format!(
            "Proposed from {} workflow via Research Chat plugin (requires user approval).",
            workflow_kind_label(workflow)
        )),
        base_revision: None,
        digest: None,
        status: ProposalStatus::Draft,
    })
}

/// Human-readable status label for a [`ProposalStatus`].
pub fn proposal_status_label(status: ProposalStatus) -> &'static str {
    match status {
        ProposalStatus::Draft => "Draft (not staged)",
        ProposalStatus::PendingApproval => "Pending approval",
        ProposalStatus::Approved => "Approved",
        ProposalStatus::Committed => "Saved",
        ProposalStatus::Rejected => "Rejected",
        ProposalStatus::Stale => "Stale (source changed)",
    }
}
