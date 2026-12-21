//! Dynamic plugin blocklist with inclusive SemVer 2.0 range matching and overlay merging.
//!
//! Pure Rust with zero OS or async dependencies; compiles cleanly to `wasm32-unknown-unknown`.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::permissions::semver_compare;

const DEFAULT_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    DEFAULT_SCHEMA_VERSION
}

/// Severity of a plugin blocklist match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockSeverity {
    /// Plugin must not load or be installed.
    #[default]
    Hard,
    /// Plugin triggers a warning / user confirmation, or is flagged as degraded.
    Soft,
}

/// A single blocked plugin ID and optional inclusive SemVer version range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginBlocklistEntry {
    pub id: String,
    #[serde(default, alias = "min_version", skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, alias = "max_version", skip_serializing_if = "Option::is_none")]
    pub max_version: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub severity: BlockSeverity,
}

impl PluginBlocklistEntry {
    fn normalized_key(&self) -> (String, Option<String>, Option<String>) {
        (
            self.id.trim().to_ascii_lowercase(),
            self.min_version.as_deref().map(|s| s.trim().to_owned()),
            self.max_version.as_deref().map(|s| s.trim().to_owned()),
        )
    }

    fn matches(&self, plugin_id: &str, version: &str) -> bool {
        if !self.id.trim().eq_ignore_ascii_case(plugin_id.trim()) {
            return false;
        }
        let ver = version.trim();
        if let Some(min) = self.min_version.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if semver_compare(ver, min) == Ordering::Less {
                return false;
            }
        }
        if let Some(max) = self.max_version.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if semver_compare(ver, max) == Ordering::Greater {
                return false;
            }
        }
        true
    }
}

/// Parsed plugin blocklist document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginBlocklist {
    #[serde(default = "default_schema_version", alias = "schema_version")]
    pub schema_version: u32,
    #[serde(default, alias = "updated_at", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub entries: Vec<PluginBlocklistEntry>,
}

impl Default for PluginBlocklist {
    fn default() -> Self {
        Self::default_empty()
    }
}

impl PluginBlocklist {
    /// Returns an empty blocklist at the current schema version.
    pub fn default_empty() -> Self {
        Self {
            schema_version: DEFAULT_SCHEMA_VERSION,
            updated_at: None,
            entries: Vec::new(),
        }
    }

    /// Parses and validates a blocklist document from JSON.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let list: Self = serde_json::from_str(raw)
            .map_err(|e| format!("invalid plugin blocklist JSON: {e}"))?;
        if list.schema_version == 0 {
            return Err("unsupported plugin blocklist schemaVersion: 0".to_owned());
        }
        for (idx, entry) in list.entries.iter().enumerate() {
            if entry.id.trim().is_empty() {
                return Err(format!("blocklist entry {idx} has an empty plugin id"));
            }
            if entry.reason.trim().is_empty() {
                return Err(format!(
                    "blocklist entry {} ({}) has an empty reason",
                    idx,
                    entry.id.trim()
                ));
            }
            if let (Some(min), Some(max)) = (
                entry.min_version.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                entry.max_version.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                if semver_compare(min, max) == Ordering::Greater {
                    return Err(format!(
                        "blocklist entry {} ({}) has minVersion ({min}) > maxVersion ({max})",
                        idx,
                        entry.id.trim()
                    ));
                }
            }
        }
        Ok(list)
    }

    /// Looks up a matching blocklist entry for `(plugin_id, version)`.
    ///
    /// Plugin ID comparison is ASCII case-insensitive. Version bounds `[min_version, max_version]`
    /// are inclusive and evaluated using SemVer 2.0 ordering; `None` means unbounded.
    /// If multiple entries match, a `Hard` block takes precedence over a `Soft` block.
    pub fn check_plugin(&self, plugin_id: &str, version: &str) -> Option<&PluginBlocklistEntry> {
        let mut best: Option<&PluginBlocklistEntry> = None;
        for entry in &self.entries {
            if !entry.matches(plugin_id, version) {
                continue;
            }
            if entry.severity == BlockSeverity::Hard {
                return Some(entry);
            }
            if best.is_none() {
                best = Some(entry);
            }
        }
        best
    }

    /// Merges an updated remote or local overlay blocklist over `self` in place.
    ///
    /// Overlay entries with the same normalized `(id, min_version, max_version)` replace
    /// the corresponding base entry; new overlay entries are appended.
    pub fn merge_overlay(&mut self, overlay: Self) {
        self.schema_version = self.schema_version.max(overlay.schema_version);
        if overlay.updated_at.is_some() {
            self.updated_at = overlay.updated_at;
        }
        for entry in overlay.entries {
            let key = entry.normalized_key();
            if let Some(existing) = self.entries.iter_mut().find(|e| e.normalized_key() == key) {
                *existing = entry;
            } else {
                self.entries.push(entry);
            }
        }
    }

    /// Returns a new blocklist formed by merging `overlay` on top of `self`.
    pub fn merged_with(&self, overlay: &Self) -> Self {
        let mut merged = self.clone();
        merged.merge_overlay(overlay.clone());
        merged
    }

    /// Parses `overlay_raw` as JSON and merges it on top of `self`.
    pub fn merge_json(&self, overlay_raw: &str) -> Result<Self, String> {
        let overlay = Self::from_json(overlay_raw)?;
        Ok(self.merged_with(&overlay))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_blocklist() -> PluginBlocklist {
        PluginBlocklist {
            schema_version: 1,
            updated_at: Some("2026-12-01T00:00:00Z".into()),
            entries: vec![
                PluginBlocklistEntry {
                    id: "com.example.exact".into(),
                    min_version: Some("1.2.3".into()),
                    max_version: Some("1.2.3".into()),
                    reason: "Exact bad build".into(),
                    url: Some("https://example.org/advisory/1".into()),
                    severity: BlockSeverity::Hard,
                },
                PluginBlocklistEntry {
                    id: "com.example.range".into(),
                    min_version: Some("0.9.0".into()),
                    max_version: Some("0.10.0".into()),
                    reason: "Affected range".into(),
                    url: None,
                    severity: BlockSeverity::Soft,
                },
                PluginBlocklistEntry {
                    id: "com.example.unbounded".into(),
                    min_version: None,
                    max_version: None,
                    reason: "Malware".into(),
                    url: Some("https://example.org/advisory/2".into()),
                    severity: BlockSeverity::Hard,
                },
                PluginBlocklistEntry {
                    id: "com.example.minonly".into(),
                    min_version: Some("2.0.0".into()),
                    max_version: None,
                    reason: "Broken from 2.0.0 onward".into(),
                    url: None,
                    severity: BlockSeverity::Soft,
                },
                PluginBlocklistEntry {
                    id: "com.example.maxonly".into(),
                    min_version: None,
                    max_version: Some("0.10.0".into()),
                    reason: "Security fix in 0.10.1".into(),
                    url: None,
                    severity: BlockSeverity::Hard,
                },
            ],
        }
    }

    #[test]
    fn default_empty_blocks_nothing() {
        let list = PluginBlocklist::default_empty();
        assert_eq!(list.schema_version, 1);
        assert_eq!(list.updated_at, None);
        assert!(list.entries.is_empty());
        assert_eq!(list.check_plugin("any.plugin", "1.0.0"), None);
    }

    #[test]
    fn exact_version_match_and_neighbors() {
        let list = sample_blocklist();
        let hit = list
            .check_plugin("com.example.exact", "1.2.3")
            .expect("exact version blocked");
        assert_eq!(hit.severity, BlockSeverity::Hard);
        assert_eq!(hit.reason, "Exact bad build");
        assert_eq!(hit.url.as_deref(), Some("https://example.org/advisory/1"));
        assert_eq!(list.check_plugin("com.example.exact", "1.2.2"), None);
        assert_eq!(list.check_plugin("com.example.exact", "1.2.4"), None);
    }

    #[test]
    fn inclusive_ranges_and_semver_ordering() {
        let list = sample_blocklist();
        // 0.10.0 > 0.9.0 in semver (lexicographic comparison would get this wrong).
        assert!(list.check_plugin("com.example.range", "0.9.0").is_some());
        assert!(list.check_plugin("com.example.range", "0.9.9").is_some());
        assert!(list.check_plugin("com.example.range", "0.10.0").is_some());
        assert_eq!(list.check_plugin("com.example.range", "0.8.9"), None);
        assert_eq!(list.check_plugin("com.example.range", "0.10.1"), None);
        assert_eq!(list.check_plugin("com.example.range", "0.11.0"), None);
        // Optional leading 'v' prefix works with semver_compare.
        assert!(list.check_plugin("com.example.range", "v0.10.0").is_some());
        // Prerelease precedes final release.
        assert_eq!(list.check_plugin("com.example.range", "0.9.0-beta.1"), None);
        assert!(list.check_plugin("com.example.range", "0.10.0-rc.1").is_some());
    }

    #[test]
    fn unbounded_and_half_bounded_entries() {
        let list = sample_blocklist();
        assert!(list.check_plugin("com.example.unbounded", "0.0.1").is_some());
        assert!(list.check_plugin("com.example.unbounded", "99.0.0").is_some());

        assert_eq!(list.check_plugin("com.example.minonly", "1.9.9"), None);
        assert!(list.check_plugin("com.example.minonly", "2.0.0").is_some());
        assert!(list.check_plugin("com.example.minonly", "10.0.0").is_some());

        assert!(list.check_plugin("com.example.maxonly", "0.9.0").is_some());
        assert!(list.check_plugin("com.example.maxonly", "0.10.0").is_some());
        assert_eq!(list.check_plugin("com.example.maxonly", "0.10.1"), None);
    }

    #[test]
    fn case_insensitive_ids_and_hard_precedence() {
        let mut list = PluginBlocklist::default_empty();
        list.entries.push(PluginBlocklistEntry {
            id: "Com.Example.Dual".into(),
            min_version: None,
            max_version: None,
            reason: "Soft warning".into(),
            url: None,
            severity: BlockSeverity::Soft,
        });
        list.entries.push(PluginBlocklistEntry {
            id: "com.example.dual".into(),
            min_version: Some("1.0.0".into()),
            max_version: Some("1.9.9".into()),
            reason: "Critical vulnerability".into(),
            url: None,
            severity: BlockSeverity::Hard,
        });

        let hit_hard = list
            .check_plugin("COM.EXAMPLE.DUAL", "1.5.0")
            .expect("hard block wins");
        assert_eq!(hit_hard.severity, BlockSeverity::Hard);
        assert_eq!(hit_hard.reason, "Critical vulnerability");

        let hit_soft = list
            .check_plugin("  com.example.dual  ", "2.0.0")
            .expect("soft block fallback");
        assert_eq!(hit_soft.severity, BlockSeverity::Soft);
        assert_eq!(hit_soft.reason, "Soft warning");
    }

    #[test]
    fn from_json_accepts_camel_and_snake_case_and_defaults_severity_hard() {
        let raw = r#"{
            "schema_version": 1,
            "updated_at": "2026-12-20T12:00:00Z",
            "entries": [
                {
                    "id": "org.test.a",
                    "min_version": "0.1.0",
                    "max_version": "0.2.0",
                    "reason": "Known crash"
                },
                {
                    "id": "org.test.b",
                    "minVersion": "1.0.0",
                    "reason": "Deprecated API",
                    "severity": "soft",
                    "url": "https://example.org/b"
                }
            ]
        }"#;
        let list = PluginBlocklist::from_json(raw).unwrap();
        assert_eq!(list.schema_version, 1);
        assert_eq!(list.updated_at.as_deref(), Some("2026-12-20T12:00:00Z"));
        let a = list.check_plugin("org.test.a", "0.1.5").unwrap();
        assert_eq!(a.severity, BlockSeverity::Hard);
        let b = list.check_plugin("org.test.b", "1.0.0").unwrap();
        assert_eq!(b.severity, BlockSeverity::Soft);
        assert_eq!(b.url.as_deref(), Some("https://example.org/b"));
    }

    #[test]
    fn from_json_rejects_invalid_documents() {
        assert!(PluginBlocklist::from_json("not json").is_err());
        assert!(PluginBlocklist::from_json(r#"{"schemaVersion": 0, "entries": []}"#).is_err());
        assert!(
            PluginBlocklist::from_json(r#"{"entries": [{"id": "", "reason": "bad"}]}"#).is_err()
        );
        assert!(
            PluginBlocklist::from_json(r#"{"entries": [{"id": "a.b", "reason": "   "}]}"#).is_err()
        );
        assert!(
            PluginBlocklist::from_json(r#"{"entries": [{"id": "a.b"}]}"#).is_err()
        );
        assert!(
            PluginBlocklist::from_json(
                r#"{"entries": [{"id": "a.b", "minVersion": "0.10.0", "maxVersion": "0.9.0", "reason": "inverted"}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn merge_json_overrides_matching_entries_and_preserves_others() {
        let base = sample_blocklist();
        let overlay = r#"{
            "schemaVersion": 2,
            "updatedAt": "2026-12-21T00:00:00Z",
            "entries": [
                {
                    "id": "COM.EXAMPLE.RANGE",
                    "minVersion": "0.9.0",
                    "maxVersion": "0.10.0",
                    "reason": "Upgraded to hard block",
                    "url": "https://example.org/advisory/3",
                    "severity": "hard"
                },
                {
                    "id": "com.example.new",
                    "reason": "Newly discovered issue",
                    "severity": "soft"
                }
            ]
        }"#;
        let merged = base.merge_json(overlay).unwrap();
        assert_eq!(merged.schema_version, 2);
        assert_eq!(merged.updated_at.as_deref(), Some("2026-12-21T00:00:00Z"));
        assert_eq!(merged.entries.len(), base.entries.len() + 1);

        let updated = merged.check_plugin("com.example.range", "0.10.0").unwrap();
        assert_eq!(updated.severity, BlockSeverity::Hard);
        assert_eq!(updated.reason, "Upgraded to hard block");
        assert_eq!(
            updated.url.as_deref(),
            Some("https://example.org/advisory/3")
        );

        assert!(merged.check_plugin("com.example.exact", "1.2.3").is_some());
        let added = merged.check_plugin("com.example.new", "0.1.0").unwrap();
        assert_eq!(added.severity, BlockSeverity::Soft);

        assert!(base.merge_json("{bad").is_err());
    }
}
