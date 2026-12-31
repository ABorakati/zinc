//! Input sanitization, complexity limits, and accessible label extraction.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock};

use mermaid_rs_renderer::{DiagramKind, Graph, parse_mermaid_strict};
use quick_cache::sync::Cache;

use crate::security::sanitize_display_text;

/// Maximum input size accepted before parsing (bytes).
pub const MAX_SOURCE_BYTES: usize = 16 * 1024;
/// Maximum input lines accepted before parsing.
pub const MAX_SOURCE_LINES: usize = 250;
/// Maximum diagram nodes or items allowed before layout.
pub const MAX_NODES: usize = 80;
/// Maximum edges or events allowed before layout.
pub const MAX_EDGES: usize = 160;
/// Maximum subgraphs, boundaries, or sequence frames allowed before layout.
pub const MAX_SUBGRAPHS: usize = 24;
/// Maximum natural logical dimension accepted from layout or SVG (px).
pub const MAX_LOGICAL_SIDE_PX: f32 = 4096.0;
/// Maximum serialized SVG payload passed to usvg (bytes).
pub const MAX_SVG_BYTES: usize = 1024 * 1024;
/// Maximum rasterized image side in physical pixels.
pub const MAX_RASTER_SIDE_PX: u32 = 2400;
/// Maximum total rasterized pixels (about 16 MB uncompressed RGBA).
pub const MAX_RASTER_PIXELS: u64 = 4_000_000;

/// Why a diagram was declined before layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectReason {
    Empty,
    TooLargeBytes,
    TooManyLines,
    TooManyNodes,
    TooManyEdges,
    TooManySubgraphs,
    IncompleteOrInvalid,
    Panicked,
}

/// Cached summary produced from pre-layout validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramMeta {
    pub kind: DiagramKind,
    pub sanitized_source: Arc<str>,
    pub accessible_label: String,
    pub reserved_height_px: u32,
}

/// Fast cache of validation outcomes so repeated frames skip re-parsing.
fn meta_cache() -> &'static Cache<String, Result<DiagramMeta, RejectReason>> {
    static CACHE: OnceLock<Cache<String, Result<DiagramMeta, RejectReason>>> = OnceLock::new();
    CACHE.get_or_init(|| Cache::new(128))
}

/// Validates untrusted source with a bounded cache.
pub fn validate_cached(source: &str) -> Result<DiagramMeta, RejectReason> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(RejectReason::TooLargeBytes);
    }
    if let Some(hit) = meta_cache().get(source) {
        return hit;
    }
    let result = validate_and_summarize(source);
    meta_cache().insert(source.to_owned(), result.clone());
    result
}

/// Enforces all pre-layout safety limits and extracts an accessible summary.
pub fn validate_and_summarize(source: &str) -> Result<DiagramMeta, RejectReason> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(RejectReason::TooLargeBytes);
    }
    let cleaned = clean_source(source);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err(RejectReason::Empty);
    }
    if trimmed.lines().count() > MAX_SOURCE_LINES {
        return Err(RejectReason::TooManyLines);
    }
    if looks_unfinished(trimmed) {
        return Err(RejectReason::IncompleteOrInvalid);
    }

    let parsed = match catch_unwind(AssertUnwindSafe(|| parse_mermaid_strict(trimmed))) {
        Ok(Ok(parsed)) => parsed,
        Ok(Err(_)) => return Err(RejectReason::IncompleteOrInvalid),
        Err(_) => return Err(RejectReason::Panicked),
    };

    check_graph_limits(&parsed.graph)?;

    let accessible_label = build_accessible_label(&parsed.graph);
    let reserved_height_px = estimate_reserved_height(&parsed.graph);

    Ok(DiagramMeta {
        kind: parsed.graph.kind,
        sanitized_source: Arc::from(trimmed.to_owned()),
        accessible_label,
        reserved_height_px,
    })
}

/// Normalizes line endings and removes control and bidi spoofing characters.
pub fn clean_source(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            continue;
        }
        if is_disallowed_control_or_bidi(ch) {
            continue;
        }
        out.push(ch);
    }
    out
}

fn is_disallowed_control_or_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'..='\u{0008}'
            | '\u{000B}'..='\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Catches common unfinished tails that the lenient parser might partially accept.
fn looks_unfinished(trimmed: &str) -> bool {
    let Some(last) = trimmed
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))
    else {
        return true;
    };

    const TRAILING_ARROWS: &[&str] = &[
        "-->", "---", "-.->", "==>", "->>", "-->>", "->", "<--", "<->", "<|--", "--|>", "*--",
        "--*", "o--", "--o", "..>", "<..", "..|>", "<|..", "||--", "}o--", "}|--",
    ];
    if TRAILING_ARROWS.iter().any(|arrow| last.ends_with(arrow)) {
        return true;
    }

    // Reject an unclosed double quote on the final line.
    if last.chars().filter(|&c| c == '"').count() % 2 == 1 {
        return true;
    }

    false
}

/// Enforces node, edge, subgraph, and non-empty checks before layout runs.
pub fn check_graph_limits(graph: &Graph) -> Result<(), RejectReason> {
    let nodes = effective_node_count(graph);
    let edges = effective_edge_count(graph);
    let subgraphs = effective_subgraph_count(graph);

    if nodes == 0 && edges == 0 {
        return Err(RejectReason::IncompleteOrInvalid);
    }
    if nodes > MAX_NODES {
        return Err(RejectReason::TooManyNodes);
    }
    if edges > MAX_EDGES {
        return Err(RejectReason::TooManyEdges);
    }
    if subgraphs > MAX_SUBGRAPHS {
        return Err(RejectReason::TooManySubgraphs);
    }
    Ok(())
}

fn effective_node_count(graph: &Graph) -> usize {
    let base = graph.nodes.len();
    let kind_count = match graph.kind {
        DiagramKind::Sequence => graph.sequence_participants.len().max(base),
        DiagramKind::Pie => graph.pie_slices.len(),
        DiagramKind::Mindmap => graph.mindmap.nodes.len(),
        DiagramKind::Timeline => graph.timeline.events.len(),
        DiagramKind::Gantt => graph.gantt_tasks.len(),
        DiagramKind::GitGraph => graph.gitgraph.commits.len(),
        DiagramKind::C4 => graph.c4.shapes.len(),
        DiagramKind::Quadrant => graph.quadrant.points.len(),
        DiagramKind::Block => graph.block.as_ref().map_or(0, |b| b.nodes.len()),
        DiagramKind::XYChart => graph
            .xychart
            .x_axis_categories
            .len()
            .max(graph.xychart.series.len()),
        _ => base,
    };
    base.max(kind_count)
}

fn effective_edge_count(graph: &Graph) -> usize {
    let timeline_items: usize = graph.timeline.events.iter().map(|e| e.events.len()).sum();
    let xy_points: usize = graph.xychart.series.iter().map(|s| s.values.len()).sum();
    graph
        .edges
        .len()
        .max(graph.c4.rels.len())
        .max(timeline_items)
        .max(xy_points)
}

fn effective_subgraph_count(graph: &Graph) -> usize {
    graph
        .subgraphs
        .len()
        .max(graph.c4.boundaries.len())
        .max(graph.sequence_frames.len())
        .max(graph.gantt_sections.len())
        .max(graph.timeline.sections.len())
}

/// Plain-language diagram kind name without format jargon.
pub fn plain_kind_name(kind: DiagramKind) -> gpui::SharedString {
    use zn_i18n::MsgId;
    let id = match kind {
        DiagramKind::Flowchart => MsgId::A11yChatDiagramFlowchart,
        DiagramKind::Sequence => MsgId::A11yChatDiagramSequence,
        DiagramKind::State => MsgId::A11yChatDiagramState,
        DiagramKind::Class => MsgId::A11yChatDiagramClass,
        DiagramKind::Er => MsgId::A11yChatDiagramEntity,
        DiagramKind::Pie => MsgId::A11yChatDiagramPie,
        DiagramKind::Mindmap => MsgId::A11yChatDiagramMindMap,
        DiagramKind::Journey => MsgId::A11yChatDiagramJourney,
        DiagramKind::Timeline => MsgId::A11yChatDiagramTimeline,
        DiagramKind::Gantt => MsgId::A11yChatDiagramSchedule,
        DiagramKind::GitGraph => MsgId::A11yChatDiagramBranch,
        DiagramKind::Quadrant => MsgId::A11yChatDiagramQuadrant,
        DiagramKind::XYChart => MsgId::A11yChatDiagramChart,
        DiagramKind::Requirement
        | DiagramKind::C4
        | DiagramKind::Sankey
        | DiagramKind::ZenUML
        | DiagramKind::Block
        | DiagramKind::Packet
        | DiagramKind::Kanban
        | DiagramKind::Architecture
        | DiagramKind::Radar
        | DiagramKind::Treemap => MsgId::A11yChatDiagramGeneric,
    };
    zn_ui_theme::tr(id)
}

/// Builds a concise screen-reader label from the diagram's own title and words.
pub fn build_accessible_label(graph: &Graph) -> String {
    let kind_name = plain_kind_name(graph.kind);
    let mut words: Vec<String> = Vec::new();
    let mut push_word = |raw: &str| {
        if words.len() >= 6 {
            return;
        }
        let clean = sanitize_display_text(raw, 40, false);
        let clean = clean.trim();
        if clean.is_empty()
            || clean.starts_with("__start_")
            || clean.starts_with("__end_")
            || clean.chars().all(|c| c == '-' || c == '_')
        {
            return;
        }
        // Take the first line for multi-line class or ER labels.
        let first = clean.lines().next().unwrap_or(clean).trim();
        if first.is_empty() || words.iter().any(|w| w.eq_ignore_ascii_case(first)) {
            return;
        }
        words.push(first.to_owned());
    };

    if let Some(t) = graph
        .pie_title
        .as_deref()
        .or(graph.gantt_title.as_deref())
        .or(graph.timeline.title.as_deref())
        .or(graph.journey_title.as_deref())
        .or(graph.quadrant.title.as_deref())
        .or(graph.xychart.title.as_deref())
    {
        push_word(t);
    }

    match graph.kind {
        DiagramKind::Sequence => {
            for p in &graph.sequence_participants {
                let label = graph.nodes.get(p).map_or(p.as_str(), |n| n.label.as_str());
                push_word(label);
            }
        }
        DiagramKind::Pie => {
            for slice in &graph.pie_slices {
                push_word(&slice.label);
            }
        }
        DiagramKind::Mindmap => {
            for node in &graph.mindmap.nodes {
                push_word(&node.label);
            }
        }
        DiagramKind::Timeline => {
            for event in &graph.timeline.events {
                push_word(&event.time);
                for item in &event.events {
                    push_word(item);
                }
            }
        }
        DiagramKind::Gantt => {
            for task in &graph.gantt_tasks {
                push_word(&task.label);
            }
        }
        DiagramKind::GitGraph => {
            for branch in &graph.gitgraph.branches {
                push_word(&branch.name);
            }
            for commit in &graph.gitgraph.commits {
                if let Some(msg) = &commit.message {
                    push_word(msg);
                }
            }
        }
        DiagramKind::C4 => {
            for shape in &graph.c4.shapes {
                push_word(&shape.label);
            }
        }
        DiagramKind::Quadrant => {
            for point in &graph.quadrant.points {
                push_word(&point.label);
            }
        }
        _ => {
            let mut ordered: Vec<_> = graph.nodes.values().collect();
            ordered.sort_by_key(|n| graph.node_order.get(&n.id).copied().unwrap_or(usize::MAX));
            for node in ordered {
                push_word(&node.label);
            }
        }
    }

    if words.is_empty() {
        kind_name.to_string()
    } else {
        let joined = words.join(", ");
        let summary = format!("{kind_name}: {joined}");
        sanitize_display_text(&summary, 160, false)
    }
}

/// Estimates a calm placeholder height so the conversation jumps less while drawing.
fn estimate_reserved_height(graph: &Graph) -> u32 {
    let nodes = effective_node_count(graph);
    let edges = effective_edge_count(graph);
    let px = match graph.kind {
        DiagramKind::Pie => 220,
        DiagramKind::Timeline => 170,
        DiagramKind::Gantt => (110 + graph.gantt_tasks.len() * 28).clamp(140, 280),
        DiagramKind::Sequence => (120 + edges * 26).clamp(150, 280),
        DiagramKind::Mindmap => (130 + nodes * 14).clamp(150, 260),
        _ => (110 + nodes * 22).clamp(140, 260),
    };
    px as u32
}
