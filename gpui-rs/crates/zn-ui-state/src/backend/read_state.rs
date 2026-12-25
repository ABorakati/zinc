//! Which items show an "unread" dot, kept in `read-state.json` the way the old app kept it
//! (`gpui-ui/src/readState.ts`).
//!
//! The file holds `{ "_version": 1, "_installedAt": "<time>", "_enabled": true, "items": { "<key>": true|false } }`.
//! `true` means the person read the item, `false` means they marked it unread. An item with no
//! entry shows the dot only when it was added after `_installedAt`, so a library that existed
//! before the feature does not start with a dot on every row. The first Zinc version wrote
//! `{ "read": ["<key>", …] }`; that is still read.

use std::collections::{BTreeMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(any(not(target_arch = "wasm32"), test))]
use serde_json::{Value, json};

use super::AppState;

/// The read-state file as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadStateFile {
    pub installed_at: String,
    pub enabled: bool,
    pub items: BTreeMap<String, bool>,
}

/// What the app remembers besides the set of items marked read (`AppState::read_keys`).
#[derive(Debug, Clone, Default)]
pub struct ReadMeta {
    /// Items the person marked unread.
    pub unread_keys: HashSet<String>,
    /// When the file was first made, as written in it.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub installed_at: String,
    /// `installed_at` in milliseconds since 1970 (0 when it cannot be read).
    pub installed_at_ms: i64,
    /// The file's `_enabled`: when false no item shows a dot.
    pub enabled: bool,
}

/// Read the text of a read-state file. `None` when it is not a JSON object or list.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub fn parse_read_state(raw: &str, now_iso: &str) -> Option<ReadStateFile> {
    let value: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let mut items = BTreeMap::new();
    match &value {
        Value::Array(keys) => {
            for k in keys.iter().filter_map(Value::as_str) {
                items.insert(k.to_owned(), true);
            }
            Some(ReadStateFile {
                installed_at: now_iso.to_owned(),
                enabled: true,
                items,
            })
        }
        Value::Object(map) => {
            let installed_at = map
                .get("_installedAt")
                .or_else(|| map.get("installedAt"))
                .and_then(Value::as_str)
                .unwrap_or(now_iso)
                .to_owned();
            let enabled = map
                .get("_enabled")
                .or_else(|| map.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if let Some(Value::Object(list)) = map.get("items") {
                for (k, v) in list {
                    if let Some(b) = v.as_bool() {
                        items.insert(k.clone(), b);
                    }
                }
            }
            // Zinc's first file: `{ "read": [keys] }`.
            if let Some(Value::Array(keys)) = map.get("read") {
                for k in keys.iter().filter_map(Value::as_str) {
                    items.entry(k.to_owned()).or_insert(true);
                }
            }
            // The oldest files kept the marks at the top level.
            for (k, v) in map {
                let special = k.starts_with('_')
                    || matches!(k.as_str(), "items" | "read" | "installedAt" | "enabled" | "version");
                if let (false, Some(b)) = (special, v.as_bool()) {
                    items.insert(k.clone(), b);
                }
            }
            Some(ReadStateFile {
                installed_at,
                enabled,
                items,
            })
        }
        _ => None,
    }
}

/// The text of a read-state file.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub fn render_read_state(file: &ReadStateFile) -> String {
    let items: serde_json::Map<String, Value> = file
        .items
        .iter()
        .map(|(k, v)| (k.clone(), Value::Bool(*v)))
        .collect();
    serde_json::to_string_pretty(&json!({
        "_version": 1,
        "_installedAt": file.installed_at,
        "_enabled": file.enabled,
        "items": items,
    }))
    .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_read_state(path: &Path) -> Option<ReadStateFile> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_read_state(&raw, &zn_base::util::format_iso_utc(zn_ops::maintenance::now_ms()))
}

#[cfg(target_arch = "wasm32")]
pub fn load_read_state(_path: &std::path::Path) -> Option<ReadStateFile> {
    None
}

/// Write the file through a temporary file and a rename, so a mark made just before exit is
/// never lost or half written.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_read_state(path: &Path, file: &ReadStateFile) -> std::io::Result<()> {
    use std::time::{SystemTime, UNIX_EPOCH};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = path.with_file_name(format!(
        "{}.{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("read-state.json"),
        std::process::id(),
        nanos
    ));
    std::fs::write(&temp, render_read_state(file))?;
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub fn save_read_state(_path: &std::path::Path, _file: &ReadStateFile) -> std::io::Result<()> {
    Ok(())
}

/// Days since 1970-01-01 for a calendar date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Milliseconds since 1970 for `2024-03-05T10:20:30.123Z`, `2024-03-05 10:20:30` (taken as UTC)
/// or `2024-03-05`. 0 when the text is not a date.
pub fn parse_date_ms(text: &str) -> i64 {
    let s = text.trim();
    let b = s.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse::<i64>().ok())
            .flatten()
    };
    let (Some(y), Some(mo), Some(d)) = (digits(0, 4), digits(5, 2), digits(8, 2)) else {
        return 0;
    };
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return 0;
    }
    let mut ms = days_from_civil(y, mo, d) * 86_400_000;
    if matches!(b.get(10), Some(b'T' | b' ')) {
        if let (Some(h), Some(mi)) = (digits(11, 2), digits(14, 2)) {
            ms += (h * 3600 + mi * 60) * 1000;
            if b.get(16) == Some(&b':') {
                if let Some(sec) = digits(17, 2) {
                    ms += sec * 1000;
                }
                if b.get(19) == Some(&b'.') {
                    let frac: String = s[20..].chars().take_while(char::is_ascii_digit).take(3).collect();
                    if !frac.is_empty() {
                        ms += format!("{frac:0<3}").parse::<i64>().unwrap_or(0);
                    }
                }
            }
            // A zone like `+02:00` or `-0500` moves the time to UTC.
            if let Some(pos) = s[16..].find(['+', '-']).map(|p| p + 16) {
                let zone = &s[pos + 1..];
                let (zh, zm) = (
                    zone.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                    zone.get(2..).map(|v| v.trim_start_matches(':')).and_then(|v| v.get(0..2)).and_then(|v| v.parse::<i64>().ok()),
                );
                if let Some(zh) = zh {
                    let offset = (zh * 60 + zm.unwrap_or(0)) * 60_000;
                    if s.as_bytes()[pos] == b'+' {
                        ms -= offset;
                    } else {
                        ms += offset;
                    }
                }
            }
        }
    }
    ms
}

/// Load the read marks for a library window: the keys marked read, and the rest of the state.
/// A first run in a normal library records "now" as the install time and writes the file at
/// once, so the time survives a restart. A demo library treats every item as new.
pub fn open_read_state(path: Option<&std::path::Path>, is_demo: bool) -> (HashSet<String>, ReadMeta) {
    let now_iso = zn_base::util::format_iso_utc(zn_ops::maintenance::now_ms());
    let loaded = if is_demo {
        None
    } else {
        path.and_then(load_read_state)
    };
    let fresh = loaded.is_none();
    let file = loaded.unwrap_or_else(|| ReadStateFile {
        installed_at: if is_demo {
            "1970-01-01T00:00:00.000Z".to_owned()
        } else {
            now_iso
        },
        enabled: true,
        items: BTreeMap::new(),
    });
    if fresh && !is_demo {
        if let Some(p) = path {
            let _ = save_read_state(p, &file);
        }
    }
    let mut read = HashSet::with_capacity(file.items.len());
    let mut unread = HashSet::new();
    for (k, v) in file.items {
        if v {
            read.insert(k);
        } else {
            unread.insert(k);
        }
    }
    let meta = ReadMeta {
        unread_keys: unread,
        installed_at_ms: parse_date_ms(&file.installed_at),
        installed_at: file.installed_at,
        enabled: file.enabled,
    };
    (read, meta)
}

impl AppState {
    /// The file as the app holds it now.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn read_state_snapshot(&self) -> ReadStateFile {
        let mut items = BTreeMap::new();
        for k in &self.persistence_rt.read_meta.unread_keys {
            items.insert(k.clone(), false);
        }
        for k in &self.read_keys {
            items.insert(k.clone(), true);
        }
        ReadStateFile {
            installed_at: self.persistence_rt.read_meta.installed_at.clone(),
            enabled: self.persistence_rt.read_meta.enabled,
            items,
        }
    }

    /// Mark items read or unread in memory. Returns whether anything changed.
    pub fn set_keys_read(&mut self, keys: &[String], read: bool) -> bool {
        let mut changed = false;
        for k in keys {
            if read {
                changed |= self.read_keys.insert(k.clone());
                changed |= self.persistence_rt.read_meta.unread_keys.remove(k);
            } else {
                changed |= self.read_keys.remove(k);
                changed |= self.persistence_rt.read_meta.unread_keys.insert(k.clone());
            }
        }
        if changed {
            self.item_pane_changed();
        }
        changed
    }

    /// Does this item show an unread dot (ignoring the Settings switch)?
    pub fn key_is_unread(&self, key: &str, date_added: &str) -> bool {
        if !self.persistence_rt.read_meta.enabled || self.read_keys.contains(key) {
            return false;
        }
        if self.persistence_rt.read_meta.unread_keys.contains(key) {
            return true;
        }
        // Never marked: only an item added after the read state began counts as new.
        let added = parse_date_ms(date_added);
        added > 0 && added > self.persistence_rt.read_meta.installed_at_ms
    }

    /// The same as [`key_is_unread`](Self::key_is_unread) for an item shown in the list.
    pub fn is_key_unread_in_list(&self, key: &str) -> bool {
        if !self.persistence_rt.read_meta.enabled || self.read_keys.contains(key) {
            return false;
        }
        if self.persistence_rt.read_meta.unread_keys.contains(key) {
            return true;
        }
        let date = self
            .items
            .iter()
            .find(|i| i.key == key)
            .map(|i| i.date_added.as_str())
            .unwrap_or("");
        let added = parse_date_ms(date);
        added > 0 && added > self.persistence_rt.read_meta.installed_at_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-01-01T00:00:00.000Z";

    #[test]
    fn old_app_file_is_read_with_its_install_time_and_marks() {
        let raw = r#"{"_version":1,"_installedAt":"2025-06-01T08:00:00.000Z","_enabled":false,
            "items":{"AAAA":true,"BBBB":false,"CCCC":"x"}}"#;
        let f = parse_read_state(raw, NOW).unwrap();
        assert_eq!(f.installed_at, "2025-06-01T08:00:00.000Z");
        assert!(!f.enabled);
        assert_eq!(f.items.get("AAAA"), Some(&true));
        assert_eq!(f.items.get("BBBB"), Some(&false));
        assert!(!f.items.contains_key("CCCC"), "only true and false are marks");
    }

    #[test]
    fn first_zinc_file_and_bare_lists_still_load() {
        let f = parse_read_state(r#"{"read":["K1","K2"]}"#, NOW).unwrap();
        assert_eq!(f.items.len(), 2);
        assert_eq!(f.installed_at, NOW);
        let g = parse_read_state(r#"["K3"]"#, NOW).unwrap();
        assert_eq!(g.items.get("K3"), Some(&true));
        let h = parse_read_state(r#"{"K9":false,"_x":true,"installedAt":"2020-01-01"}"#, NOW).unwrap();
        assert_eq!(h.items.get("K9"), Some(&false));
        assert!(!h.items.contains_key("_x"));
        assert_eq!(h.installed_at, "2020-01-01");
        assert!(parse_read_state("not json", NOW).is_none());
    }

    #[test]
    fn rendered_file_uses_the_old_format() {
        let file = ReadStateFile {
            installed_at: NOW.to_owned(),
            enabled: true,
            items: BTreeMap::from([("K1".to_owned(), true), ("K2".to_owned(), false)]),
        };
        let v: Value = serde_json::from_str(&render_read_state(&file)).unwrap();
        assert_eq!(v["_version"], 1);
        assert_eq!(v["_installedAt"], NOW);
        assert_eq!(v["_enabled"], true);
        assert_eq!(v["items"]["K1"], true);
        assert_eq!(v["items"]["K2"], false);
        assert_eq!(parse_read_state(&render_read_state(&file), "x").unwrap(), file);
    }

    #[test]
    fn dates_parse_in_both_database_and_iso_forms() {
        assert_eq!(parse_date_ms("1970-01-02"), 86_400_000);
        assert_eq!(parse_date_ms("2024-03-05 10:20:30"), parse_date_ms("2024-03-05T10:20:30Z"));
        assert_eq!(
            parse_date_ms("2024-03-05T10:20:30.5Z") - parse_date_ms("2024-03-05T10:20:30Z"),
            500
        );
        assert_eq!(
            parse_date_ms("2024-03-05T12:20:30+02:00"),
            parse_date_ms("2024-03-05T10:20:30Z")
        );
        assert_eq!(parse_date_ms("2024-03-05T10:20:30-05:00") - parse_date_ms("2024-03-05T10:20:30Z"), 5 * 3_600_000);
        assert_eq!(parse_date_ms("2000-03-01") - parse_date_ms("2000-02-28"), 2 * 86_400_000);
        assert_eq!(parse_date_ms("soon"), 0);
        assert_eq!(parse_date_ms(""), 0);
    }
}
