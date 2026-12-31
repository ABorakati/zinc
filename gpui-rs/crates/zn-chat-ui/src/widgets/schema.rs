//! Strict JSON schema, safety limits, citation extraction, numeric sorting and TSV export.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::contract::{SafeCitationTarget, is_valid_item_key};
use crate::security::{parse_safe_citation_uri, sanitize_display_text};

use super::WidgetHost;
use super::state::SortDir;

/// Hard size limit checked before JSON parsing.
pub(crate) const MAX_SOURCE_BYTES: usize = 24 * 1024;
/// Maximum JSON container nesting depth allowed before serde parses.
pub(crate) const MAX_JSON_DEPTH: usize = 12;
pub(crate) const MAX_TITLE_BYTES: usize = 120;
pub(crate) const MAX_NOTE_BYTES: usize = 280;
pub(crate) const MAX_PAPERS: usize = 20;
pub(crate) const MAX_TABLE_COLS: usize = 10;
pub(crate) const MAX_TABLE_ROWS: usize = 100;
pub(crate) const MAX_COL_NAME_BYTES: usize = 64;
pub(crate) const MAX_CELL_BYTES: usize = 160;
pub(crate) const MAX_CHART_CATEGORIES: usize = 24;
pub(crate) const MAX_CHART_SERIES: usize = 6;
pub(crate) const MAX_CHART_SLICES: usize = 10;
pub(crate) const MAX_SCATTER_POINTS: usize = 100;
pub(crate) const MAX_CHART_TOTAL_POINTS: usize = 300;
pub(crate) const MAX_LABEL_BYTES: usize = 48;
pub(crate) const MAX_UNIT_BYTES: usize = 32;
/// Keeps chart sums well inside `ely_charts::LIMIT` (1e30) and f32 range.
pub(crate) const MAX_CHART_VALUE: f64 = 1e15;
pub(crate) const MIN_CHOICES: usize = 2;
pub(crate) const MAX_CHOICES: usize = 6;
pub(crate) const MAX_QUESTION_BYTES: usize = 200;
pub(crate) const MAX_CHOICE_LABEL_BYTES: usize = 100;
pub(crate) const MAX_CHOICE_DETAIL_BYTES: usize = 160;
pub(crate) const MAX_WIDGET_CITATIONS: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WidgetSpec {
    Papers(PapersSpec),
    Table(TableSpec),
    Chart(ChartSpec),
    Choices(ChoicesSpec),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PapersSpec {
    pub title: String,
    pub items: Vec<PaperEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PaperEntry {
    pub target: SafeCitationTarget,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TableSpec {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<TableCell>>,
    pub numeric_cols: Vec<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TableCell {
    pub segments: Vec<CellSegment>,
    pub plain: String,
    pub sort_num: Option<f64>,
    pub sort_text: String,
    pub is_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CellSegment {
    Text(String),
    Citation {
        target: SafeCitationTarget,
        label: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ChartSpec {
    pub title: String,
    pub unit: Option<String>,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub data: ChartData,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ChartData {
    Bar {
        labels: Vec<String>,
        series: Vec<ChartSeries>,
        horizontal: Option<bool>,
        stacked: bool,
    },
    Line {
        labels: Vec<String>,
        series: Vec<ChartSeries>,
    },
    Pie {
        slices: Vec<PieSlice>,
    },
    Scatter {
        series: Vec<ScatterSeries>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ChartSeries {
    pub name: String,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PieSlice {
    pub label: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ScatterSeries {
    pub name: String,
    pub points: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChoicesSpec {
    pub question: String,
    pub multiple: bool,
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChoiceOption {
    pub label: String,
    pub detail: Option<String>,
}

// ---------------------------------------------------------------------------
// Raw serde types (strictly deny unknown fields on every struct)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum RawWidget {
    Papers(RawPapers),
    Table(RawTable),
    Chart(RawChart),
    Choices(RawChoices),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPapers {
    #[serde(default)]
    title: Option<String>,
    items: Vec<RawPaperItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPaperItem {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    cite: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    #[serde(default)]
    title: Option<String>,
    columns: Vec<String>,
    rows: Vec<Vec<RawCell>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawCell {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Cited(RawCitedCell),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCitedCell {
    #[serde(default)]
    text: Option<String>,
    cite: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawChartKind {
    Bar,
    Line,
    Pie,
    Scatter,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChart {
    kind: RawChartKind,
    title: String,
    #[serde(default, alias = "units")]
    unit: Option<String>,
    #[serde(default, rename = "xLabel", alias = "x_label")]
    x_label: Option<String>,
    #[serde(default, rename = "yLabel", alias = "y_label")]
    y_label: Option<String>,
    #[serde(default)]
    horizontal: Option<bool>,
    #[serde(default)]
    stacked: Option<bool>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    series: Vec<RawSeries>,
    #[serde(default)]
    slices: Vec<RawSlice>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSeries {
    name: String,
    #[serde(default)]
    values: Vec<f64>,
    #[serde(default)]
    points: Vec<[f64; 2]>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSlice {
    label: String,
    value: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChoices {
    question: String,
    #[serde(default)]
    multiple: bool,
    options: Vec<RawChoiceOption>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawChoiceOption {
    Plain(String),
    Detailed(RawDetailedChoice),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDetailedChoice {
    label: String,
    #[serde(default)]
    detail: Option<String>,
}

/// Checks byte size, NUL bytes, and JSON container depth before invoking `serde_json`.
pub(crate) fn exceeds_json_depth(source: &str, max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for b in source.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return true;
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    false
}

/// Parses and strictly validates a ```zinc-ui JSON block.
pub(crate) fn parse_widget(source: &str) -> Option<WidgetSpec> {
    let trimmed = source.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SOURCE_BYTES
        || trimmed.as_bytes().contains(&0)
        || !trimmed.starts_with('{')
        || !trimmed.ends_with('}')
        || exceeds_json_depth(trimmed, MAX_JSON_DEPTH)
    {
        return None;
    }

    let raw: RawWidget = serde_json::from_str(trimmed).ok()?;
    match raw {
        RawWidget::Papers(p) => validate_papers(p).map(WidgetSpec::Papers),
        RawWidget::Table(t) => validate_table(t).map(WidgetSpec::Table),
        RawWidget::Chart(c) => validate_chart(c).map(WidgetSpec::Chart),
        RawWidget::Choices(ch) => validate_choices(ch).map(WidgetSpec::Choices),
    }
}

fn clean_text(raw: &str, max_bytes: usize) -> String {
    sanitize_display_text(raw, max_bytes, false)
        .trim()
        .to_owned()
}

fn has_blocked_scheme(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("javascript:")
        || lower.starts_with("file:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
}

fn validate_papers(raw: RawPapers) -> Option<PapersSpec> {
    if raw.items.is_empty() || raw.items.len() > MAX_PAPERS {
        return None;
    }
    let title = raw
        .title
        .as_deref()
        .map(|t| clean_text(t, MAX_TITLE_BYTES))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Papers".to_owned());

    let mut items = Vec::with_capacity(raw.items.len());
    for item in raw.items {
        if item.key.is_none() && item.cite.is_none() {
            return None;
        }
        if item.key.as_deref().is_some_and(has_blocked_scheme)
            || item.cite.as_deref().is_some_and(has_blocked_scheme)
        {
            return None;
        }
        let target_from_key = match item.key.as_deref() {
            Some(k) => {
                let k = k.trim();
                if is_valid_item_key(k) {
                    Some(SafeCitationTarget {
                        item_key: k.to_owned(),
                        locator: None,
                    })
                } else {
                    parse_safe_citation_uri(k)
                }
            }
            None => None,
        };
        let target_from_cite = item
            .cite
            .as_deref()
            .and_then(|c| parse_safe_citation_uri(c.trim()));

        let target = match (item.key.is_some(), item.cite.is_some()) {
            (true, true) => {
                let tk = target_from_key?;
                let tc = target_from_cite?;
                if tk.item_key != tc.item_key {
                    return None;
                }
                tc
            }
            (true, false) => match target_from_key {
                Some(t) => t,
                None => continue,
            },
            (false, true) => match target_from_cite {
                Some(t) => t,
                None => continue,
            },
            (false, false) => return None,
        };

        let note = item
            .note
            .as_deref()
            .map(|n| clean_text(n, MAX_NOTE_BYTES))
            .filter(|n| !n.is_empty());

        items.push(PaperEntry { target, note });
    }

    if items.is_empty() {
        return None;
    }

    Some(PapersSpec { title, items })
}

fn validate_table(raw: RawTable) -> Option<TableSpec> {
    if raw.columns.is_empty()
        || raw.columns.len() > MAX_TABLE_COLS
        || raw.rows.is_empty()
        || raw.rows.len() > MAX_TABLE_ROWS
    {
        return None;
    }
    let title = raw
        .title
        .as_deref()
        .map(|t| clean_text(t, MAX_TITLE_BYTES))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Table".to_owned());

    let mut columns = Vec::with_capacity(raw.columns.len());
    for col in raw.columns {
        let cleaned = clean_text(&col, MAX_COL_NAME_BYTES);
        if cleaned.is_empty() {
            return None;
        }
        columns.push(cleaned);
    }

    let col_count = columns.len();
    let mut rows = Vec::with_capacity(raw.rows.len());
    for row in raw.rows {
        if row.len() != col_count {
            return None;
        }
        let mut parsed_row = Vec::with_capacity(col_count);
        for cell in row {
            parsed_row.push(parse_table_cell(cell)?);
        }
        rows.push(parsed_row);
    }

    let numeric_cols = detect_numeric_columns(col_count, &rows);
    Some(TableSpec {
        title,
        columns,
        rows,
        numeric_cols,
    })
}

fn detect_numeric_columns(col_count: usize, rows: &[Vec<TableCell>]) -> Vec<bool> {
    (0..col_count)
        .map(|col| {
            let mut non_empty = 0usize;
            let mut numeric = 0usize;
            for row in rows {
                let cell = &row[col];
                if !cell.is_empty {
                    non_empty += 1;
                    if cell.sort_num.is_some() {
                        numeric += 1;
                    }
                }
            }
            non_empty > 0 && numeric * 2 >= non_empty
        })
        .collect()
}

fn parse_table_cell(raw: RawCell) -> Option<TableCell> {
    match raw {
        RawCell::Null => Some(TableCell {
            segments: Vec::new(),
            plain: String::new(),
            sort_num: None,
            sort_text: String::new(),
            is_empty: true,
        }),
        RawCell::Bool(b) => {
            let text = if b { "Yes" } else { "No" }.to_owned();
            Some(TableCell {
                segments: vec![CellSegment::Text(text.clone())],
                sort_text: text.to_ascii_lowercase(),
                plain: text,
                sort_num: None,
                is_empty: false,
            })
        }
        RawCell::Number(n) => {
            if !n.is_finite() || n.abs() > MAX_CHART_VALUE {
                return None;
            }
            let text = format_number(n);
            Some(TableCell {
                segments: vec![CellSegment::Text(text.clone())],
                sort_text: text.to_ascii_lowercase(),
                plain: text,
                sort_num: Some(n),
                is_empty: false,
            })
        }
        RawCell::Text(s) => {
            let sanitized = sanitize_display_text(&s, MAX_CELL_BYTES * 2, false);
            let segments = parse_cell_segments(&sanitized);
            Some(build_cell_from_segments(segments))
        }
        RawCell::Cited(cited) => {
            if has_blocked_scheme(&cited.cite) {
                return None;
            }
            let target = parse_safe_citation_uri(cited.cite.trim())?;
            let label = cited
                .text
                .as_deref()
                .map(|t| clean_text(t, MAX_CELL_BYTES))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| default_citation_label(&target));
            let segments = vec![CellSegment::Citation { target, label }];
            Some(build_cell_from_segments(segments))
        }
    }
}

fn default_citation_label(target: &SafeCitationTarget) -> String {
    match target.locator.as_deref() {
        Some(loc) => format!("{} ({loc})", target.item_key),
        None => target.item_key.clone(),
    }
}

fn build_cell_from_segments(segments: Vec<CellSegment>) -> TableCell {
    let mut plain = String::new();
    for seg in &segments {
        match seg {
            CellSegment::Text(t) => plain.push_str(t),
            CellSegment::Citation { label, .. } => plain.push_str(label),
        }
    }
    let plain = clean_text(&plain, MAX_CELL_BYTES);
    let is_empty = plain.is_empty();
    let sort_num = parse_sort_number(&plain);
    let sort_text = plain.to_ascii_lowercase();
    TableCell {
        segments,
        plain,
        sort_num,
        sort_text,
        is_empty,
    }
}

/// Parses safe inline text and `cite:` references inside a table cell.
/// External links `[label](https://...)` flatten to `label`; images `![alt](...)` flatten to `alt`.
fn parse_cell_segments(raw: &str) -> Vec<CellSegment> {
    let mut out: Vec<CellSegment> = Vec::new();
    let mut buf = String::new();
    let mut rest = raw;
    let mut total_bytes = 0usize;

    let push_text = |out: &mut Vec<CellSegment>, buf: &mut String| {
        if !buf.is_empty() {
            out.push(CellSegment::Text(std::mem::take(buf)));
        }
    };

    while !rest.is_empty() && total_bytes < MAX_CELL_BYTES {
        // Strip markdown images `![alt](url)` to inert alt text.
        if let Some(after_bang) = rest.strip_prefix("![")
            && let Some((alt, _url, consumed)) = split_md_link(after_bang)
        {
            let clean_alt = clean_text(alt, MAX_CELL_BYTES.saturating_sub(total_bytes));
            total_bytes += clean_alt.len();
            buf.push_str(&clean_alt);
            rest = &after_bang[consumed..];
            continue;
        }

        // Markdown link `[label](url)`: keep only valid `cite:` URIs; flatten everything else.
        if let Some(after_bracket) = rest.strip_prefix('[')
            && let Some((label, url, consumed)) = split_md_link(after_bracket)
        {
            let clean_label = clean_text(label, 64);
            if let Some(target) = parse_safe_citation_uri(url.trim()) {
                push_text(&mut out, &mut buf);
                let shown = if clean_label.is_empty() {
                    default_citation_label(&target)
                } else {
                    clean_label
                };
                total_bytes += shown.len();
                out.push(CellSegment::Citation {
                    target,
                    label: shown,
                });
            } else {
                total_bytes += clean_label.len();
                buf.push_str(&clean_label);
            }
            rest = &after_bracket[consumed..];
            continue;
        }

        // Bare `cite:ITEMKEY[#loc]` token.
        if rest.starts_with("cite:") {
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | ',' | ';'))
                .unwrap_or(rest.len());
            let token = &rest[..end];
            if let Some(target) = parse_safe_citation_uri(token) {
                push_text(&mut out, &mut buf);
                let label = default_citation_label(&target);
                total_bytes += label.len();
                out.push(CellSegment::Citation { target, label });
                rest = &rest[end..];
                continue;
            }
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        buf.push(ch);
        total_bytes += ch.len_utf8();
        rest = &rest[ch.len_utf8()..];
    }

    push_text(&mut out, &mut buf);
    out
}

fn split_md_link(after_open_bracket: &str) -> Option<(&str, &str, usize)> {
    let close_bracket = after_open_bracket.find(']')?;
    let label = &after_open_bracket[..close_bracket];
    let tail = &after_open_bracket[close_bracket + 1..];
    let url_rest = tail.strip_prefix('(')?;
    let close_paren = url_rest.find(')')?;
    let raw_target = url_rest[..close_paren].trim();
    let url = raw_target.split_whitespace().next().unwrap_or("");
    let url = url.trim_matches(|c| c == '<' || c == '>');
    let consumed = close_bracket + 1 + 1 + close_paren + 1;
    Some((label, url, consumed))
}

/// Parses a numeric sort key from display strings like `28.4`, `-3.5`, `1,240`, `94.2%`, `$12.50`.
pub(crate) fn parse_sort_number(text: &str) -> Option<f64> {
    let mut s = text.trim();
    if s.is_empty() {
        return None;
    }
    // Strip one optional leading currency or comparator mark.
    for prefix in ['$', '€', '£', '¥', '~', '≈', '<', '>', '≤', '≥'] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            break;
        }
    }
    // Strip one optional trailing percent sign.
    if let Some(rest) = s.strip_suffix('%') {
        s = rest.trim_end();
    }
    if s.is_empty() {
        return None;
    }
    // Remove ASCII thousands commas only when every remaining byte is numeric syntax.
    let mut cleaned = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == ',' {
            continue;
        }
        if ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | 'e' | 'E') {
            cleaned.push(ch);
        } else {
            return None;
        }
    }
    let val = cleaned.parse::<f64>().ok()?;
    (val.is_finite() && val.abs() <= MAX_CHART_VALUE).then_some(val)
}

/// Formats numbers cleanly without trailing `.0` noise.
pub(crate) fn format_number(n: f64) -> String {
    if n == 0.0 {
        return "0".to_owned();
    }
    let abs = n.abs();
    if abs >= 1e9 || (abs > 0.0 && abs < 1e-4) {
        return format!("{n:.2e}");
    }
    if (n - n.round()).abs() < 1e-9 && abs < 1e15 {
        return format!("{}", n.round() as i64);
    }
    let s = format!("{n:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn drawable_value(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_CHART_VALUE
}

fn validate_chart(raw: RawChart) -> Option<ChartSpec> {
    let title = clean_text(&raw.title, MAX_TITLE_BYTES);
    if title.is_empty() {
        return None;
    }
    let unit = raw
        .unit
        .as_deref()
        .map(|u| clean_text(u, MAX_UNIT_BYTES))
        .filter(|u| !u.is_empty());
    let x_label = raw
        .x_label
        .as_deref()
        .map(|s| clean_text(s, MAX_LABEL_BYTES))
        .filter(|s| !s.is_empty());
    let y_label = raw
        .y_label
        .as_deref()
        .map(|s| clean_text(s, MAX_LABEL_BYTES))
        .filter(|s| !s.is_empty());

    let data = match raw.kind {
        RawChartKind::Bar | RawChartKind::Line => {
            if !raw.slices.is_empty() {
                return None;
            }
            let min_labels = if matches!(raw.kind, RawChartKind::Line) {
                2
            } else {
                1
            };
            if raw.labels.len() < min_labels
                || raw.labels.len() > MAX_CHART_CATEGORIES
                || raw.series.is_empty()
                || raw.series.len() > MAX_CHART_SERIES
            {
                return None;
            }
            let mut labels = Vec::with_capacity(raw.labels.len());
            for label in raw.labels {
                let clean = clean_text(&label, MAX_LABEL_BYTES);
                if clean.is_empty() {
                    return None;
                }
                labels.push(clean);
            }
            let mut series = Vec::with_capacity(raw.series.len());
            let mut seen_names = BTreeSet::new();
            let mut total_points = 0usize;
            for (idx, s) in raw.series.into_iter().enumerate() {
                if !s.points.is_empty() || s.values.len() != labels.len() {
                    return None;
                }
                if !s.values.iter().all(|v| drawable_value(*v)) {
                    return None;
                }
                total_points += s.values.len();
                if total_points > MAX_CHART_TOTAL_POINTS {
                    return None;
                }
                let base_name = clean_text(&s.name, MAX_LABEL_BYTES);
                if base_name.is_empty() {
                    return None;
                }
                let unique_name = disambiguate_name(base_name, idx, &mut seen_names);
                series.push(ChartSeries {
                    name: unique_name,
                    values: s.values,
                });
            }
            if matches!(raw.kind, RawChartKind::Bar) {
                ChartData::Bar {
                    labels,
                    series,
                    horizontal: raw.horizontal,
                    stacked: raw.stacked.unwrap_or(false),
                }
            } else {
                ChartData::Line { labels, series }
            }
        }
        RawChartKind::Pie => {
            let slices_raw: Vec<(String, f64)> = if !raw.slices.is_empty() {
                if !raw.series.is_empty() || !raw.labels.is_empty() {
                    return None;
                }
                raw.slices.into_iter().map(|s| (s.label, s.value)).collect()
            } else if !raw.labels.is_empty() && raw.series.len() == 1 {
                let only = &raw.series[0];
                if !only.points.is_empty() || only.values.len() != raw.labels.len() {
                    return None;
                }
                raw.labels
                    .into_iter()
                    .zip(only.values.iter().copied())
                    .collect()
            } else {
                return None;
            };

            if slices_raw.len() < 2 || slices_raw.len() > MAX_CHART_SLICES {
                return None;
            }
            let mut slices = Vec::with_capacity(slices_raw.len());
            let mut total = 0.0f64;
            for (label, value) in slices_raw {
                let clean = clean_text(&label, MAX_LABEL_BYTES);
                if clean.is_empty() || !drawable_value(value) || value < 0.0 {
                    return None;
                }
                total += value;
                slices.push(PieSlice {
                    label: clean,
                    value,
                });
            }
            if !drawable_value(total) || total <= 0.0 {
                return None;
            }
            ChartData::Pie { slices }
        }
        RawChartKind::Scatter => {
            if !raw.slices.is_empty()
                || !raw.labels.is_empty()
                || raw.series.is_empty()
                || raw.series.len() > MAX_CHART_SERIES
            {
                return None;
            }
            let mut series = Vec::with_capacity(raw.series.len());
            let mut seen_names = BTreeSet::new();
            let mut total_points = 0usize;
            for (idx, s) in raw.series.into_iter().enumerate() {
                if !s.values.is_empty()
                    || s.points.is_empty()
                    || s.points.len() > MAX_SCATTER_POINTS
                {
                    return None;
                }
                total_points += s.points.len();
                if total_points > MAX_CHART_TOTAL_POINTS {
                    return None;
                }
                let mut pts = Vec::with_capacity(s.points.len());
                for [x, y] in s.points {
                    if !drawable_value(x) || !drawable_value(y) {
                        return None;
                    }
                    pts.push((x, y));
                }
                let base_name = clean_text(&s.name, MAX_LABEL_BYTES);
                if base_name.is_empty() {
                    return None;
                }
                let unique_name = disambiguate_name(base_name, idx, &mut seen_names);
                series.push(ScatterSeries {
                    name: unique_name,
                    points: pts,
                });
            }
            ChartData::Scatter { series }
        }
    };

    Some(ChartSpec {
        title,
        unit,
        x_label,
        y_label,
        data,
    })
}

fn disambiguate_name(base: String, idx: usize, seen: &mut BTreeSet<String>) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let alt = format!("{base} ({})", idx + 1);
    seen.insert(alt.clone());
    alt
}

fn validate_choices(raw: RawChoices) -> Option<ChoicesSpec> {
    let question = clean_text(&raw.question, MAX_QUESTION_BYTES);
    if question.is_empty() || raw.options.len() < MIN_CHOICES || raw.options.len() > MAX_CHOICES {
        return None;
    }
    let mut options = Vec::with_capacity(raw.options.len());
    for opt in raw.options {
        let (label_raw, detail_raw) = match opt {
            RawChoiceOption::Plain(s) => (s, None),
            RawChoiceOption::Detailed(d) => (d.label, d.detail),
        };
        let label = clean_text(&label_raw, MAX_CHOICE_LABEL_BYTES);
        if label.is_empty() {
            return None;
        }
        let detail = detail_raw
            .as_deref()
            .map(|d| clean_text(d, MAX_CHOICE_DETAIL_BYTES))
            .filter(|d| !d.is_empty());
        options.push(ChoiceOption { label, detail });
    }
    Some(ChoicesSpec {
        question,
        multiple: raw.multiple,
        options,
    })
}

// ---------------------------------------------------------------------------
// Sorting, chart-to-table conversion, TSV copy, plain_text & citations
// ---------------------------------------------------------------------------

/// Returns row indices sorted according to `sort`, keeping numbers sorted as numbers.
pub(crate) fn sorted_row_indices(table: &TableSpec, sort: Option<(usize, SortDir)>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..table.rows.len()).collect();
    let Some((col, dir)) = sort else {
        return order;
    };
    if col >= table.columns.len() {
        return order;
    }
    order.sort_by(|&a, &b| {
        let ca = &table.rows[a][col];
        let cb = &table.rows[b][col];
        match (ca.is_empty, cb.is_empty) {
            (true, true) => return a.cmp(&b),
            (true, false) => return std::cmp::Ordering::Greater,
            (false, true) => return std::cmp::Ordering::Less,
            (false, false) => {}
        }
        let ord = match (ca.sort_num, cb.sort_num) {
            (Some(na), Some(nb)) => na.total_cmp(&nb),
            _ => ca.sort_text.cmp(&cb.sort_text),
        };
        let directed = match dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        };
        directed.then_with(|| a.cmp(&b))
    });
    order
}

/// Converts a chart into a table of its exact numbers (for the chart's Table view and TSV export).
pub(crate) fn chart_to_table(chart: &ChartSpec) -> TableSpec {
    let unit_suffix = chart
        .unit
        .as_deref()
        .map(|u| format!(" ({u})"))
        .unwrap_or_default();

    let (columns, rows) = match &chart.data {
        ChartData::Bar { labels, series, .. } | ChartData::Line { labels, series } => {
            let mut cols = vec![
                chart
                    .x_label
                    .clone()
                    .unwrap_or_else(|| "Category".to_owned()),
            ];
            for s in series {
                cols.push(format!("{}{}", s.name, unit_suffix));
            }
            let mut rows = Vec::with_capacity(labels.len());
            for (ix, label) in labels.iter().enumerate() {
                let mut row = Vec::with_capacity(cols.len());
                row.push(text_cell(label.clone()));
                for s in series {
                    row.push(number_cell(s.values[ix]));
                }
                rows.push(row);
            }
            (cols, rows)
        }
        ChartData::Pie { slices } => {
            let total: f64 = slices.iter().map(|s| s.value).sum();
            let val_col = chart
                .unit
                .as_deref()
                .map(|u| {
                    zn_ui_theme::tr_args(zn_i18n::MsgId::ChatWidgetValueWithUnit, &[("unit", u)])
                        .to_string()
                })
                .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::PluginViewValue).to_string());
            let cols = vec![
                zn_ui_theme::tr(zn_i18n::MsgId::ChatWidgetColCategory).to_string(),
                val_col,
                zn_ui_theme::tr(zn_i18n::MsgId::ChatWidgetColShare).to_string(),
            ];
            let rows = slices
                .iter()
                .map(|slice| {
                    let pct = if total > 0.0 {
                        (slice.value / total) * 100.0
                    } else {
                        0.0
                    };
                    let pct_str = format!("{pct:.1}%");
                    vec![
                        text_cell(slice.label.clone()),
                        number_cell(slice.value),
                        TableCell {
                            segments: vec![CellSegment::Text(pct_str.clone())],
                            sort_text: pct_str.to_ascii_lowercase(),
                            plain: pct_str,
                            sort_num: Some(pct),
                            is_empty: false,
                        },
                    ]
                })
                .collect();
            (cols, rows)
        }
        ChartData::Scatter { series } => {
            let x_col = chart.x_label.clone().unwrap_or_else(|| "X".to_owned());
            let y_col = match (&chart.y_label, &chart.unit) {
                (Some(y), Some(u)) if !y.contains(u.as_str()) => format!("{y} ({u})"),
                (Some(y), _) => y.clone(),
                (None, Some(u)) => format!("Y ({u})"),
                (None, None) => "Y".to_owned(),
            };
            let multi = series.len() > 1;
            let cols = if multi {
                vec![
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatWidgetColSeries).to_string(),
                    x_col,
                    y_col,
                ]
            } else {
                vec![x_col, y_col]
            };
            let mut rows = Vec::new();
            for s in series {
                for &(x, y) in &s.points {
                    let mut row = Vec::with_capacity(cols.len());
                    if multi {
                        row.push(text_cell(s.name.clone()));
                    }
                    row.push(number_cell(x));
                    row.push(number_cell(y));
                    rows.push(row);
                }
            }
            (cols, rows)
        }
    };

    let numeric_cols = detect_numeric_columns(columns.len(), &rows);
    TableSpec {
        title: chart.title.clone(),
        columns,
        rows,
        numeric_cols,
    }
}

fn text_cell(text: String) -> TableCell {
    let is_empty = text.is_empty();
    let sort_num = parse_sort_number(&text);
    let sort_text = text.to_ascii_lowercase();
    TableCell {
        segments: vec![CellSegment::Text(text.clone())],
        plain: text,
        sort_num,
        sort_text,
        is_empty,
    }
}

fn number_cell(n: f64) -> TableCell {
    let text = format_number(n);
    TableCell {
        segments: vec![CellSegment::Text(text.clone())],
        sort_text: text.to_ascii_lowercase(),
        plain: text,
        sort_num: Some(n),
        is_empty: false,
    }
}

/// Formats a table as tab-separated values suitable for pasting into Excel or Sheets.
pub(crate) fn table_to_tsv(
    table: &TableSpec,
    host: Option<&WidgetHost>,
    sort: Option<(usize, SortDir)>,
) -> String {
    let order = sorted_row_indices(table, sort);
    let mut lines = Vec::with_capacity(order.len() + 1);
    lines.push(
        table
            .columns
            .iter()
            .map(|c| tsv_field(c))
            .collect::<Vec<_>>()
            .join("\t"),
    );
    for row_idx in order {
        let row = &table.rows[row_idx];
        let cells: Vec<String> = row
            .iter()
            .map(|cell| {
                let text = cell_copy_text(cell, host);
                tsv_field(&text)
            })
            .collect();
        lines.push(cells.join("\t"));
    }
    lines.join("\n")
}

fn cell_copy_text(cell: &TableCell, host: Option<&WidgetHost>) -> String {
    let Some(host) = host else {
        return cell.plain.clone();
    };
    let mut out = String::new();
    for seg in &cell.segments {
        match seg {
            CellSegment::Text(t) => out.push_str(t),
            CellSegment::Citation { target, label } => {
                let uri = target.canonical_uri();
                let resolved = host
                    .trusted
                    .allows(target)
                    .then(|| host.previews.get(&uri))
                    .flatten()
                    .map(|p| sanitize_display_text(&p.short_label, 48, false));
                out.push_str(resolved.as_deref().unwrap_or(label));
            }
        }
    }
    out.trim().to_owned()
}

/// Escapes one TSV field so tabs/newlines cannot split cells and spreadsheet formulas stay inert.
fn tsv_field(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect();
    // Defuse spreadsheet formula injection (=, @, or +/- when not a valid number).
    let dangerous_prefix = cleaned.starts_with('=')
        || cleaned.starts_with('@')
        || ((cleaned.starts_with('+') || cleaned.starts_with('-'))
            && parse_sort_number(&cleaned).is_none());
    if dangerous_prefix {
        cleaned.insert(0, '\'');
    }
    if cleaned.contains('"') {
        format!("\"{}\"", cleaned.replace('"', "\"\""))
    } else {
        cleaned
    }
}

/// Formats any valid widget into readable plain text for copying.
pub(crate) fn to_plain_text(spec: &WidgetSpec) -> String {
    match spec {
        WidgetSpec::Papers(papers) => {
            let mut out = String::new();
            if !papers.title.is_empty() {
                out.push_str(&papers.title);
                out.push('\n');
            }
            for (idx, item) in papers.items.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str("- ");
                out.push_str(&item.target.canonical_uri());
                if let Some(note) = item.note.as_deref() {
                    out.push_str(": ");
                    out.push_str(note);
                }
            }
            out
        }
        WidgetSpec::Table(table) => table_to_tsv(table, None, None),
        WidgetSpec::Chart(chart) => {
            let mut out = chart.title.clone();
            if let Some(unit) = chart.unit.as_deref() {
                out.push_str(&format!(" ({unit})"));
            }
            out.push('\n');
            let table = chart_to_table(chart);
            out.push_str(&table_to_tsv(&table, None, None));
            out
        }
        WidgetSpec::Choices(choices) => {
            let mut out = choices.question.clone();
            for opt in &choices.options {
                out.push_str("\n- ");
                out.push_str(&opt.label);
                if let Some(detail) = opt.detail.as_deref() {
                    out.push_str(": ");
                    out.push_str(detail);
                }
            }
            out
        }
    }
}

/// Collects all unique canonical `cite:` addresses named in a widget.
pub(crate) fn collect_citations(spec: &WidgetSpec) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |uri: String| {
        if out.len() < MAX_WIDGET_CITATIONS && seen.insert(uri.clone()) {
            out.push(uri);
        }
    };

    match spec {
        WidgetSpec::Papers(papers) => {
            for item in &papers.items {
                push(item.target.canonical_uri());
                // Also request the bare paper URI so Zinc resolves title, authors and year.
                if item.target.locator.is_some() {
                    push(format!("cite:{}", item.target.item_key));
                }
            }
        }
        WidgetSpec::Table(table) => {
            for row in &table.rows {
                for cell in row {
                    for seg in &cell.segments {
                        if let CellSegment::Citation { target, .. } = seg {
                            push(target.canonical_uri());
                        }
                    }
                }
            }
        }
        WidgetSpec::Chart(_) | WidgetSpec::Choices(_) => {}
    }

    out
}

/// Formats the selected choices as visible plain text for the message box.
pub(crate) fn format_choices_reply(choices: &ChoicesSpec, picked: &[usize]) -> Option<String> {
    let labels: Vec<&str> = picked
        .iter()
        .copied()
        .filter_map(|ix| choices.options.get(ix).map(|o| o.label.as_str()))
        .collect();
    if labels.is_empty() {
        return None;
    }
    if labels.len() == 1 {
        Some(labels[0].to_owned())
    } else {
        Some(labels.join("; "))
    }
}
