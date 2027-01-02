//! Universal Citation Picker ("SmartCite Anywhere") output formatters.
//!
//! Formats a selected citation cluster (with locators, prefixes, suffixes, and suppress-author
//! flags) into any of five portable output modes:
//! 1. [`UniversalCiteFormat::PlainText`] — CSL-formatted in-text citation (plain text only, default)
//! 2. [`UniversalCiteFormat::Formatted`] — CSL-formatted in-text citation (rich HTML + `#zn-cite:` Refresh anchor + plain text)
//! 3. [`UniversalCiteFormat::Bibliography`] — CSL-formatted reference list entry (plain + HTML)
//! 4. [`UniversalCiteFormat::Latex`] — `\cite{k1,k2}` / `\cite[p. 12]{k}` (configurable command)
//! 5. [`UniversalCiteFormat::Pandoc`] — `[@k1, p. 12; -@k2]`
//! 6. [`UniversalCiteFormat::Scannable`] — `{Author, Year #key}` / `{prefix | Author, Year, p. 12 | suffix #key}`
//! 7. [`UniversalCiteFormat::CitationKey`] — `k1,k2`, to paste into an existing `\cite{}`

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use zn_cite_format::{
    CiteCluster, CiteClusterItem, CiteFormatter, CiteOutputFormat, CiteRuntimeEngine, FormatRequest, html_to_plain_text,
};

/// Output mode selected in the Universal Floating Citation Picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UniversalCiteFormat {
    /// Formatted in-text citation through `citeproc-rs` as clean plain text only (no HTML/links).
    #[default]
    #[serde(rename = "plain", alias = "plaintext")]
    PlainText,
    /// Formatted in-text citation through `citeproc-rs` (rich HTML with `#zn-cite:` anchor + plain text).
    Formatted,
    /// Full formatted bibliography entry through `citeproc-rs` (plain text + rich HTML).
    Bibliography,
    /// LaTeX command such as `\cite{key1,key2}` or `\parencite[p. 12]{key}`.
    Latex,
    /// Pandoc / Markdown citation syntax such as `[@key1, p. 12; -@key2]`.
    Pandoc,
    /// Scannable citation marker such as `{Author, Year #key}` for RTF / Markdown scanning.
    Scannable,
    /// The citation keys alone, such as `key1,key2`, to paste into an existing `\cite{}`.
    #[serde(rename = "citation-key")]
    CitationKey,
}

impl UniversalCiteFormat {
    /// All supported output modes in segmented-control order (`Alt+1` through `Alt+7`).
    pub const ALL: [Self; 7] = [
        Self::PlainText,
        Self::Formatted,
        Self::Bibliography,
        Self::Latex,
        Self::Pandoc,
        Self::Scannable,
        Self::CitationKey,
    ];

    /// Whether the citation style changes what is copied. The other formats only name the item, and
    /// the style is chosen where they are turned into citations.
    pub const fn uses_style(self) -> bool {
        matches!(self, Self::PlainText | Self::Formatted | Self::Bibliography)
    }

    /// Whether page, prefix, suffix and a left-out author end up in what is copied.
    pub const fn uses_details(self) -> bool {
        !matches!(self, Self::CitationKey)
    }

    /// Stable serialized identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::PlainText => "plain",
            Self::Formatted => "formatted",
            Self::Bibliography => "bibliography",
            Self::Latex => "latex",
            Self::Pandoc => "pandoc",
            Self::Scannable => "scannable",
            Self::CitationKey => "citation-key",
        }
    }

    /// Parse a serialized format identifier (case-insensitive).
    pub fn from_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "plain" | "plaintext" | "plain-text" | "plain_text" | "text" => Some(Self::PlainText),
            "formatted" | "rich" | "citation" | "in-text" | "intext" => Some(Self::Formatted),
            "bibliography" | "bib" | "reference" => Some(Self::Bibliography),
            "latex" | "tex" | "biblatex" => Some(Self::Latex),
            "pandoc" | "markdown" | "md" => Some(Self::Pandoc),
            "scannable" | "rtf" | "marker" => Some(Self::Scannable),
            "citation-key" | "citekey" | "key" => Some(Self::CitationKey),
            _ => None,
        }
    }

    /// Concise UI label for segmented pills and settings controls.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PlainText => "Plain Text",
            Self::Formatted => "Rich Citation",
            Self::Bibliography => "Bibliography",
            Self::Latex => "LaTeX",
            Self::Pandoc => "Pandoc",
            Self::Scannable => "Scannable",
            Self::CitationKey => "Citation Key",
        }
    }

    /// Primary button label for the floating citation picker.
    pub const fn copy_button_label(self) -> &'static str {
        match self {
            Self::PlainText => "Copy Citation",
            Self::Formatted => "Copy Rich Citation",
            Self::Bibliography => "Copy Bibliography",
            Self::Latex => "Copy LaTeX",
            Self::Pandoc => "Copy Pandoc",
            Self::Scannable => "Copy Marker",
            Self::CitationKey => "Copy Citation Key",
        }
    }

    /// Short syntax hint displayed in Settings and tooltips.
    pub const fn hint(self) -> &'static str {
        match self {
            Self::PlainText => "In-text citation (plain text only, no links or HTML)",
            Self::Formatted => "In-text citation (rich HTML + Refresh anchor)",
            Self::Bibliography => "Full reference entry (plain + rich HTML)",
            Self::Latex => "\\cite{key} / \\cite[p. 12]{key}",
            Self::Pandoc => "[@key, p. 12; -@key2]",
            Self::Scannable => "{Author, Year #key}",
            Self::CitationKey => "key1,key2",
        }
    }

    /// 1-based digit (`'1'`..`'7'`) for `Alt+1..7` shortcuts.
    pub const fn shortcut_digit(self) -> char {
        match self {
            Self::PlainText => '1',
            Self::Formatted => '2',
            Self::Bibliography => '3',
            Self::Latex => '4',
            Self::Pandoc => '5',
            Self::Scannable => '6',
            Self::CitationKey => '7',
        }
    }

    /// Look up by 0-based index (`0..=6`).
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::PlainText),
            1 => Some(Self::Formatted),
            2 => Some(Self::Bibliography),
            3 => Some(Self::Latex),
            4 => Some(Self::Pandoc),
            5 => Some(Self::Scannable),
            6 => Some(Self::CitationKey),
            _ => None,
        }
    }

    /// Advance to the next output mode (wrapping around).
    pub const fn next(self) -> Self {
        match self {
            Self::PlainText => Self::Formatted,
            Self::Formatted => Self::Bibliography,
            Self::Bibliography => Self::Latex,
            Self::Latex => Self::Pandoc,
            Self::Pandoc => Self::Scannable,
            Self::Scannable => Self::CitationKey,
            Self::CitationKey => Self::PlainText,
        }
    }

    /// Move to the previous output mode (wrapping around).
    pub const fn prev(self) -> Self {
        match self {
            Self::PlainText => Self::CitationKey,
            Self::Formatted => Self::PlainText,
            Self::Bibliography => Self::Formatted,
            Self::Latex => Self::Bibliography,
            Self::Pandoc => Self::Latex,
            Self::Scannable => Self::Pandoc,
            Self::CitationKey => Self::Scannable,
        }
    }
}

/// A writing app and the format its documents take, matched on the names the operating system
/// gives the app: the program name without `.exe` on Windows, the bundle id on macOS, and the
/// window class on X11 (all lower case).
struct WritingApp {
    name: &'static str,
    ids: &'static [&'static str],
    format: UniversalCiteFormat,
}

const fn app(
    name: &'static str,
    format: UniversalCiteFormat,
    ids: &'static [&'static str],
) -> WritingApp {
    WritingApp { name, ids, format }
}

/// The format the picker starts with for each known app. Editors that hold both Markdown and
/// LaTeX (VS Code, Vim, Emacs) are left out: the last format picked is the better guess there.
#[rustfmt::skip]
const WRITING_APPS: &[WritingApp] = {
    use UniversalCiteFormat::{Formatted, Latex, Pandoc};
    &[
        // Markdown
        app("Obsidian", Pandoc, &["obsidian", "md.obsidian"]),
        app("Typora", Pandoc, &["typora", "abnerworks.typora"]),
        app("Zettlr", Pandoc, &["zettlr", "com.zettlr.app"]),
        app("MarkText", Pandoc, &["marktext", "com.github.marktext.marktext"]),
        app("Logseq", Pandoc, &["logseq", "com.electron.logseq"]),
        app("Joplin", Pandoc, &["joplin", "net.cozic.joplin-desktop"]),
        app("ghostwriter", Pandoc, &["ghostwriter", "org.kde.ghostwriter"]),
        app("iA Writer", Pandoc, &["iawriter", "pro.writer.mac"]),
        app("RStudio", Pandoc, &["rstudio", "com.rstudio.desktop"]),
        // LaTeX
        app("TeXstudio", Latex, &["texstudio"]),
        app("Texmaker", Latex, &["texmaker"]),
        app("TeXworks", Latex, &["texworks", "org.tug.texworks"]),
        app("TeXShop", Latex, &["texshop"]),
        app("Texifier", Latex, &["com.vallettaventures.texpadm"]),
        app("WinEdt", Latex, &["winedt"]),
        app("Kile", Latex, &["kile", "org.kde.kile"]),
        app("Setzer", Latex, &["setzer", "org.cvfosammmm.setzer"]),
        // Word processors and office apps
        app("Word", Formatted, &["winword", "com.microsoft.word"]),
        app("PowerPoint", Formatted, &["powerpnt", "com.microsoft.powerpoint"]),
        app("LibreOffice", Formatted, &[
            "soffice", "soffice.bin", "libreoffice", "libreoffice-writer", "libreoffice-impress",
            "org.libreoffice.script",
        ]),
        app("ONLYOFFICE", Formatted, &["desktopeditors", "asc.onlyoffice.editors"]),
        app("WordCraft", Formatted, &["wordcraft"]),
        app("DeckCraft", Formatted, &["deckcraft"]),
        app("Pages", Formatted, &["com.apple.iwork.pages"]),
        app("Notion", Formatted, &["notion", "notion.id"]),
        // Mail
        app("Outlook", Formatted, &["outlook", "olk", "com.microsoft.outlook"]),
        app("Thunderbird", Formatted, &["thunderbird", "org.mozilla.thunderbird"]),
        app("Mail", Formatted, &["com.apple.mail"]),
        app("Evolution", Formatted, &["evolution", "org.gnome.evolution"]),
        // Browsers (Google Docs, Word for the web, webmail)
        app("Chrome", Formatted, &["chrome", "google-chrome", "com.google.chrome"]),
        app("Chromium", Formatted, &["chromium", "chromium-browser", "org.chromium.chromium"]),
        app("Edge", Formatted, &["msedge", "microsoft-edge", "com.microsoft.edgemac"]),
        app("Firefox", Formatted, &["firefox", "org.mozilla.firefox"]),
        app("Safari", Formatted, &["com.apple.safari"]),
        app("Brave", Formatted, &["brave", "brave-browser", "com.brave.browser"]),
        app("Opera", Formatted, &["opera", "com.operasoftware.opera"]),
        app("Vivaldi", Formatted, &["vivaldi", "vivaldi-stable", "com.vivaldi.vivaldi"]),
        app("Arc", Formatted, &["arc", "company.thebrowser.browser"]),
    ]
};

/// The app id as [`WRITING_APPS`] and the remembered choices spell it.
pub fn normalize_app_id(raw: &str) -> String {
    let id = raw.trim().to_lowercase();
    id.strip_suffix(".exe").map(str::to_owned).unwrap_or(id)
}

fn writing_app(id: &str) -> Option<&'static WritingApp> {
    WRITING_APPS.iter().find(|app| app.ids.contains(&id))
}

/// Format the app with this [normalized](normalize_app_id) id takes, when Zinc knows the app.
pub fn format_for_app(id: &str) -> Option<UniversalCiteFormat> {
    writing_app(id).map(|app| app.format)
}

/// Name to show for the app with this [normalized](normalize_app_id) id.
pub fn app_display_name(id: &str) -> &str {
    writing_app(id).map_or(id, |app| app.name)
}

/// Supported LaTeX citation commands offered as presets in Settings.
pub const LATEX_CITE_COMMANDS: &[&str] = &["\\cite", "\\parencite", "\\textcite", "\\autocite"];

/// Fragment prefix embedded on rich-HTML citation anchors so formatted citations survive
/// pasting into Google Docs, Gmail, Outlook, Notion, Word, and LibreOffice and can later be
/// refreshed or restyled without any plugin.
pub const ZN_CITE_HREF_PREFIX: &str = "#zn-cite:";

/// Tag prefix (without leading `#`) used in OOXML Content Controls (`<w:tag w:val="..."/>`)
/// and ODT bookmarks (`<text:bookmark-start text:name="..."/>`).
pub const ZN_CITE_TAG_PREFIX: &str = "zn-cite:";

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

    pub(crate) fn to_cite_cluster_item(&self) -> CiteClusterItem {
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
            format: UniversalCiteFormat::PlainText,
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

pub fn percent_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn percent_decode_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Encode a citation cluster into a compact, sanitizer-safe `#zn-cite:v1:...` anchor `href`.
///
/// Format: `#zn-cite:v1:<item1>;<item2>` where each item encodes its percent-encoded citation key
/// followed by optional `|id=...`, `|loc=...`, `|lbl=...`, `|pre=...`, `|suf=...`, `|sa=1`,
/// and `|ao=1` segments. Contains no characters requiring HTML or XML attribute escaping.
pub fn encode_zn_cite_href(items: &[UniversalCiteItem]) -> String {
    let mut out = String::from("#zn-cite:v1:");
    let mut first = true;
    for item in items {
        let key = item.effective_citekey();
        if key.is_empty() {
            continue;
        }
        if !first {
            out.push(';');
        }
        first = false;
        out.push_str(&percent_encode_component(key));

        let trimmed_id = item.id.trim();
        if !trimmed_id.is_empty() && trimmed_id != key {
            out.push_str("|id=");
            out.push_str(&percent_encode_component(trimmed_id));
        }
        if let Some(loc) = non_empty_trimmed(item.locator.as_deref()) {
            out.push_str("|loc=");
            out.push_str(&percent_encode_component(&loc));
            if let Some(lbl) = non_empty_trimmed(item.label.as_deref())
                && !lbl.eq_ignore_ascii_case("page")
            {
                out.push_str("|lbl=");
                out.push_str(&percent_encode_component(&lbl));
            }
        }
        if let Some(pre) = non_empty_trimmed(item.prefix.as_deref()) {
            out.push_str("|pre=");
            out.push_str(&percent_encode_component(&pre));
        }
        if let Some(suf) = non_empty_trimmed(item.suffix.as_deref()) {
            out.push_str("|suf=");
            out.push_str(&percent_encode_component(&suf));
        }
        if item.suppress_author {
            out.push_str("|sa=1");
        }
        if item.author_only {
            out.push_str("|ao=1");
        }
    }
    out
}

fn split_encoded_item_fields(segment: &str) -> Vec<&str> {
    if segment.contains('|') {
        return segment.split('|').collect();
    }
    // Some rich-text sanitizers percent-encode `|` to `%7C` / `%7c` inside URL fragments.
    // Split on `%7C`/`%7c` only when immediately followed by a known Zinc field prefix so
    // literal `%7C` inside user prefix/suffix text stays intact.
    const KNOWN_FIELDS: &[&str] = &["id=", "loc=", "lbl=", "pre=", "suf=", "sa=", "ao="];
    let bytes = segment.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i] == b'%'
            && bytes[i + 1] == b'7'
            && (bytes[i + 2] == b'C' || bytes[i + 2] == b'c')
        {
            let after = &segment[i + 3..];
            if KNOWN_FIELDS.iter().any(|f| after.starts_with(f)) {
                parts.push(&segment[start..i]);
                i += 3;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    parts.push(&segment[start..]);
    parts
}

/// Decode a `#zn-cite:` anchor `href` (or `zn-cite:` OOXML/ODT tag value) back into citation items.
///
/// Accepts full URLs containing `#zn-cite:v1:...` (e.g. after Google Docs or Notion prepends a
/// base URL), bare `#zn-cite:v1:...` fragments, OOXML `zn-cite:v1:...` tags, and ODT unique
/// bookmark names such as `zn-cite:3:v1:...`.
pub fn decode_zn_cite_href(href: &str) -> Option<Vec<UniversalCiteItem>> {
    let trimmed = href.trim();
    let after_prefix = if let Some(idx) = trimmed.find(ZN_CITE_HREF_PREFIX) {
        &trimmed[idx + ZN_CITE_HREF_PREFIX.len()..]
    } else if let Some(rest) = trimmed.strip_prefix(ZN_CITE_TAG_PREFIX) {
        rest
    } else {
        return None;
    };

    // Strip optional unique numeric sequence prefix used by ODT bookmarks (`zn-cite:42:v1:...`).
    let versioned = if let Some(rest) = after_prefix.strip_prefix("v1:") {
        rest
    } else if let Some((seq, rest)) = after_prefix.split_once(':')
        && !seq.is_empty()
        && seq.bytes().all(|b| b.is_ascii_digit())
        && let Some(v1_rest) = rest.strip_prefix("v1:")
    {
        v1_rest
    } else {
        return None;
    };

    let payload = versioned.trim();
    if payload.is_empty() {
        return None;
    }

    let mut items = Vec::new();
    for raw_seg in payload.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        let fields = split_encoded_item_fields(seg);
        let key_raw = fields.first().copied().unwrap_or("");
        let key = percent_decode_component(key_raw);
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return None;
        }

        let mut item = UniversalCiteItem {
            id: key_trimmed.to_owned(),
            citekey: key_trimmed.to_owned(),
            ..Default::default()
        };

        for &field in fields.iter().skip(1) {
            let Some((k, v)) = field.split_once('=') else {
                continue;
            };
            match k {
                "id" => {
                    let decoded = percent_decode_component(v);
                    if !decoded.trim().is_empty() {
                        item.id = decoded.trim().to_owned();
                    }
                }
                "loc" => {
                    let decoded = percent_decode_component(v);
                    item.locator = non_empty_trimmed(Some(&decoded));
                }
                "lbl" => {
                    let decoded = percent_decode_component(v);
                    item.label = non_empty_trimmed(Some(&decoded));
                }
                "pre" => {
                    let decoded = percent_decode_component(v);
                    item.prefix = non_empty_trimmed(Some(&decoded));
                }
                "suf" => {
                    let decoded = percent_decode_component(v);
                    item.suffix = non_empty_trimmed(Some(&decoded));
                }
                "sa" => {
                    item.suppress_author = v == "1" || v.eq_ignore_ascii_case("true");
                }
                "ao" => {
                    item.author_only = v == "1" || v.eq_ignore_ascii_case("true");
                }
                _ => {}
            }
        }
        items.push(item);
    }

    if items.is_empty() { None } else { Some(items) }
}

/// Drop the `<a>` tags a style put inside a citation (a DOI, a web address), keeping their text.
/// Links cannot be nested, so editors would end the citation's own link at the first one.
fn without_links(html: &str) -> std::borrow::Cow<'_, str> {
    let is_link_tag = |rest: &str| {
        let name = rest[1..].strip_prefix('/').unwrap_or(&rest[1..]);
        let mut chars = name.chars();
        matches!(chars.next(), Some('a' | 'A'))
            && chars.next().is_some_and(|c| c == '>' || c.is_ascii_whitespace())
    };
    if !html.match_indices('<').any(|(at, _)| is_link_tag(&html[at..])) {
        return html.into();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let end = rest.find('>').map_or(rest.len(), |close| close + 1);
        if !is_link_tag(rest) {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.into()
}

/// Wrap formatted citation HTML in an invisible-style `#zn-cite:` anchor so pasting into rich-text
/// editors looks identical to normal citation text while retaining machine-readable metadata for
/// plugin-free renumbering and style refreshes.
///
/// Markdown editors turn the anchor into `[text](#zn-cite:v1:...)`. Field separators are written
/// `%7C` there, because a bare `|` would split a Markdown table cell.
pub fn wrap_citation_html_with_anchor(formatted_html: &str, items: &[UniversalCiteItem]) -> String {
    if items.is_empty() || formatted_html.trim().is_empty() {
        return formatted_html.to_owned();
    }
    let href = encode_zn_cite_href(items).replace('|', "%7C");
    let text = without_links(formatted_html);
    format!(r#"<a href="{href}" style="color:inherit;text-decoration:none;">{text}</a>"#)
}

/// The citation keys of a cluster, joined with commas and without spaces, as `\cite{}` takes them.
pub fn format_key_cluster(items: &[UniversalCiteItem]) -> String {
    items
        .iter()
        .map(UniversalCiteItem::effective_citekey)
        .collect::<Vec<_>>()
        .join(",")
}

/// Format a citation cluster in any [`UniversalCiteFormat`].
///
/// - For [`UniversalCiteFormat::Formatted`] and [`UniversalCiteFormat::Bibliography`], runs
///   through `citeproc-rs` and returns both plain text and rich HTML suitable for pasting into
///   Google Docs, Notion, Word, Apple Pages, or email.
/// - For `LaTeX`, `Pandoc`, `Scannable` and the citation keys, formats synchronously without invoking CSL.
pub fn format_universal_cluster(
    runtime: &dyn CiteFormatter,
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
        UniversalCiteFormat::CitationKey => Ok(UniversalCiteOutput {
            plain: format_key_cluster(cluster_items),
            html: None,
        }),
        UniversalCiteFormat::PlainText => {
            let cluster = CiteCluster {
                id: "universal-1".to_owned(),
                items: cluster_items
                    .iter()
                    .map(UniversalCiteItem::to_cite_cluster_item)
                    .collect(),
                note_index: None,
                unsorted: false,
            };
            let text_res = runtime.format_clusters(&FormatRequest {
                session: "universal-picker",
                style_id: &opts.style_id,
                locale: opts.locale.as_deref(),
                format: CiteOutputFormat::Text,
                engine: CiteRuntimeEngine::CiteprocRs,
                items: items_json,
                clusters: std::slice::from_ref(&cluster),
                bibliography: false,
            })?;
            let plain = text_res
                .citations
                .first()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_default();
            Ok(UniversalCiteOutput { plain, html: None })
        }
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
            let html_res = runtime.format_clusters(&FormatRequest {
                session: "universal-picker",
                style_id: &opts.style_id,
                locale: opts.locale.as_deref(),
                format: CiteOutputFormat::Html,
                engine: CiteRuntimeEngine::CiteprocRs,
                items: items_json,
                clusters: std::slice::from_ref(&cluster),
                bibliography: false,
            })?;
            let text_res = runtime.format_clusters(&FormatRequest {
                session: "universal-picker",
                style_id: &opts.style_id,
                locale: opts.locale.as_deref(),
                format: CiteOutputFormat::Text,
                engine: CiteRuntimeEngine::CiteprocRs,
                items: items_json,
                clusters: std::slice::from_ref(&cluster),
                bibliography: false,
            })?;
            let raw_html = html_res
                .citations
                .first()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let plain = text_res
                .citations
                .first()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    raw_html
                        .as_deref()
                        .map(|h| html_to_plain_text(h).trim().to_owned())
                })
                .unwrap_or_default();
            let html = raw_html.map(|h| wrap_citation_html_with_anchor(&h, cluster_items));
            Ok(UniversalCiteOutput { plain, html })
        }
        UniversalCiteFormat::Bibliography => {
            let item_ids: Vec<String> = cluster_items.iter().map(|i| i.id.clone()).collect();
            let cluster = CiteCluster::from_ids("universal-bib-1", &item_ids);
            let html_res = runtime.format_clusters(&FormatRequest {
                session: "universal-picker-bib",
                style_id: &opts.style_id,
                locale: opts.locale.as_deref(),
                format: CiteOutputFormat::Html,
                engine: CiteRuntimeEngine::CiteprocRs,
                items: items_json,
                clusters: std::slice::from_ref(&cluster),
                bibliography: true,
            })?;
            let text_res = runtime.format_clusters(&FormatRequest {
                session: "universal-picker-bib",
                style_id: &opts.style_id,
                locale: opts.locale.as_deref(),
                format: CiteOutputFormat::Text,
                engine: CiteRuntimeEngine::CiteprocRs,
                items: items_json,
                clusters: std::slice::from_ref(&cluster),
                bibliography: true,
            })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use zn_cite_runtime::CiteRuntime;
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

        let plain_only = format_universal_cluster(&rt, &items,
                &cluster,
                &UniversalCiteOptions {
                    format: UniversalCiteFormat::PlainText,
                    style_id: "apa".into(),
                    locale: Some("en-US".into()),
                    latex_command: "\\cite".into(),
                },
            )
            .expect("format plain-text universal citation");
        assert!(
            plain_only.plain.contains("Smith") && plain_only.plain.contains("715"),
            "unexpected plain-text citation: {}",
            plain_only.plain
        );
        assert!(
            plain_only.html.is_none(),
            "PlainText mode must not emit HTML or #zn-cite anchors: {:?}",
            plain_only.html
        );

        let formatted = format_universal_cluster(&rt, &items,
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
        assert!(
            formatted
                .html
                .as_deref()
                .is_some_and(|h| h.contains("#zn-cite:v1:") && h.contains("smith2023")),
            "expected rich HTML to embed #zn-cite: anchor: {:?}",
            formatted.html
        );
        assert!(
            !formatted.plain.contains("#zn-cite:"),
            "plain text must stay clean without anchor markup: {}",
            formatted.plain
        );

        let bib = format_universal_cluster(&rt, &items,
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
        assert_eq!(UniversalCiteFormat::ALL.len(), 7);
        assert_eq!(UniversalCiteFormat::default(), UniversalCiteFormat::PlainText);
        assert_eq!(UniversalCiteFormat::PlainText.label(), "Plain Text");
        assert_eq!(UniversalCiteFormat::PlainText.id(), "plain");
        assert_eq!(UniversalCiteFormat::Formatted.label(), "Rich Citation");
        assert_eq!(UniversalCiteFormat::Formatted.id(), "formatted");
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

    #[test]
    fn zn_cite_href_round_trips_cluster_metadata_and_handles_url_prefixes() {
        let items = vec![
            UniversalCiteItem {
                id: "ITEM1".into(),
                citekey: "smith2023".into(),
                locator: Some("12-15".into()),
                label: Some("chapter".into()),
                prefix: Some("see also; e.g.".into()),
                suffix: Some("with notes | extra".into()),
                suppress_author: false,
                author_only: false,
                ..Default::default()
            },
            UniversalCiteItem {
                id: "ITEM2".into(),
                citekey: "müller2024".into(),
                suppress_author: true,
                author_only: true,
                ..Default::default()
            },
        ];

        let href = encode_zn_cite_href(&items);
        assert!(href.starts_with("#zn-cite:v1:"));
        assert!(!href.contains(' '));
        assert!(!href.contains('&'));

        let decoded = decode_zn_cite_href(&href).expect("decode href");
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].id, "ITEM1");
        assert_eq!(decoded[0].citekey, "smith2023");
        assert_eq!(decoded[0].locator.as_deref(), Some("12-15"));
        assert_eq!(decoded[0].label.as_deref(), Some("chapter"));
        assert_eq!(decoded[0].prefix.as_deref(), Some("see also; e.g."));
        assert_eq!(decoded[0].suffix.as_deref(), Some("with notes | extra"));
        assert!(!decoded[0].suppress_author);
        assert_eq!(decoded[1].id, "ITEM2");
        assert_eq!(decoded[1].citekey, "müller2024");
        assert!(decoded[1].suppress_author);
        assert!(decoded[1].author_only);

        // Survives base-URL prefixing (Google Docs / Notion / webmail) and %7C encoding of `|`.
        let gdocs_href = format!(
            "https://docs.google.com/document/d/abc{}",
            href.replace('|', "%7C")
        );
        let decoded_gdocs = decode_zn_cite_href(&gdocs_href).expect("decode prefixed href");
        assert_eq!(decoded_gdocs[0].citekey, "smith2023");
        assert_eq!(decoded_gdocs[0].locator.as_deref(), Some("12-15"));
        assert!(decoded_gdocs[1].suppress_author);

        // Survives OOXML tag and ODT sequenced bookmark forms.
        let odt_tag = format!("zn-cite:7:{}", href.trim_start_matches("#zn-cite:"));
        let decoded_odt = decode_zn_cite_href(&odt_tag).expect("decode odt tag");
        assert_eq!(decoded_odt.len(), 2);
        assert_eq!(decoded_odt[0].id, "ITEM1");

        let wrapped = wrap_citation_html_with_anchor("(Smith, 2023)", &items);
        assert!(wrapped.starts_with("<a href=\"#zn-cite:v1:"));
        assert!(wrapped.contains("style=\"color:inherit;text-decoration:none;\""));
        assert!(wrapped.ends_with(">(Smith, 2023)</a>"));
    }

    #[test]
    fn rich_citation_is_one_table_safe_link_that_decodes_back() {
        let items = vec![UniversalCiteItem {
            id: "ITEM1".into(),
            citekey: "smith2023".into(),
            locator: Some("12".into()),
            prefix: Some("see | also".into()),
            ..Default::default()
        }];
        let html = wrap_citation_html_with_anchor(
            r#"Smith, <i>On <abbr>AI</abbr></i>, <a href="https://doi.org/10.1/x">doi:10.1/x</a>."#,
            &items,
        );
        assert_eq!(html.matches("<a ").count(), 1, "{html}");
        assert_eq!(html.matches("</a>").count(), 1, "{html}");
        assert!(
            html.ends_with("Smith, <i>On <abbr>AI</abbr></i>, doi:10.1/x.</a>"),
            "{html}"
        );
        assert!(!html.contains('|'), "a bare | splits a Markdown table cell: {html}");

        let href = html.split('"').nth(1).expect("href");
        let decoded = decode_zn_cite_href(href).expect("decode");
        assert_eq!(decoded[0].id, "ITEM1");
        assert_eq!(decoded[0].locator.as_deref(), Some("12"));
        assert_eq!(decoded[0].prefix.as_deref(), Some("see | also"));
    }

    #[test]
    fn writing_apps_start_with_the_format_their_documents_take() {
        for (reported, name, format) in [
            ("Obsidian.exe", "Obsidian", UniversalCiteFormat::Pandoc),
            ("md.obsidian", "Obsidian", UniversalCiteFormat::Pandoc),
            ("TeXstudio", "TeXstudio", UniversalCiteFormat::Latex),
            ("TeXShop", "TeXShop", UniversalCiteFormat::Latex),
            ("WINWORD.EXE", "Word", UniversalCiteFormat::Formatted),
            ("libreoffice-writer", "LibreOffice", UniversalCiteFormat::Formatted),
            ("com.apple.mail", "Mail", UniversalCiteFormat::Formatted),
            ("Google-chrome", "Chrome", UniversalCiteFormat::Formatted),
        ] {
            let id = normalize_app_id(reported);
            assert_eq!(format_for_app(&id), Some(format), "{reported}");
            assert_eq!(app_display_name(&id), name);
        }
        assert_eq!(format_for_app("code"), None);
        assert_eq!(app_display_name("code"), "code");

        let mut seen = std::collections::HashSet::new();
        for id in WRITING_APPS.iter().flat_map(|app| app.ids) {
            assert_eq!(*id, normalize_app_id(id), "ids are matched in lower case");
            assert!(seen.insert(*id), "{id} is listed twice");
        }
    }
}
