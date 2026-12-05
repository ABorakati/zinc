//! Per-plugin permission records in `grants.json`: what the user *allowed* and what they were
//! already *shown*, matching the old `plugin-host/src/permissions/store.ts`.
//!
//! File shape (one entry per plugin, written by this app and by the old app alike):
//!
//! ```json
//! { "my.plugin": { "granted": ["library.read", "net.hosts:api.crossref.org"], "seen": ["library.read"] } }
//! ```
//!
//! `seen` is what a prompt listed for that plugin. An update that declares a required
//! permission that is not in `seen` (or that turns an optional permission into a required one
//! without it being granted) asks again before it runs; that is the old `ApprovalDiff`.
//!
//! The previous Rust build wrote `{ "capabilities": [...], "netHosts": [...] }` with everything
//! it found declared granted at discovery. Such an entry is read as "granted, and shown", so
//! upgrading the app never re-asks for a permission the user already had working.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_plugin_sup::{optional_ids, required_ids, DeclaredPermissions, Grants, NET_PREFIX};

/// What the user allowed for one plugin, and every id they were shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantRecord {
    /// Allowed ids: capability ids and `net.hosts:<entry>`, required and optional alike.
    #[serde(default)]
    pub granted: Vec<String>,
    /// The ids a prompt listed for this plugin (`seen` in the old app).
    #[serde(default)]
    pub seen: Vec<String>,
}

impl GrantRecord {
    /// A record for what the previous Rust build granted with no prompt: every declared id was
    /// granted at discovery, so every declared id counts as shown.
    pub fn from_grants(grants: &Grants, declared: &DeclaredPermissions) -> Self {
        let mut record = Self {
            granted: flatten_permission_ids(grants),
            seen: all_declared_ids(declared),
        };
        record.normalize();
        record
    }

    /// The allowed ids a manifest still declares: a permission the plugin dropped in an update is
    /// gone with it. A plugin with no record gets nothing.
    pub fn grants_for(&self, declared: &DeclaredPermissions) -> Grants {
        let allowed: Vec<String> = all_declared_ids(declared);
        let kept: Vec<String> = self
            .granted
            .iter()
            .filter(|p| allowed.iter().any(|a| a == *p))
            .cloned()
            .collect();
        split_permission_ids(&kept)
    }

    /// `true` when this id is in `granted`.
    pub fn is_granted(&self, id: &str) -> bool {
        self.granted.iter().any(|p| p == id)
    }

    /// `true` when a prompt already listed this id for the plugin.
    pub fn has_seen(&self, id: &str) -> bool {
        self.seen.iter().any(|p| p == id)
    }

    /// Adds an allowed id (no-op when it is already allowed).
    pub fn grant(&mut self, id: &str) {
        if !self.is_granted(id) {
            self.granted.push(id.to_owned());
            self.normalize();
        }
    }

    /// Drops an allowed id.
    pub fn revoke(&mut self, id: &str) {
        self.granted.retain(|p| p != id);
    }

    /// Marks the required ids of this plugin as shown, keeping ids it no longer declares in
    /// `seen` (an update that brings one back must not prompt again).
    pub fn remember_shown(&mut self, declared: &DeclaredPermissions) {
        let mut required = required_ids(declared);
        required.extend(optional_ids(declared));
        for id in required {
            if !self.has_seen(&id) {
                self.seen.push(id);
            }
        }
        self.normalize();
    }

    /// The ids an update is compared with: everything allowed or shown already, so an upgrade
    /// only asks about what it really added.
    pub fn seen_or_granted(&self) -> Vec<String> {
        let mut out: Vec<String> = self.seen.clone();
        for id in &self.granted {
            if !out.iter().any(|p| p == id) {
                out.push(id.clone());
            }
        }
        out
    }

    fn normalize(&mut self) {
        normalize_ids(&mut self.granted);
        normalize_ids(&mut self.seen);
    }
}

/// Drops duplicates and sorts a permission id list, so the file stays stable between runs.
fn normalize_ids(ids: &mut Vec<String>) {
    ids.sort();
    ids.dedup();
}

/// Every declared id of a manifest (required then optional), the list a prompt shows.
pub fn all_declared_ids(declared: &DeclaredPermissions) -> Vec<String> {
    let mut ids = required_ids(declared);
    ids.extend(optional_ids(declared));
    normalize_ids(&mut ids);
    ids
}

/// `{ "capabilities": [...], "netHosts": [...] }` to flat permission ids (`net.hosts:<entry>`).
pub fn flatten_permission_ids(grants: &Grants) -> Vec<String> {
    let mut out = Vec::with_capacity(grants.capabilities.len() + grants.net_hosts.len());
    out.extend(grants.capabilities.iter().cloned());
    for host in &grants.net_hosts {
        out.push(format!("{NET_PREFIX}{host}"));
    }
    normalize_ids(&mut out);
    out
}

/// Flat permission ids back to `zn_plugin_sup::Grants`.
pub fn split_permission_ids(ids: &[String]) -> Grants {
    let mut capabilities = Vec::new();
    let mut net_hosts = Vec::new();
    for id in ids {
        match id.strip_prefix(NET_PREFIX) {
            Some(entry) => {
                if !net_hosts.iter().any(|h| h == entry) {
                    net_hosts.push(entry.to_owned());
                }
            }
            None => {
                if !capabilities.iter().any(|c| c == id) {
                    capabilities.push(id.clone());
                }
            }
        }
    }
    Grants {
        capabilities,
        net_hosts,
    }
}

/// The whole grant file: one [`GrantRecord`] per plugin id.
pub type GrantMap = BTreeMap<String, GrantRecord>;

/// Reads `grants.json`, accepting both this app's `{granted, seen}` shape and the previous
/// Rust build's `{capabilities, netHosts}` shape. Missing or unreadable files give `None`.
pub fn load_grants_file(path: &Path) -> Option<GrantMap> {
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: BTreeMap<String, Value> = serde_json::from_str(&raw).ok()?;
    let mut out = GrantMap::new();
    for (id, value) in parsed {
        if let Some(record) = grant_record_from_json(&value) {
            out.insert(id, record);
        }
    }
    Some(out)
}

/// Reads one entry of `grants.json` in either shape.
pub fn grant_record_from_json(value: &Value) -> Option<GrantRecord> {
    if value.get("granted").is_some() || value.get("seen").is_some() {
        if let Ok(mut record) = GrantRecord::deserialize(value) {
            record.normalize();
            return Some(record);
        }
    }
    let legacy: Grants = Grants::deserialize(value).ok()?;
    let mut record = GrantRecord {
        granted: flatten_permission_ids(&legacy),
        seen: flatten_permission_ids(&legacy),
    };
    record.normalize();
    Some(record)
}

/// Writes `grants.json` atomically (`<file>.tmp` then rename).
pub fn save_grants_file(path: &Path, map: &GrantMap) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(map).context("failed to serialize grants.json")?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_plugin_sup::declared_permissions;

    fn manifest_json() -> Value {
        json!({
            "id": "net.demo@zinc.test",
            "name": "Net Demo",
            "version": "1.0.0",
            "permissions": {
                "capabilities": ["library.read", "net.use"],
                "net": { "hosts": ["api.crossref.org"] }
            },
            "optional_permissions": {
                "capabilities": ["library.write"],
                "net": { "hosts": ["*.example.org"] }
            }
        })
    }

    fn declared() -> DeclaredPermissions {
        let manifest: zn_plugin_sup::PluginManifest =
            serde_json::from_value(manifest_json()).unwrap();
        declared_permissions(&manifest)
    }

    #[test]
    fn grants_and_seen_round_trip_through_the_file() {
        let tmp = temp_dir("grants-round-trip");
        let path = tmp.join("grants.json");
        let mut map = GrantMap::new();
        let mut record = GrantRecord::default();
        record.grant("library.read");
        record.grant("net.hosts:api.crossref.org");
        record.remember_shown(&declared());
        map.insert("net.demo@zinc.test".to_owned(), record.clone());
        save_grants_file(&path, &map).unwrap();

        let loaded = load_grants_file(&path).expect("grants.json is readable");
        let got = loaded.get("net.demo@zinc.test").expect("entry kept");
        assert_eq!(got.granted, record.granted, "granted ids survive the write");
        assert_eq!(got.seen, record.seen, "shown ids survive the write");

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("\"granted\""),
            "file uses the old granted/seen shape"
        );
        assert!(saved.contains("\"seen\""));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_grants_file_keeps_working_and_counts_as_shown() {
        let tmp = temp_dir("grants-legacy");
        let path = tmp.join("grants.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "net.demo@zinc.test": {
                    "capabilities": ["library.read"],
                    "netHosts": ["api.crossref.org"]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let loaded = load_grants_file(&path).expect("legacy grants.json is readable");
        let record = loaded.get("net.demo@zinc.test").expect("legacy entry kept");
        assert_eq!(
            record.granted,
            vec![
                "library.read".to_owned(),
                "net.hosts:api.crossref.org".to_owned()
            ]
        );
        assert!(
            record.has_seen("library.read"),
            "a permission the previous build granted counts as shown, so it is never asked again"
        );

        let d = declared();
        let grants = record.grants_for(&d);
        assert_eq!(grants.capabilities, vec!["library.read".to_owned()]);
        assert_eq!(grants.net_hosts, vec!["api.crossref.org".to_owned()]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_plugin_dropping_a_permission_loses_its_grant() {
        let tmp = temp_dir("grants-dropped");
        let path = tmp.join("grants.json");
        let mut record = GrantRecord::default();
        record.grant("library.read");
        record.grant("library.write");
        record.grant("net.hosts:*.example.org");
        save_grants_file(
            &path,
            &GrantMap::from([("net.demo@zinc.test".to_owned(), record.clone())]),
        )
        .unwrap();

        let mut narrower = manifest_json();
        narrower["permissions"] = json!({ "capabilities": ["library.read"] });
        narrower["optional_permissions"] = json!({ "net": { "hosts": ["*.example.org"] } });
        let narrow_manifest: zn_plugin_sup::PluginManifest =
            serde_json::from_value(narrower).unwrap();
        let grants = record.grants_for(&declared_permissions(&narrow_manifest));
        assert_eq!(
            grants.capabilities,
            vec!["library.read".to_owned()],
            "a required permission the update no longer declares is not kept granted"
        );
        assert_eq!(grants.net_hosts, vec!["*.example.org".to_owned()]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn revoke_and_grant_keep_the_file_sorted_and_unique() {
        let mut record = GrantRecord::default();
        record.grant("library.read");
        record.grant("library.read");
        record.grant("library.write");
        assert_eq!(
            record.granted,
            vec!["library.read".to_owned(), "library.write".to_owned()]
        );
        record.revoke("library.read");
        assert_eq!(record.granted, vec!["library.write".to_owned()]);
        assert!(!record.is_granted("library.read"));
        assert!(
            !record.has_seen("library.write"),
            "granting does not mean the prompt showed it"
        );
    }

    #[test]
    fn seen_or_granted_joins_both_lists() {
        let mut record = GrantRecord::default();
        record.grant("library.write");
        record.seen = vec!["library.read".to_owned()];
        let ids = record.seen_or_granted();
        assert!(ids.contains(&"library.read".to_owned()));
        assert!(ids.contains(&"library.write".to_owned()));
        assert_eq!(ids.len(), 2);
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zinc-grants-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
