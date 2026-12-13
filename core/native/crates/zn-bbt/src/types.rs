use serde::{Deserialize, Serialize};

pub const DEFAULT_FORMULA: &str = "auth.lower + shorttitle(3,3) + year";
pub const DEFAULT_SKIP_WORDS: &str = "a,ab,aboard,about,above,across,after,against,al,along,amid,among,an,and,anti,around,as,at,before,behind,below,beneath,beside,besides,between,beyond,but,by,d,da,das,de,del,dell,dello,dei,degli,della,dell,delle,dem,den,der,des,despite,die,do,down,du,during,ein,eine,einem,einen,einer,eines,el,en,et,except,for,from,gli,i,il,in,inside,into,is,l,la,las,le,les,like,lo,los,near,nor,of,off,on,onto,or,over,past,per,plus,round,save,since,so,some,sur,than,the,through,to,toward,towards,un,una,unas,under,underneath,une,unlike,uno,unos,until,up,upon,versus,via,von,while,with,within,without,yet,zu,zum";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BbtExportFormat {
    #[serde(rename = "betterbibtex")]
    BetterBibtex,
    #[serde(rename = "betterbiblatex")]
    BetterBiblatex,
    #[serde(rename = "bettercsljson")]
    BetterCslJson,
    #[serde(rename = "bettercslyaml")]
    BetterCslYaml,
}

impl BbtExportFormat {
    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "betterbibtex" => Some(Self::BetterBibtex),
            "betterbiblatex" => Some(Self::BetterBiblatex),
            "bettercsljson" => Some(Self::BetterCslJson),
            "bettercslyaml" => Some(Self::BetterCslYaml),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BetterBibtex => "betterbibtex",
            Self::BetterBiblatex => "betterbiblatex",
            Self::BetterCslJson => "bettercsljson",
            Self::BetterCslYaml => "bettercslyaml",
        }
    }

    pub const fn info(self) -> BbtFormatInfo {
        match self {
            Self::BetterBibtex => BbtFormatInfo {
                label: "Better BibTeX",
                ext: "bib",
                content_type: "application/x-bibtex; charset=utf-8",
            },
            Self::BetterBiblatex => BbtFormatInfo {
                label: "Better BibLaTeX",
                ext: "bib",
                content_type: "application/x-bibtex; charset=utf-8",
            },
            Self::BetterCslJson => BbtFormatInfo {
                label: "Better CSL JSON",
                ext: "json",
                content_type: "application/json; charset=utf-8",
            },
            Self::BetterCslYaml => BbtFormatInfo {
                label: "Better CSL YAML",
                ext: "yml",
                content_type: "application/x-yaml; charset=utf-8",
            },
        }
    }
}

pub fn is_bbt_format(s: &str) -> bool {
    BbtExportFormat::from_str_name(s).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BbtFormatInfo {
    pub label: &'static str,
    pub ext: &'static str,
    pub content_type: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuickCopyFormat {
    #[serde(rename = "latex")]
    Latex,
    #[serde(rename = "pandoc")]
    Pandoc,
    #[serde(rename = "key")]
    Key,
    #[serde(rename = "biblatex")]
    Biblatex,
    #[serde(rename = "textcite")]
    Textcite,
    #[serde(rename = "org-mode")]
    OrgMode,
    #[serde(rename = "typst")]
    Typst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DoiAndUrl {
    Both,
    Doi,
    Url,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BbtSettings {
    /// BBT formula (default `auth.lower + shorttitle(3,3) + year`); `;` or `|` at top level separate alternatives.
    pub citekey_format: String,
    /// Transliterate keys to ASCII (BBT: citekeyFold).
    pub citekey_fold: bool,
    /// Characters removed from every key.
    pub citekey_unsafe_chars: String,
    /// Comma-separated words the title functions skip.
    pub skip_words: String,
    /// Duplicate-key postfix, sprintf style: %(a)s, %(A)s or %(n)s.
    pub postfix: String,
    /// Keys that differ only in case count as duplicates.
    pub key_case_insensitive: bool,
    /// Better BibTeX: write non-ASCII as LaTeX commands (BBT: asciiBibTeX, default true).
    #[serde(rename = "asciiBibTeX")]
    pub ascii_bibtex: bool,
    /// Better BibLaTeX: write non-ASCII as LaTeX commands (BBT: asciiBibLaTeX, default false = keep unicode).
    #[serde(rename = "asciiBibLaTeX")]
    pub ascii_biblatex: bool,
    /// Brace-protect capitalised words in titles (BBT: exportBraceProtection, default true).
    pub export_brace_protection: bool,
    /// `both` | `doi` | `url`: which of DOI and URL to keep when an item has both.
    pub doi_and_url: DoiAndUrl,
    /// Include child notes in .bib exports.
    pub export_notes: bool,
    /// Add the item's Extra text as `note`.
    pub export_extra_as_note: bool,
    /// Quick Copy format used by "Copy citation key".
    pub quick_copy: QuickCopyFormat,
    /// The command for quickCopy latex: `cite` -> \cite{key}.
    pub cite_command: String,
    /// Seconds to wait after the last change before an "on change" auto-export rewrites its file.
    pub auto_export_delay: f64,
    /// Seconds of quiet before a generated citation key is pinned; zero disables it.
    pub auto_pin_delay: f64,
    /// Seconds of quiet before an "on idle" auto-export rewrites its file.
    pub auto_export_idle: f64,
}

impl Default for BbtSettings {
    fn default() -> Self {
        Self {
            citekey_format: DEFAULT_FORMULA.to_owned(),
            citekey_fold: true,
            citekey_unsafe_chars: "\\\"#%'(),={}~".to_owned(),
            skip_words: DEFAULT_SKIP_WORDS.to_owned(),
            postfix: "%(a)s".to_owned(),
            key_case_insensitive: true,
            ascii_bibtex: true,
            ascii_biblatex: false,
            export_brace_protection: true,
            doi_and_url: DoiAndUrl::Both,
            export_notes: false,
            export_extra_as_note: false,
            quick_copy: QuickCopyFormat::Latex,
            cite_command: "cite".to_owned(),
            auto_export_delay: 5.0,
            auto_pin_delay: 0.0,
            auto_export_idle: 30.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoExportScope {
    #[serde(rename = "type")]
    pub scope_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoExportOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_notes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ascii: Option<bool>,
    #[serde(default)]
    pub bidirectional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoExportStatus {
    Idle,
    Pending,
    Running,
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoExport {
    pub id: i64,
    pub path: String,
    pub format: BbtExportFormat,
    pub scope: AutoExportScope,
    pub trigger: String,
    pub options: AutoExportOptions,
    pub status: AutoExportStatus,
    pub error: Option<String>,
    pub last_export: Option<String>,
    pub count: Option<i64>,
    pub scope_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInfo {
    pub key: String,
    pub pinned: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_and_roundtrip() {
        let s = BbtSettings::default();
        assert_eq!(s.citekey_format, "auth.lower + shorttitle(3,3) + year");
        assert!(s.citekey_fold);
        assert!(s.ascii_bibtex);
        assert!(!s.ascii_biblatex);
        assert!(s.export_brace_protection);
        assert_eq!(s.doi_and_url, DoiAndUrl::Both);

        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"asciiBibTeX\":true"));
        assert!(json.contains("\"asciiBibLaTeX\":false"));
        let back: BbtSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);

        let partial: BbtSettings = serde_json::from_str(r#"{"quickCopy":"pandoc","autoExportDelay":2}"#).unwrap();
        assert_eq!(partial.quick_copy, QuickCopyFormat::Pandoc);
        assert_eq!(partial.auto_export_delay, 2.0);
        assert_eq!(partial.citekey_format, DEFAULT_FORMULA);
    }

    #[test]
    fn format_lookup_and_info() {
        assert!(is_bbt_format("betterbibtex"));
        assert!(is_bbt_format("betterbiblatex"));
        assert!(is_bbt_format("bettercsljson"));
        assert!(is_bbt_format("bettercslyaml"));
        assert!(!is_bbt_format("bibtex"));
        assert_eq!(BbtExportFormat::BetterBiblatex.info().ext, "bib");
        assert_eq!(BbtExportFormat::BetterCslYaml.info().ext, "yml");
    }
}
