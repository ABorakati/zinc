//! Universal Citation Picker ("SmartCite Anywhere") output formatters.
//!
//! Formats a selected citation cluster (with locators, prefixes, suffixes, and suppress-author
//! flags) into any of five portable output modes:
//! 1. [`UniversalCiteFormat::Formatted`] — CSL-formatted in-text citation (plain text + rich HTML)
//! 2. [`UniversalCiteFormat::Bibliography`] — CSL-formatted reference list entry (plain + HTML)
//! 3. [`UniversalCiteFormat::Latex`] — `\cite{k1,k2}` / `\cite[p. 12]{k}` (configurable command)
//! 4. [`UniversalCiteFormat::Pandoc`] — `[@k1, p. 12; -@k2]`
//! 5. [`UniversalCiteFormat::Scannable`] — `{Author, Year #key}` / `{prefix | Author, Year, p. 12 | suffix #key}`

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    html_to_plain_text,
};

/// Output mode selected in the Universal Floating Citation Picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UniversalCiteFormat {
    /// Formatted in-text citation through `citeproc-rs` (plain text + rich HTML).
    #[default]
    Formatted,
    /// Full formatted bibliography entry through `citeproc-rs` (plain text + rich HTML).
    Bibliography,
    /// LaTeX command such as `\cite{key1,key2}` or `\parencite[p. 12]{key}`.
    Latex,
    /// Pandoc / Markdown citation syntax such as `[@key1, p. 12; -@key2]`.
    Pandoc,
    /// Scannable citation marker such as `{Author, Year #key}` for RTF / Markdown scanning.
    Scannable,
}

impl UniversalCiteFormat {
    /// All supported output modes in segmented-control order (`Alt+1` through `Alt+5`).
    pub const ALL: [Self; 5] = [
        Self::Formatted,
        Self::Bibliography,
        Self::Latex,
        Self::Pandoc,
        Self::Scannable,
    ];

    /// Stable serialized identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Formatted => "formatted",
            Self::Bibliography => "bibliography",
            Self::Latex => "latex",
            Self::Pandoc => "pandoc",
            Self::Scannable => "scannable",
        }
    }

    /// Parse a serialized format identifier (case-insensitive).
    pub fn from_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "formatted" | "citation" | "in-text" | "intext" => Some(Self::Formatted),
            "bibliography" | "bib" | "reference" => Some(Self::Bibliography),
            "latex" | "tex" | "biblatex" => Some(Self::Latex),
            "pandoc" | "markdown" | "md" => Some(Self::Pandoc),
            "scannable" | "rtf" | "marker" => Some(Self::Scannable),
            _ => None,
        }
    }

    /// Concise UI label for segmented pills and settings controls.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Formatted => "Formatted",
            Self::Bibliography => "Bibliography",
            Self::Latex => "LaTeX",
            Self::Pandoc => "Pandoc",
            Self::Scannable => "Scannable",
        }
    }

    /// Primary button label for the floating citation picker.
    pub const fn copy_button_label(self) -> &'static str {
        match self {
            Self::Formatted => "Copy Citation",
            Self::Bibliography => "Copy Bibliography",
            Self::Latex => "Copy LaTeX",
            Self::Pandoc => "Copy Pandoc",
            Self::Scannable => "Copy Marker",
        }
    }

    /// Short syntax hint displayed in Settings and tooltips.
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Formatted => "In-text citation (plain + rich HTML)",
            Self::Bibliography => "Full reference entry (plain + rich HTML)",
            Self::Latex => "\\cite{key} / \\cite[p. 12]{key}",
            Self::Pandoc => "[@key, p. 12; -@key2]",
            Self::Scannable => "{Author, Year #key}",
        }
    }

    /// 1-based digit (`'1'`..`'5'`) for `Alt+1..5` shortcuts.
    pub const fn shortcut_digit(self) -> char {
        match self {
            Self::Formatted => '1',
            Self::Bibliography => '2',
            Self::Latex => '3',
            Self::Pandoc => '4',
            Self::Scannable => '5',
        }
    }

    /// Look up by 1-based digit (`1..=5`).
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Formatted),
            1 => Some(Self::Bibliography),
            2 => Some(Self::Latex),
            3 => Some(Self::Pandoc),
            4 => Some(Self::Scannable),
            _ => None,
        }
    }

    /// Advance to the next output mode (wrapping around).
    pub const fn next(self) -> Self {
        match self {
            Self::Formatted => Self::Bibliography,
            Self::Bibliography => Self::Latex,
            Self::Latex => Self::Pandoc,
            Self::Pandoc => Self::Scannable,
            Self::Scannable => Self::Formatted,
        }
    }

    /// Move to the previous output mode (wrapping around).
    pub const fn prev(self) -> Self {
        match self {
            Self::Formatted => Self::Scannable,
            Self::Bibliography => Self::Formatted,
            Self::Latex => Self::Bibliography,
            Self::Pandoc => Self::Latex,
            Self::Scannable => Self::Pandoc,
        }
    }
}

/// Supported LaTeX citation commands offered as presets in Settings.
pub const LATEX_CITE_COMMANDS: &[&str] = &["\\cite", "\\parencite", "\\textcite", "\\autocite"];

/// One item in a citation cluster passed to the universal formatter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UniversalCiteItem {
    /// Zinc library item key (used as the CSL item id).
    pub id: String,
    /// Citation key (e.g. `smith2020`). Falls back to `id` if empty.
    #[serde(default)]
    pub citekey: String,
    /// Short author label (e.g. `Smith`, `Smith & Jones`, `Smith et al.`).
    #[serde(default)]
    pub author: String,
    /// Publication year string (e.g. `2024`).
    #[serde(default)]
    pub year: String,
    /// Optional locator value (e.g. `12`, `12-15`, `p. 12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// Optional CSL locator label (e.g. `page`, `chapter`, `section`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional text prepended before the citation (e.g. `see`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Optional text appended after the citation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    /// Omit the author name (e.g. `(2024)` or `[-@smith2024]`).
    #[serde(default)]
    pub suppress_author: bool,
    /// Emit author only when supported by the style.
    #[serde(default)]
    pub author_only: bool,
}

impl UniversalCiteItem {
    /// Effective citation key (prefers `citekey`, falls back to `id`).
    pub fn effective_citekey(&self) -> &str {
        let trimmed = self.citekey.trim();
        if !trimmed.is_empty() {
            trimmed
        } else {
            self.id.trim()
        }
    }

    fn to_cite_cluster_item(&self) -> CiteClusterItem {
        let locator = non_empty_trimmed(self.locator.as_deref());
        let label = if locator.is_some() {
            non_empty_trimmed(self.label.as_deref()).or_else(|| Some("page".to_owned()))
        } else {
            None
        };
        CiteClusterItem {
            id: self.id.clone(),
            locator,
            label,
            prefix: non_empty_trimmed(self.prefix.as_deref()),
            suffix: non_empty_trimmed(self.suffix.as_deref()),
            suppress_author: self.suppress_author,
            author_only: self.author_only,
        }
    }
}

/// Options controlling how a universal citation cluster is formatted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniversalCiteOptions {
    pub format: UniversalCiteFormat,
    pub style_id: String,
    pub locale: Option<String>,
    pub latex_command: String,
}

impl Default for UniversalCiteOptions {
    fn default() -> Self {
        Self {
            format: UniversalCiteFormat::Formatted,
            style_id: "apa".to_owned(),
            locale: None,
            latex_command: "\\cite".to_owned(),
        }
    }
}

/// Formatted clipboard payload ready for plain-text and rich-HTML clipboard copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniversalCiteOutput {
    /// Plain-text representation (always populated).
    pub plain: String,
    /// Optional rich-HTML representation (populated for `Formatted` and `Bibliography`).
    pub html: Option<String>,
}

fn non_empty_trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Normalize a user-supplied LaTeX cite command (ensuring a leading `\` and defaulting to `\cite`).
pub fn normalize_latex_command(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "\\cite".to_owned();
    }
    let stripped = trimmed.trim_start_matches('\\');
    let valid: String = stripped
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || *c == '*')
        .collect();
    if valid.is_empty() {
        "\\cite".to_owned()
    } else {
        format!("\\{valid}")
    }
}

/// Format a CSL locator + label into compact human-readable form (e.g. `p. 12`, `pp. 12-15`, `ch. 3`).
pub fn format_locator_short(label: Option<&str>, locator: &str) -> String {
    let loc = locator.trim();
    if loc.is_empty() {
        return String::new();
    }
    // If the user already typed a locator prefix (e.g. "p. 12", "pp. 4-6", "ch. 3", "§4"), keep it.
    let lower = loc.to_ascii_lowercase();
    const KNOWN_PREFIXES: &[&str] = &[
        "p.", "pp.", "p ", "pp ", "ch.", "chap.", "sec.", "fig.", "vol.", "no.", "para.", "l.",
        "ll.", "fol.", "pt.", "op.", "s.v.", "v.", "§", "¶",
    ];
    if KNOWN_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return loc.to_owned();
    }

    let is_plural = loc.contains('-') || loc.contains('–') || loc.contains(',');
    let label_lower = label.map(str::trim).unwrap_or("page").to_ascii_lowercase();
    let prefix = match label_lower.as_str() {
        "" | "page" => {
            if is_plural {
                "pp."
            } else {
                "p."
            }
        }
        "chapter" => "ch.",
        "section" => "sec.",
        "figure" => "fig.",
        "volume" => "vol.",
        "issue" => "no.",
        "paragraph" => "para.",
        "line" => {
            if is_plural {
                "ll."
            } else {
                "l."
            }
        }
        "folio" => "fol.",
        "part" => "pt.",
        "book" => "bk.",
        "column" => "col.",
        "note" => "n.",
        "opus" => "op.",
        "sub-verbo" => "s.v.",
        "verse" => "v.",
        other => other,
    };
    format!("{prefix} {loc}")
}

/// Format a citation cluster as a LaTeX command (`\cite{k1,k2}`, `\cite[p. 12]{k}`, etc.).
pub fn format_latex_cluster(items: &[UniversalCiteItem], command: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let cmd = normalize_latex_command(command);
    let any_affixes = items.iter().any(|it| {
        non_empty_trimmed(it.locator.as_deref()).is_some()
            || non_empty_trimmed(it.prefix.as_deref()).is_some()
            || non_empty_trimmed(it.suffix.as_deref()).is_some()
    });

    if !any_affixes {
        let keys: Vec<&str> = items
            .iter()
            .map(UniversalCiteItem::effective_citekey)
            .filter(|k| !k.is_empty())
            .collect();
        return format!("{cmd}{{{}}}", keys.join(","));
    }

    if items.len() == 1 {
        let it = &items[0];
        let key = it.effective_citekey();
        let pre = non_empty_trimmed(it.prefix.as_deref());
        let post = combine_locator_and_suffix(
            it.label.as_deref(),
            it.locator.as_deref(),
            it.suffix.as_deref(),
        );
        return match (pre, post) {
            (Some(pre), Some(post)) => format!("{cmd}[{pre}][{post}]{{{key}}}"),
            (Some(pre), None) => format!("{cmd}[{pre}][]{{{key}}}"),
            (None, Some(post)) => format!("{cmd}[{post}]{{{key}}}"),
            (None, None) => format!("{cmd}{{{key}}}"),
        };
    }

    // Multi-citation with per-item affixes: use BibLaTeX plural multi-cite form
    // (`\cites`, `\parencites`, `\textcites`, `\autocites`) when standard, else append `s`.
    let plural_cmd = if cmd.ends_with('s') {
        cmd.clone()
    } else if let Some(base) = cmd.strip_suffix('*') {
        format!("{base}s*")
    } else {
        format!("{cmd}s")
    };
    let mut out = plural_cmd;
    for it in items {
        let key = it.effective_citekey();
        let pre = non_empty_trimmed(it.prefix.as_deref());
        let post = combine_locator_and_suffix(
            it.label.as_deref(),
            it.locator.as_deref(),
            it.suffix.as_deref(),
        );
        match (pre, post) {
            (Some(pre), Some(post)) => out.push_str(&format!("[{pre}][{post}]{{{key}}}")),
            (Some(pre), None) => out.push_str(&format!("[{pre}][]{{{key}}}")),
            (None, Some(post)) => out.push_str(&format!("[{post}]{{{key}}}")),
            (None, None) => out.push_str(&format!("{{{key}}}")),
        }
    }
    out
}

/// Format a citation cluster in Pandoc / Markdown syntax (`[@key1, p. 12; -@key2]`).
pub fn format_pandoc_cluster(items: &[UniversalCiteItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = items
        .iter()
        .map(|it| {
            let mut seg = String::new();
            if let Some(pre) = non_empty_trimmed(it.prefix.as_deref()) {
                seg.push_str(&pre);
                seg.push(' ');
            }
            if it.suppress_author {
                seg.push('-');
            }
            seg.push('@');
            seg.push_str(it.effective_citekey());
            if let Some(loc) = non_empty_trimmed(it.locator.as_deref()) {
                let formatted_loc = format_locator_short(it.label.as_deref(), &loc);
                if !formatted_loc.is_empty() {
                    seg.push_str(", ");
                    seg.push_str(&formatted_loc);
                }
            }
            if let Some(suf) = non_empty_trimmed(it.suffix.as_deref()) {
                if !suf.starts_with(',') && !suf.starts_with(';') && !suf.starts_with('.') {
                    seg.push(' ');
                }
                seg.push_str(&suf);
            }
            seg
        })
        .collect();
    format!("[{}]", parts.join("; "))
}

/// Format a citation cluster as a scannable RTF / Markdown marker:
/// `{Author, Year #key}` or `{prefix | Author, Year, p. 12 | suffix #key}`.
pub fn format_scannable_cluster(items: &[UniversalCiteItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = items
        .iter()
        .map(|it| {
            let author_raw = it.author.trim();
            let year_raw = it.year.trim();
            let mut core = String::new();
            if !author_raw.is_empty() {
                if it.suppress_author {
                    core.push('-');
                }
                core.push_str(author_raw);
                if !year_raw.is_empty() {
                    core.push_str(", ");
                    core.push_str(year_raw);
                }
            } else if !year_raw.is_empty() {
                if it.suppress_author {
                    core.push('-');
                }
                core.push_str(year_raw);
            }
            if let Some(loc) = non_empty_trimmed(it.locator.as_deref()) {
                let loc_short = format_locator_short(it.label.as_deref(), &loc);
                if !loc_short.is_empty() {
                    if !core.is_empty() {
                        core.push_str(", ");
                    }
                    core.push_str(&loc_short);
                }
            }

            let pre = non_empty_trimmed(it.prefix.as_deref());
            let suf = non_empty_trimmed(it.suffix.as_deref());
            let key = it.effective_citekey();

            let mut seg = String::new();
            match (pre, suf) {
                (Some(p), Some(s)) => {
                    seg.push_str(&p);
                    seg.push_str(" | ");
                    seg.push_str(&core);
                    seg.push_str(" | ");
                    seg.push_str(&s);
                }
                (Some(p), None) => {
                    seg.push_str(&p);
                    seg.push_str(" | ");
                    seg.push_str(&core);
                }
                (None, Some(s)) => {
                    seg.push_str(&core);
                    seg.push_str(" | ");
                    seg.push_str(&s);
                }
                (None, None) => {
                    seg.push_str(&core);
                }
            }
            if !key.is_empty() {
                if !seg.is_empty() {
                    seg.push(' ');
                }
                seg.push('#');
                seg.push_str(key);
            }
            seg
        })
        .collect();
    format!("{{{}}}", parts.join("; "))
}

fn combine_locator_and_suffix(
    label: Option<&str>,
    locator: Option<&str>,
    suffix: Option<&str>,
) -> Option<String> {
    let loc = non_empty_trimmed(locator)
        .map(|l| format_locator_short(label, &l))
        .filter(|l| !l.is_empty());
    let suf = non_empty_trimmed(suffix);
    match (loc, suf) {
        (Some(l), Some(s)) => {
            if s.starts_with(',') || s.starts_with(';') || s.starts_with('.') {
                Some(format!("{l}{s}"))
            } else {
                Some(format!("{l} {s}"))
            }
        }
        (Some(l), None) => Some(l),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

impl CiteRuntime {
    /// Format a citation cluster in any [`UniversalCiteFormat`].
    ///
    /// - For [`UniversalCiteFormat::Formatted`] and [`UniversalCiteFormat::Bibliography`], runs
    ///   through `citeproc-rs` and returns both plain text and rich HTML suitable for pasting into
    ///   Google Docs, Notion, Word, Apple Pages, or email.
    /// - For `LaTeX`, `Pandoc`, and `Scannable`, formats synchronously without invoking CSL.
    pub fn format_universal_cluster(
        &self,
        items_json: &[Value],
        cluster_items: &[UniversalCiteItem],
        opts: &UniversalCiteOptions,
    ) -> Result<UniversalCiteOutput> {
        if cluster_items.is_empty() {
            return Err(anyhow!("cannot format an empty citation cluster"));
        }
        match opts.format {
            UniversalCiteFormat::Latex => Ok(UniversalCiteOutput {
                plain: format_latex_cluster(cluster_items, &opts.latex_command),
                html: None,
            }),
            UniversalCiteFormat::Pandoc => Ok(UniversalCiteOutput {
                plain: format_pandoc_cluster(cluster_items),
                html: None,
            }),
            UniversalCiteFormat::Scannable => Ok(UniversalCiteOutput {
                plain: format_scannable_cluster(cluster_items),
                html: None,
            }),
            UniversalCiteFormat::Formatted => {
                let cluster = CiteCluster {
                    id: "universal-1".to_owned(),
                    items: cluster_items
                        .iter()
                        .map(UniversalCiteItem::to_cite_cluster_item)
                        .collect(),
                    note_index: None,
                    unsorted: false,
                };
                let html_key = CiteSessionKey::new(
                    "universal-picker",
                    &opts.style_id,
                    opts.locale.as_deref(),
                    CiteOutputFormat::Html,
                );
                let text_key = CiteSessionKey::new(
                    "universal-picker",
                    &opts.style_id,
                    opts.locale.as_deref(),
                    CiteOutputFormat::Text,
                );
                let html_res = self.format_document_once(
                    &html_key,
                    CiteRuntimeEngine::CiteprocRs,
                    items_json,
                    std::slice::from_ref(&cluster),
                    &[],
                    false,
                )?;
                let text_res = self.format_document_once(
                    &text_key,
                    CiteRuntimeEngine::CiteprocRs,
                    items_json,
                    std::slice::from_ref(&cluster),
                    &[],
                    false,
                )?;
                let html = html_res
                    .citations
                    .as_deref()
                    .and_then(|c| c.first())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let plain = text_res
                    .citations
                    .as_deref()
                    .and_then(|c| c.first())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .or_else(|| html.as_deref().map(|h| html_to_plain_text(h).trim().to_owned()))
                    .unwrap_or_default();
                Ok(UniversalCiteOutput { plain, html })
            }
            UniversalCiteFormat::Bibliography => {
                let item_ids: Vec<String> = cluster_items.iter().map(|i| i.id.clone()).collect();
                let cluster = CiteCluster::from_ids("universal-bib-1", &item_ids);
                let html_key = CiteSessionKey::new(
                    "universal-picker-bib",
                    &opts.style_id,
                    opts.locale.as_deref(),
                    CiteOutputFormat::Html,
                );
                let text_key = CiteSessionKey::new(
                    "universal-picker-bib",
                    &opts.style_id,
                    opts.locale.as_deref(),
                    CiteOutputFormat::Text,
                );
                let html_res = self.format_document_once(
                    &html_key,
                    CiteRuntimeEngine::CiteprocRs,
                    items_json,
                    std::slice::from_ref(&cluster),
                    &[],
                    true,
                )?;
                let text_res = self.format_document_once(
                    &text_key,
                    CiteRuntimeEngine::CiteprocRs,
                    items_json,
                    std::slice::from_ref(&cluster),
                    &[],
                    true,
                )?;
                let html = html_res
                    .bibliography
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let plain = text_res
                    .bibliography
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .or_else(|| html.as_deref().map(|h| html_to_plain_text(h).trim().to_owned()))
                    .unwrap_or_default();
                Ok(UniversalCiteOutput { plain, html })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_items_json() -> Vec<Value> {
        vec![
            json!({
                "key": "ITEM1",
                "itemType": "journalArticle",
                "title": "Enhanced recovery after liver surgery",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
                ],
                "publicationTitle": "The Lancet",
                "volume": "401",
                "issue": "10378",
                "pages": "712-724",
                "date": "2023"
            }),
            json!({
                "key": "ITEM2",
                "itemType": "journalArticle",
                "title": "Machine learning in clinical decision support",
                "creators": [
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" },
                    { "creatorType": "author", "firstName": "Maria", "lastName": "Garcia" }
                ],
                "publicationTitle": "Nature Medicine",
                "volume": "30",
                "pages": "110-120",
                "date": "2024"
            }),
        ]
    }

    #[test]
    fn latex_formatter_handles_single_multi_locator_prefix_and_commands() {
        let a = UniversalCiteItem {
            id: "ITEM1".into(),
            citekey: "smith2023".into(),
            author: "Smith".into(),
            year: "2023".into(),
            ..Default::default()
        };
        let b = UniversalCiteItem {
            id: "ITEM2".into(),
            citekey: "jones2024".into(),
            author: "Jones & Garcia".into(),
            year: "2024".into(),
            ..Default::default()
        };

        assert_eq!(format_latex_cluster(&[a.clone()], "\\cite"), "\\cite{smith2023}");
        assert_eq!(
            format_latex_cluster(&[a.clone(), b.clone()], "parencite"),
            "\\parencite{smith2023,jones2024}"
        );

        let mut a_loc = a.clone();
        a_loc.locator = Some("4".into());
        assert_eq!(
            format_latex_cluster(&[a_loc.clone()], "\\cite"),
            "\\cite[p. 4]{smith2023}"
        );

        a_loc.prefix = Some("see".into());
        assert_eq!(
            format_latex_cluster(&[a_loc.clone()], "\\autocite"),
            "\\autocite[see][p. 4]{smith2023}"
        );

        let mut b_ch = b.clone();
        b_ch.locator = Some("3".into());
        b_ch.label = Some("chapter".into());
        assert_eq!(
            format_latex_cluster(&[a_loc, b_ch], "\\parencite"),
            "\\parencites[see][p. 4]{smith2023}[ch. 3]{jones2024}"
        );
    }

    #[test]
    fn pandoc_formatter_handles_locators_prefix_suffix_and_suppress_author() {
        let a = UniversalCiteItem {
            id: "ITEM1".into(),
            citekey: "smith2023".into(),
            author: "Smith".into(),
            year: "2023".into(),
            locator: Some("12".into()),
            prefix: Some("see".into()),
            ..Default::default()
        };
        let b = UniversalCiteItem {
            id: "ITEM2".into(),
            citekey: "jones2024".into(),
            author: "Jones".into(),
            year: "2024".into(),
            suppress_author: true,
            suffix: Some("and references therein".into()),
            ..Default::default()
        };

        assert_eq!(
            format_pandoc_cluster(&[a, b]),
            "[see @smith2023, p. 12; -@jones2024 and references therein]"
        );
    }

    #[test]
    fn scannable_formatter_handles_plain_and_affixed_markers() {
        let simple = UniversalCiteItem {
            id: "ITEM1".into(),
            citekey: "smith2023".into(),
            author: "Smith".into(),
            year: "2023".into(),
            ..Default::default()
        };
        assert_eq!(
            format_scannable_cluster(&[simple]),
            "{Smith, 2023 #smith2023}"
        );

        let rich = UniversalCiteItem {
            id: "ITEM1".into(),
            citekey: "smith2023".into(),
            author: "Smith".into(),
            year: "2023".into(),
            locator: Some("12-15".into()),
            prefix: Some("see".into()),
            suffix: Some("for details".into()),
            ..Default::default()
        };
        assert_eq!(
            format_scannable_cluster(&[rich]),
            "{see | Smith, 2023, pp. 12-15 | for details #smith2023}"
        );
    }

    #[test]
    fn citeproc_rs_universal_formatted_and_bibliography_produce_plain_and_html() {
        let rt = CiteRuntime::new();
        let items = sample_items_json();
        let cluster = vec![
            UniversalCiteItem {
                id: "ITEM1".into(),
                citekey: "smith2023".into(),
                author: "Smith".into(),
                year: "2023".into(),
                locator: Some("715".into()),
                prefix: Some("see ".into()),
                ..Default::default()
            },
            UniversalCiteItem {
                id: "ITEM2".into(),
                citekey: "jones2024".into(),
                author: "Jones & Garcia".into(),
                year: "2024".into(),
                suppress_author: true,
                ..Default::default()
            },
        ];

        let formatted = rt
            .format_universal_cluster(
                &items,
                &cluster,
                &UniversalCiteOptions {
                    format: UniversalCiteFormat::Formatted,
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    latex_command: "\\cite".into(),
                },
            )
            .expect("format universal citation");
        assert!(
            formatted.plain.contains("Smith") && formatted.plain.contains("715"),
            "unexpected formatted plain: {}",
            formatted.plain
        );
        assert!(
            formatted.plain.contains("2024") && !formatted.plain.contains("Jones"),
            "suppress_author should omit Jones: {}",
            formatted.plain
        );
        assert!(formatted.html.as_deref().is_some_and(|h| !h.is_empty()));

        let bib = rt
            .format_universal_cluster(
                &items,
                &cluster,
                &UniversalCiteOptions {
                    format: UniversalCiteFormat::Bibliography,
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    latex_command: "\\cite".into(),
                },
            )
            .expect("format universal bibliography");
        assert!(
            bib.plain.contains("Enhanced recovery after liver surgery"),
            "unexpected bib plain: {}",
            bib.plain
        );
        assert!(
            bib.html
                .as_deref()
                .is_some_and(|h| h.contains("<i>") || h.contains("The Lancet")),
            "expected rich HTML bibliography: {:?}",
            bib.html
        );
    }

    #[test]
    fn universal_format_enum_cycles_and_normalizes_commands() {
        assert_eq!(UniversalCiteFormat::ALL.len(), 5);
        for (i, fmt) in UniversalCiteFormat::ALL.iter().copied().enumerate() {
            assert_eq!(UniversalCiteFormat::from_index(i), Some(fmt));
            assert_eq!(UniversalCiteFormat::from_id(fmt.id()), Some(fmt));
            assert_eq!(fmt.next().prev(), fmt);
        }
        assert_eq!(normalize_latex_command("parencite"), "\\parencite");
        assert_eq!(normalize_latex_command("  \\textcite  "), "\\textcite");
        assert_eq!(normalize_latex_command(""), "\\cite");
        assert_eq!(format_locator_short(Some("page"), "12"), "p. 12");
        assert_eq!(format_locator_short(Some("page"), "12-15"), "pp. 12-15");
        assert_eq!(format_locator_short(Some("chapter"), "4"), "ch. 4");
        assert_eq!(format_locator_short(Some("page"), "p. 7"), "p. 7");
    }
}
