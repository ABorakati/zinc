//! Version numbers of the app (`core/src/update/version.ts`):
//! `"0.1.0+b7cd9fc4-20261106"` = release 0.1.0, built from commit b7cd9fc4 on 2026-11-06.
//!
//! Order: numeric release part first (`1.10.0 > 1.9.0`; missing parts count as 0), then
//! pre-release tag (`0.2.0-beta.1 < 0.2.0`), then build date (`yyyymmdd`; absent counts as 0).
//! The commit id is NOT ordered: two builds of the same release on the same day are equal.

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PreIdent {
    Num(u64),
    Str(String),
}

impl fmt::Display for PreIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Num(n) => write!(f, "{n}"),
            Self::Str(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedVersion {
    /// The trimmed text that was parsed.
    pub raw: String,
    pub release: Vec<u64>,
    /// Pre-release identifiers (`"beta"`, `1`), empty for a final release.
    pub pre: Vec<PreIdent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// `yyyymmdd` as a number, `0` when the version has no date suffix.
    pub date: u32,
}

/// Parse a version string, or `None` if it is not one (`"dev"`, `""`, `"1.x"`).
pub fn parse_version(s: &str) -> Option<ParsedVersion> {
    let raw = s.trim();
    if raw.is_empty() {
        return None;
    }

    let mut rest = raw.strip_prefix('v').unwrap_or(raw);

    // Split optional `+commit(-date)` suffix first; `+` cannot appear in release or pre-release.
    let (main_part, commit, date) = match rest.split_once('+') {
        Some((head, build)) => {
            let (commit_str, date_val) = match build.split_once('-') {
                Some((c, d)) => {
                    if d.len() != 8 || !d.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    let date_num = d.parse::<u32>().ok()?;
                    (c, date_num)
                }
                None => (build, 0),
            };
            if commit_str.is_empty() || !commit_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            (head, Some(commit_str.to_ascii_lowercase()), date_val)
        }
        None => (rest, None, 0),
    };

    // Split optional `-pre` suffix. Release has only digits and dots.
    rest = main_part;
    let (rel_str, pre) = match rest.split_once('-') {
        Some((rel, pre_str)) => {
            if pre_str.is_empty()
                || !pre_str
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return None;
            }
            let pre_vec = pre_str
                .split('.')
                .map(|p| {
                    if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())
                        && let Ok(n) = p.parse::<u64>()
                    {
                        PreIdent::Num(n)
                    } else {
                        PreIdent::Str(p.to_string())
                    }
                })
                .collect();
            (rel, pre_vec)
        }
        None => (rest, Vec::new()),
    };

    // Release: `\d+(?:\.\d+){0,3}` (1 to 4 non-empty ASCII-digit segments).
    let segs: Vec<&str> = rel_str.split('.').collect();
    if segs.is_empty() || segs.len() > 4 {
        return None;
    }
    let mut release = Vec::with_capacity(segs.len());
    for seg in segs {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        release.push(seg.parse::<u64>().ok()?);
    }

    Some(ParsedVersion {
        raw: raw.to_string(),
        release,
        pre,
        commit,
        date,
    })
}

fn compare_pre(a: &[PreIdent], b: &[PreIdent]) -> Ordering {
    if a.is_empty() && b.is_empty() {
        return Ordering::Equal;
    }
    if a.is_empty() {
        return Ordering::Greater; // a final release is newer than its pre-releases
    }
    if b.is_empty() {
        return Ordering::Less;
    }
    for i in 0..a.len().max(b.len()) {
        match (a.get(i), b.get(i)) {
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x == y {
                    continue;
                }
                return match (x, y) {
                    (PreIdent::Num(nx), PreIdent::Num(ny)) => nx.cmp(ny),
                    (PreIdent::Num(_), PreIdent::Str(_)) => Ordering::Less,
                    (PreIdent::Str(_), PreIdent::Num(_)) => Ordering::Greater,
                    (PreIdent::Str(sx), PreIdent::Str(sy)) => sx.cmp(sy),
                };
            }
        }
    }
    Ordering::Equal
}

pub fn compare_parsed(a: &ParsedVersion, b: &ParsedVersion) -> Ordering {
    for i in 0..a.release.len().max(b.release.len()) {
        let x = a.release.get(i).copied().unwrap_or(0);
        let y = b.release.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }
    compare_pre(&a.pre, &b.pre).then_with(|| a.date.cmp(&b.date))
}

/// `-1` / `0` / `1` for `a < b` / equal / `a > b`. Errors when either string is not a version.
pub fn compare_versions(a: &str, b: &str) -> CoreResult<i32> {
    let pa = parse_version(a).ok_or_else(|| CoreError::InvalidInput(format!("not a version: {a}")))?;
    let pb = parse_version(b).ok_or_else(|| CoreError::InvalidInput(format!("not a version: {b}")))?;
    Ok(match compare_parsed(&pa, &pb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    })
}

/// True if `candidate` is strictly newer than `current`. False when either is not a version.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => compare_parsed(&a, &b) == Ordering::Greater,
        _ => false,
    }
}

/// `"0.1.0+b7cd9fc4-20261106"` -> `"0.1.0 (2026-11-06)"` for the UI; unparseable text is returned as is.
pub fn display_version(s: &str) -> String {
    let Some(p) = parse_version(s) else {
        return s.to_string();
    };
    let mut rel = p
        .release
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".");
    if !p.pre.is_empty() {
        rel.push('-');
        rel.push_str(
            &p.pre
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("."),
        );
    }
    if p.date == 0 {
        rel
    } else {
        let ds = p.date.to_string();
        let p1 = ds.get(0..4).unwrap_or(&ds);
        let p2 = ds.get(4..6).unwrap_or("");
        let p3 = ds.get(6..8).unwrap_or("");
        format!("{rel} ({p1}-{p2}-{p3})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_build_stamp_and_rejects_non_versions() {
        let p = parse_version("0.1.0+b7cd9fc4-20261106").unwrap();
        assert_eq!(p.release, vec![0, 1, 0]);
        assert_eq!(p.commit.as_deref(), Some("b7cd9fc4"));
        assert_eq!(p.date, 20261106);
        assert!(p.pre.is_empty());

        assert_eq!(parse_version("dev"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("1.x"), None);
        assert_eq!(parse_version("1.0.0-"), None);
        assert_eq!(parse_version("1.0.0+"), None);
        assert_eq!(parse_version("1.0.0+abc-123"), None);
        assert!(parse_version("v1.2.3.4").is_some());
    }

    #[test]
    fn release_part_is_numeric_not_textual() {
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(!is_newer("1.9.0", "1.10.0"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert_eq!(compare_versions("1.0", "1.0.0").unwrap(), 0);
        assert!(is_newer("1.0.1", "1.0"));
    }

    #[test]
    fn same_release_commit_date_orders_by_date_not_commit() {
        assert!(is_newer("0.1.0+aaaaaaaa-20261107", "0.1.0+b7cd9fc4-20261106"));
        assert!(!is_newer("0.1.0+aaaaaaaa-20261105", "0.1.0+b7cd9fc4-20261106"));
        assert!(!is_newer("0.1.0+ffffffff-20261106", "0.1.0+00000000-20261106"));
        assert_eq!(
            compare_versions("0.1.0+ffffffff-20261106", "0.1.0+00000000-20261106").unwrap(),
            0
        );
        assert!(is_newer("0.1.0+aaaaaaaa-20261106", "0.1.0"));
    }

    #[test]
    fn higher_release_beats_later_date() {
        assert!(is_newer("0.2.0+aaaaaaaa-20260101", "0.1.0+bbbbbbbb-20261231"));
    }

    #[test]
    fn prereleases_sort_below_final_release() {
        assert!(is_newer("0.2.0", "0.2.0-beta.1"));
        assert!(is_newer("0.2.0-beta.2", "0.2.0-beta.1"));
        assert!(is_newer("0.2.0-beta.10", "0.2.0-beta.9"));
        assert!(is_newer("0.2.0-rc.1", "0.2.0-beta.9"));
        assert!(is_newer("0.2.0-beta.1", "0.1.9"));
        assert!(!is_newer("0.2.0-1", "0.2.0-alpha")); // numeric sorts before text
        assert!(is_newer("0.2.0-alpha", "0.2.0-1"));
    }

    #[test]
    fn dev_build_is_never_updated() {
        assert!(!is_newer("9.9.9", "dev"));
        assert!(!is_newer("dev", "0.1.0"));
        let err = compare_versions("dev", "0.1.0").unwrap_err();
        assert!(err.to_string().contains("not a version: dev"));
    }

    #[test]
    fn display_formats_correctly() {
        assert_eq!(display_version("0.1.0+b7cd9fc4-20261106"), "0.1.0 (2026-11-06)");
        assert_eq!(display_version("0.2.0-beta.1"), "0.2.0-beta.1");
        assert_eq!(display_version("dev"), "dev");
    }
}
