//! Canonical PDF evidence references (`cite:ITEMKEY#p=PAGE`).
//!
//! Used across scoped search hits, reader annotations, and PDF page inspection
//! so every grounded claim carries a validated, non-path evidence pointer back
//! to a specific item/attachment and 1-based page number.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::BrokerError;
use crate::policy::MAX_PDF_PAGE;
use crate::scope::ItemKey;

/// Prefix required on canonical PDF evidence references.
pub const EVIDENCE_PREFIX: &str = "cite:";
/// Fragment marker introducing the 1-based page number.
pub const PAGE_FRAGMENT: &str = "#p=";
/// Maximum number of lines permitted in a single `L<start>-L<end>` citation range.
pub const MAX_LINE_RANGE: u32 = 20;
/// Maximum accepted 1-based line number in a citation locator.
pub const MAX_LINE_NUMBER: u32 = 1_000_000;

/// Strict parsed locator appearing after `cite:<ITEMKEY>#`.
///
/// Accepted forms (exact, no extra whitespace or trailing characters):
/// - `L120` — single 1-based line number
/// - `L120-L124` — inclusive 1-based line range (`start <= end`, at most 20 lines)
/// - `fig=2`, `fig=S1`, `fig=2a`, `fig=1.2` — figure label
/// - `tbl=1`, `tbl=S1`, `tbl=1a`, `tbl=1.2` — table label
/// - `p=4` — 1-based page number (`1..=MAX_PDF_PAGE`)
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CitationLocator {
    Page(u32),
    Line(u32),
    LineRange { start: u32, end: u32 },
    Figure(String),
    Table(String),
}

impl CitationLocator {
    /// Parse a citation fragment (the text after `#`) strictly.
    pub fn parse(fragment: &str) -> Result<Self, BrokerError> {
        if fragment.is_empty() {
            return Err(BrokerError::InvalidArgument("empty citation locator"));
        }
        if let Some(page_str) = fragment.strip_prefix("p=") {
            let page = parse_strict_positive_u32(page_str, MAX_PDF_PAGE, "evidence page")?;
            return Ok(Self::Page(page));
        }
        if let Some(label) = fragment.strip_prefix("fig=") {
            let valid = validate_figure_or_table_label(label)?;
            return Ok(Self::Figure(valid.to_owned()));
        }
        if let Some(label) = fragment.strip_prefix("tbl=") {
            let valid = validate_figure_or_table_label(label)?;
            return Ok(Self::Table(valid.to_owned()));
        }
        if let Some(line_part) = fragment.strip_prefix('L') {
            if let Some((start_str, end_str)) = line_part.split_once('-') {
                let Some(end_digits) = end_str.strip_prefix('L') else {
                    return Err(BrokerError::InvalidArgument(
                        "line range must use L<start>-L<end> format",
                    ));
                };
                let start = parse_strict_positive_u32(start_str, MAX_LINE_NUMBER, "citation line")?;
                let end = parse_strict_positive_u32(end_digits, MAX_LINE_NUMBER, "citation line")?;
                if start > end {
                    return Err(BrokerError::InvalidArgument("line range start exceeds end"));
                }
                if end - start + 1 > MAX_LINE_RANGE {
                    return Err(BrokerError::InvalidArgument(
                        "line range exceeds maximum of 20 lines",
                    ));
                }
                return Ok(Self::LineRange { start, end });
            }
            let line = parse_strict_positive_u32(line_part, MAX_LINE_NUMBER, "citation line")?;
            return Ok(Self::Line(line));
        }
        Err(BrokerError::InvalidArgument(
            "unsupported citation locator format",
        ))
    }

    /// Format this locator as the exact fragment string after `#`.
    pub fn as_fragment(&self) -> String {
        match self {
            Self::Page(p) => format!("p={p}"),
            Self::Line(l) => format!("L{l}"),
            Self::LineRange { start, end } => format!("L{start}-L{end}"),
            Self::Figure(label) => format!("fig={label}"),
            Self::Table(label) => format!("tbl={label}"),
        }
    }

    /// Return the canonical figure/table key (`"figure 2"`, `"figure s1"`, `"table 1"`), if any.
    pub fn canonical_figure_key(&self) -> Option<String> {
        match self {
            Self::Figure(label) => Some(format!("figure {}", label.to_ascii_lowercase())),
            Self::Table(label) => Some(format!("table {}", label.to_ascii_lowercase())),
            _ => None,
        }
    }
}

impl fmt::Display for CitationLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_fragment())
    }
}

/// Validated citation reference (`cite:<ITEMKEY>#<LOCATOR>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CitationRef {
    pub key: ItemKey,
    pub locator: CitationLocator,
}

impl CitationRef {
    /// Construct a validated [`CitationRef`].
    pub fn new(key: ItemKey, locator: CitationLocator) -> Result<Self, BrokerError> {
        // Re-validate locator invariants for safety if constructed directly.
        let _ = CitationLocator::parse(&locator.as_fragment())?;
        Ok(Self { key, locator })
    }

    /// Format a single line (`start == end`) or range (`start < end`) citation string.
    pub fn format_lines(key: &ItemKey, start: u32, end: u32) -> Result<String, BrokerError> {
        let locator = if start == end {
            CitationLocator::Line(start)
        } else {
            CitationLocator::LineRange { start, end }
        };
        Ok(Self::new(key.clone(), locator)?.format_ref())
    }

    /// Parse a canonical `cite:ITEMKEY#LOCATOR` string strictly.
    pub fn parse(raw: &str) -> Result<Self, BrokerError> {
        let rest = raw
            .strip_prefix(EVIDENCE_PREFIX)
            .ok_or(BrokerError::InvalidArgument(
                "evidence ref must start with cite:",
            ))?;
        let (key_str, fragment) = rest
            .split_once('#')
            .ok_or(BrokerError::InvalidArgument("evidence ref must contain #"))?;
        let key = ItemKey::new(key_str)?;
        let locator = CitationLocator::parse(fragment)?;
        Ok(Self { key, locator })
    }

    /// Format as canonical `cite:ITEMKEY#LOCATOR`.
    pub fn format_ref(&self) -> String {
        format!(
            "{EVIDENCE_PREFIX}{}#{}",
            self.key.as_str(),
            self.locator.as_fragment()
        )
    }
}

impl fmt::Display for CitationRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{EVIDENCE_PREFIX}{}#{}",
            self.key.as_str(),
            self.locator.as_fragment()
        )
    }
}

impl TryFrom<String> for CitationRef {
    type Error = BrokerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<CitationRef> for String {
    fn from(c: CitationRef) -> Self {
        c.format_ref()
    }
}

fn parse_strict_positive_u32(s: &str, max: u32, _label: &str) -> Result<u32, BrokerError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BrokerError::InvalidArgument(
            "citation number must be a positive integer",
        ));
    }
    if s.starts_with('0') {
        return Err(BrokerError::InvalidArgument(
            "citation number must not have leading zeros",
        ));
    }
    let val = s
        .parse::<u32>()
        .map_err(|_| BrokerError::InvalidArgument("citation number overflow"))?;
    if val == 0 || val > max {
        return Err(BrokerError::InvalidArgument(
            "citation number out of bounds",
        ));
    }
    Ok(val)
}

fn validate_figure_or_table_label(label: &str) -> Result<&str, BrokerError> {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return Err(BrokerError::InvalidArgument("invalid figure/table label"));
    }
    let mut idx = 0usize;
    if matches!(bytes[0], b'S' | b'A') {
        idx = 1;
    }
    let digits_start = idx;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == digits_start || idx - digits_start > 3 {
        return Err(BrokerError::InvalidArgument(
            "invalid figure/table label number",
        ));
    }
    let main_digits = &label[digits_start..idx];
    if main_digits.starts_with('0') {
        return Err(BrokerError::InvalidArgument(
            "figure/table label must not have leading zeros",
        ));
    }
    if idx < bytes.len() {
        if bytes[idx] == b'.' {
            idx += 1;
            let sub_start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            if idx == sub_start || idx - sub_start > 2 || idx != bytes.len() {
                return Err(BrokerError::InvalidArgument(
                    "invalid figure/table sub-number",
                ));
            }
        } else if bytes[idx].is_ascii_lowercase() && idx + 1 == bytes.len() {
            // Single sub-figure letter like `2a`.
        } else {
            return Err(BrokerError::InvalidArgument(
                "invalid figure/table label suffix",
            ));
        }
    }
    Ok(label)
}

/// Validated PDF evidence pointer (`cite:<ITEMKEY>#p=<PAGE>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EvidenceRef {
    pub key: ItemKey,
    pub page: u32,
}

impl EvidenceRef {
    /// Construct a validated [`EvidenceRef`] with `page >= 1`.
    pub fn new(key: ItemKey, page: u32) -> Result<Self, BrokerError> {
        if page == 0 || page > MAX_PDF_PAGE {
            return Err(BrokerError::InvalidArgument("evidence page out of bounds"));
        }
        Ok(Self { key, page })
    }

    /// Construct from a raw key string and 1-based page number.
    pub fn from_raw(key: &str, page: u32) -> Result<Self, BrokerError> {
        Self::new(ItemKey::new(key)?, page)
    }

    /// Parse a canonical `cite:ITEMKEY#p=PAGE` string strictly.
    pub fn parse(raw: &str) -> Result<Self, BrokerError> {
        let rest = raw
            .strip_prefix(EVIDENCE_PREFIX)
            .ok_or(BrokerError::InvalidArgument(
                "evidence ref must start with cite:",
            ))?;
        let (key_str, page_str) =
            rest.split_once(PAGE_FRAGMENT)
                .ok_or(BrokerError::InvalidArgument(
                    "evidence ref must contain #p=",
                ))?;
        if page_str.is_empty() || !page_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BrokerError::InvalidArgument(
                "evidence page must be a positive integer",
            ));
        }
        let page = page_str
            .parse::<u32>()
            .map_err(|_| BrokerError::InvalidArgument("evidence page overflow"))?;
        Self::from_raw(key_str, page)
    }

    /// Format as canonical `cite:ITEMKEY#p=PAGE`.
    pub fn format_ref(&self) -> String {
        format!(
            "{EVIDENCE_PREFIX}{}{PAGE_FRAGMENT}{}",
            self.key.as_str(),
            self.page
        )
    }
}

impl fmt::Display for EvidenceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{EVIDENCE_PREFIX}{}{PAGE_FRAGMENT}{}",
            self.key.as_str(),
            self.page
        )
    }
}

impl TryFrom<String> for EvidenceRef {
    type Error = BrokerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<EvidenceRef> for String {
    fn from(ev: EvidenceRef) -> Self {
        ev.format_ref()
    }
}

/// Extract a 1-based page number from a Zinc reader annotation JSON object.
///
/// Checks `position.pageIndex` (0-based integer) first, then falls back to a
/// purely numeric `pageLabel` (`>= 1`).
pub fn annotation_page_number(ann: &Value) -> Option<u32> {
    if let Some(page_index) = ann
        .get("position")
        .and_then(|p| p.get("pageIndex"))
        .and_then(Value::as_u64)
    {
        let page = page_index.checked_add(1)?;
        if page <= u64::from(MAX_PDF_PAGE) {
            return Some(page as u32);
        }
    }
    let label = ann.get("pageLabel").and_then(Value::as_str)?.trim();
    if !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()) {
        let page = label.parse::<u32>().ok()?;
        if (1..=MAX_PDF_PAGE).contains(&page) {
            return Some(page);
        }
    }
    None
}

/// Split indexed `fulltext.content` into 1-based pages on ASCII form feed (`\x0c`).
///
/// Matches Zinc's `zn-search` page-counting convention (`resolve_fulltext_attachment_and_page`).
/// Content with no `\x0c` delimiter is returned as a single page (`page_count = 1`).
pub fn split_fulltext_pages(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    content.split('\x0c').collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn evidence_ref_roundtrip_and_rejections() {
        let ev = EvidenceRef::from_raw("ABCD1234", 7).unwrap();
        assert_eq!(ev.format_ref(), "cite:ABCD1234#p=7");
        assert_eq!(EvidenceRef::parse("cite:ABCD1234#p=7").unwrap(), ev);

        assert!(EvidenceRef::parse("ABCD1234#p=7").is_err());
        assert!(EvidenceRef::parse("cite:ABCD1234").is_err());
        assert!(EvidenceRef::parse("cite:ABCD1234#p=0").is_err());
        assert!(EvidenceRef::parse("cite:ABCD1234#p=-1").is_err());
        assert!(EvidenceRef::parse("cite:ABCD1234#p=abc").is_err());
        assert!(EvidenceRef::parse("cite:../etc#p=1").is_err());
        assert!(EvidenceRef::parse("cite:ABCD1234#p=999999").is_err());
    }

    #[test]
    fn annotation_page_prefers_page_index_then_numeric_label() {
        assert_eq!(
            annotation_page_number(&json!({"position": {"pageIndex": 0}, "pageLabel": "4"})),
            Some(1)
        );
        assert_eq!(
            annotation_page_number(&json!({"pageLabel": "12"})),
            Some(12)
        );
        assert_eq!(annotation_page_number(&json!({"pageLabel": "iv"})), None);
        assert_eq!(annotation_page_number(&json!({"pageLabel": "0"})), None);
    }

    #[test]
    fn split_fulltext_pages_matches_form_feed_delimiter() {
        assert!(split_fulltext_pages("").is_empty());
        assert_eq!(split_fulltext_pages("only page"), vec!["only page"]);
        assert_eq!(
            split_fulltext_pages("p1\x0cp2\x0cp3"),
            vec!["p1", "p2", "p3"]
        );
    }

    #[test]
    fn citation_locator_and_ref_accept_valid_forms() {
        assert_eq!(
            CitationLocator::parse("L120").unwrap(),
            CitationLocator::Line(120)
        );
        assert_eq!(
            CitationLocator::parse("L120-L124").unwrap(),
            CitationLocator::LineRange {
                start: 120,
                end: 124
            }
        );
        // Exactly 20 lines inclusive is allowed.
        assert_eq!(
            CitationLocator::parse("L10-L29").unwrap(),
            CitationLocator::LineRange { start: 10, end: 29 }
        );
        assert_eq!(
            CitationLocator::parse("fig=2").unwrap(),
            CitationLocator::Figure("2".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("fig=S1").unwrap(),
            CitationLocator::Figure("S1".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("fig=2a").unwrap(),
            CitationLocator::Figure("2a".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("fig=1.2").unwrap(),
            CitationLocator::Figure("1.2".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("tbl=1").unwrap(),
            CitationLocator::Table("1".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("tbl=S2").unwrap(),
            CitationLocator::Table("S2".to_owned())
        );
        assert_eq!(
            CitationLocator::parse("p=4").unwrap(),
            CitationLocator::Page(4)
        );

        let c = CitationRef::parse("cite:ABCD1234#L120-L124").unwrap();
        assert_eq!(c.key.as_str(), "ABCD1234");
        assert_eq!(c.format_ref(), "cite:ABCD1234#L120-L124");
        assert_eq!(
            CitationRef::parse("cite:ABCD1234#fig=S1")
                .unwrap()
                .locator
                .canonical_figure_key()
                .as_deref(),
            Some("figure s1")
        );
    }

    #[test]
    fn citation_locator_strictly_refuses_invalid_forms() {
        for bad in [
            "",
            "L0",
            "L01",
            "l120",
            "L120 ",
            " L120",
            "L120-124",
            "L120-l124",
            "L124-L120",
            "L10-L30", // 21 lines (> MAX_LINE_RANGE)
            "L0-L5",
            "L120-L124-L125",
            "fig=",
            "fig=0",
            "fig=01",
            "fig=s1",
            "fig=X1",
            "fig=2 ",
            "fig=2a1",
            "fig=2.a",
            "fig=../1",
            "tbl=",
            "tbl=0",
            "tbl=abc",
            "FIG=2",
            "TBL=1",
            "p=0",
            "p=04",
            "p=-1",
            "p=999999",
            "p=4 ",
            "P=4",
            "sec=intro",
            "L120#p=4",
        ] {
            assert!(
                CitationLocator::parse(bad).is_err(),
                "expected locator refusal for {bad:?}"
            );
        }
        assert!(CitationRef::parse("ABCD1234#L1").is_err());
        assert!(CitationRef::parse("cite:ABCD1234").is_err());
        assert!(CitationRef::parse("cite:../bad#L1").is_err());
    }
}
