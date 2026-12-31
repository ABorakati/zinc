//! Local, unsynced presentation of collections: colour, icon, user-made section,
//! pin order, plus the sidebar's sort / group choices.
//!
//! 100%-compatible Rust implementation of `gpui-ui/src/sidebar/collectionStyle.ts`
//! and `gpui-ui/src/sidebar/collectionRows.ts`.
//! Sidecar path:
//! - Windows: `%APPDATA%\zotero-next-gpui\collection-style.json`
//! - macOS: `$HOME/Library/Application Support/zotero-next-gpui/collection-style.json`
//! - Linux: `$XDG_CONFIG_HOME/zotero-next-gpui/collection-style.json` (or `$HOME/.config/zotero-next-gpui/collection-style.json`)
//! (overridable via `ZN_COLLECTION_STYLE`; `"off"` disables disk persistence).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zn_db::db::collections::Collection;

/// Sort order for collections within each sibling level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CollectionSortKey {
    #[default]
    #[serde(rename = "name-asc")]
    NameAsc,
    #[serde(rename = "name-desc")]
    NameDesc,
    #[serde(rename = "created")]
    Created,
    #[serde(rename = "modified")]
    Modified,
    #[serde(rename = "items")]
    Items,
}

impl CollectionSortKey {
    pub const ALL: &'static [CollectionSortKey] = &[
        CollectionSortKey::NameAsc,
        CollectionSortKey::NameDesc,
        CollectionSortKey::Created,
        CollectionSortKey::Modified,
        CollectionSortKey::Items,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NameAsc => "name-asc",
            Self::NameDesc => "name-desc",
            Self::Created => "created",
            Self::Modified => "modified",
            Self::Items => "items",
        }
    }

    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::NameAsc => MsgId::StateCollSortNameAsc,
            Self::NameDesc => MsgId::StateCollSortNameDesc,
            Self::Created => MsgId::StateCollSortCreated,
            Self::Modified => MsgId::GroupByDateModified,
            Self::Items => MsgId::StateCollSortItems,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::NameAsc => "Name A–Z",
            Self::NameDesc => "Name Z–A",
            Self::Created => "Date created",
            Self::Modified => "Date modified",
            Self::Items => "Number of items",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "name-asc" => Some(Self::NameAsc),
            "name-desc" => Some(Self::NameDesc),
            "created" => Some(Self::Created),
            "modified" => Some(Self::Modified),
            "items" => Some(Self::Items),
            _ => None,
        }
    }
}

/// Grouping mode for top-level collections in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CollectionGroupKey {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "colour")]
    Colour,
    #[serde(rename = "section")]
    Section,
}

impl CollectionGroupKey {
    pub const ALL: &'static [CollectionGroupKey] = &[
        CollectionGroupKey::None,
        CollectionGroupKey::Colour,
        CollectionGroupKey::Section,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Colour => "colour",
            Self::Section => "section",
        }
    }

    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::None => MsgId::GroupNone,
            Self::Colour => MsgId::StateCollGroupColour,
            Self::Section => MsgId::StateCollGroupSection,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Colour => "By colour",
            Self::Section => "By section",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "colour" => Some(Self::Colour),
            "section" => Some(Self::Section),
            _ => None,
        }
    }
}

/// Exact 8 Quiet Paper collection folder colors: `(id, display_name, hex)`.
pub const COLLECTION_PALETTE: &[(&str, &str, &str)] = &[
    ("blue", "Blue", "#2B5FA8"),
    ("sky", "Sky", "#2E8AB8"),
    ("green", "Green", "#1F7A62"),
    ("amber", "Amber", "#B76A12"),
    ("rust", "Rust", "#C0532E"),
    ("rose", "Rose", "#B2457A"),
    ("violet", "Violet", "#6A4FC8"),
    ("slate", "Slate", "#5F6B7A"),
];

pub fn palette_hex(id: &str) -> Option<&'static str> {
    COLLECTION_PALETTE
        .iter()
        .find(|(cid, _, _)| *cid == id)
        .map(|(_, _, hex)| *hex)
}

pub fn palette_label_tr(id: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    match id {
        "blue" => zn_ui_theme::tr(MsgId::ColorBlue),
        "sky" => zn_ui_theme::tr(MsgId::StateCollColorSky),
        "green" => zn_ui_theme::tr(MsgId::ColorGreen),
        "amber" => zn_ui_theme::tr(MsgId::StateCollColorAmber),
        "rust" => zn_ui_theme::tr(MsgId::StateCollColorRust),
        "rose" => zn_ui_theme::tr(MsgId::StateCollColorRose),
        "violet" => zn_ui_theme::tr(MsgId::ColorViolet),
        "slate" => zn_ui_theme::tr(MsgId::StateCollColorSlate),
        other => gpui::SharedString::from(other.to_owned()),
    }
}

/// Exact 24 Lucide icons a collection can use (`folder` is the default and not stored).
pub const COLLECTION_ICONS: &[&str] = &[
    "book",
    "book-open",
    "bookmark",
    "star",
    "heart",
    "flag",
    "lightbulb",
    "flask-conical",
    "microscope",
    "brain",
    "graduation-cap",
    "file-text",
    "newspaper",
    "pen-line",
    "archive",
    "inbox",
    "layers",
    "tag",
    "globe",
    "users",
    "briefcase",
    "calendar",
    "target",
    "zap",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

impl CollectionStyle {
    pub fn is_empty(&self) -> bool {
        self.color.is_none() && self.icon.is_none() && self.section.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionStamp {
    pub c: i64,
    pub m: i64,
    pub sig: String,
}

#[derive(Debug, Clone)]
pub struct CollectionStyleStore {
    pub sort: CollectionSortKey,
    pub group: CollectionGroupKey,
    pub sections: Vec<String>,
    pub collapsed: HashSet<String>,
    pub pins: Vec<String>,
    pub styles: HashMap<String, CollectionStyle>,
    pub stamps: HashMap<String, CollectionStamp>,
    pub stamps_seeded: bool,
    path: Option<PathBuf>,
}

impl Default for CollectionStyleStore {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

/// Resolve the sidecar path:
/// - Windows: `%APPDATA%\zotero-next-gpui\collection-style.json`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui/collection-style.json`
/// - Linux: `$XDG_CONFIG_HOME/zotero-next-gpui/collection-style.json` or `$HOME/.config/zotero-next-gpui/collection-style.json`
///
/// `ZN_COLLECTION_STYLE="off"` disables persistence; another non-empty value redirects it.
/// In demo mode, returns `None` unless `ZN_COLLECTION_STYLE` is explicitly set.
#[cfg(target_arch = "wasm32")]
pub fn collection_style_path(_is_demo: bool) -> Option<PathBuf> {
    None
}

/// Resolve the sidecar path:
/// - Windows: `%APPDATA%\zotero-next-gpui\collection-style.json`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui/collection-style.json`
/// - Linux: `$XDG_CONFIG_HOME/zotero-next-gpui/collection-style.json` or `$HOME/.config/zotero-next-gpui/collection-style.json`
///
/// `ZN_COLLECTION_STYLE="off"` disables persistence; another non-empty value redirects it.
/// In demo mode, returns `None` unless `ZN_COLLECTION_STYLE` is explicitly set. `ZN_CONFIG_DIR`
/// (set and not blank) replaces the folder above on every platform and is used as-is.
#[cfg(not(target_arch = "wasm32"))]
pub fn collection_style_path(is_demo: bool) -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_COLLECTION_STYLE") {
        let trimmed = env.trim();
        if trimmed == "off" {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if is_demo {
        return None;
    }
    if let Some(dir) = zn_ui_theme::platform::config_dir_override() {
        return Some(dir.join("collection-style.json"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("zotero-next-gpui")
                        .join("collection-style.json"),
                );
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("AppData")
                        .join("Roaming")
                        .join("zotero-next-gpui")
                        .join("collection-style.json"),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("Library")
                        .join("Application Support")
                        .join("zotero-next-gpui")
                        .join("collection-style.json"),
                );
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("zotero-next-gpui")
                        .join("collection-style.json"),
                );
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join(".config")
                        .join("zotero-next-gpui")
                        .join("collection-style.json"),
                );
            }
        }
    }
    None
}

impl CollectionStyleStore {
    pub fn new_in_memory() -> Self {
        Self {
            sort: CollectionSortKey::NameAsc,
            group: CollectionGroupKey::None,
            sections: Vec::new(),
            collapsed: HashSet::new(),
            pins: Vec::new(),
            styles: HashMap::new(),
            stamps: HashMap::new(),
            stamps_seeded: false,
            path: None,
        }
    }

    pub fn with_path(mut self, path: Option<PathBuf>) -> Self {
        self.path = path;
        self
    }

    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    /// Load from a sidecar JSON file, falling back to defaults on missing or invalid data.
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut store = Self::new_in_memory();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ref p) = path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                store = Self::from_json_str(&raw);
            }
        }
        store.path = path;
        store
    }

    /// Parse defensively matching `parseStyleData` in `collectionStyle.ts`.
    pub fn from_json_str(raw: &str) -> Self {
        let mut d = Self::new_in_memory();
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
            return d;
        };

        if let Some(Value::Object(prefs)) = map.get("prefs") {
            if let Some(s) = prefs.get("sort").and_then(Value::as_str).and_then(CollectionSortKey::parse) {
                d.sort = s;
            }
            if let Some(g) = prefs.get("group").and_then(Value::as_str).and_then(CollectionGroupKey::parse) {
                d.group = g;
            }
        }

        if let Some(Value::Array(arr)) = map.get("sections") {
            if arr.iter().all(Value::is_string) {
                let mut seen = HashSet::new();
                for v in arr {
                    if let Some(s) = v.as_str() {
                        if seen.insert(s.to_owned()) {
                            d.sections.push(s.to_owned());
                        }
                    }
                }
            }
        }

        if let Some(Value::Array(arr)) = map.get("collapsed") {
            if arr.iter().all(Value::is_string) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        d.collapsed.insert(s.to_owned());
                    }
                }
            }
        }

        if let Some(Value::Array(arr)) = map.get("pins") {
            if arr.iter().all(Value::is_string) {
                let mut seen = HashSet::new();
                for v in arr {
                    if let Some(s) = v.as_str() {
                        if seen.insert(s.to_owned()) {
                            d.pins.push(s.to_owned());
                        }
                    }
                }
            }
        }

        if let Some(Value::Object(styles)) = map.get("styles") {
            for (k, v) in styles {
                let Some(obj) = v.as_object() else { continue };
                let mut st = CollectionStyle::default();
                if let Some(c) = obj.get("color").and_then(Value::as_str) {
                    if palette_hex(c).is_some() {
                        st.color = Some(c.to_owned());
                    }
                }
                if let Some(ic) = obj.get("icon").and_then(Value::as_str) {
                    if !ic.is_empty() && ic != "folder" {
                        st.icon = Some(ic.to_owned());
                    }
                }
                if let Some(sec) = obj.get("section").and_then(Value::as_str) {
                    if !sec.is_empty() {
                        st.section = Some(sec.to_owned());
                    }
                }
                if !st.is_empty() {
                    d.styles.insert(k.clone(), st);
                }
            }
        }

        if let Some(Value::Object(stamps)) = map.get("stamps") {
            for (k, v) in stamps {
                let Some(obj) = v.as_object() else { continue };
                let c = obj.get("c").and_then(Value::as_i64);
                let m = obj.get("m").and_then(Value::as_i64);
                let sig = obj.get("sig").and_then(Value::as_str);
                if let (Some(c), Some(m), Some(sig)) = (c, m, sig) {
                    d.stamps.insert(
                        k.clone(),
                        CollectionStamp {
                            c,
                            m,
                            sig: sig.to_owned(),
                        },
                    );
                }
            }
        }

        d.stamps_seeded = map
            .get("stampsSeeded")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        d
    }

    /// Serialize to exact `gpui-ui` `collection-style.json` schema (`_version: 1`).
    pub fn to_json_string(&self) -> serde_json::Result<String> {
        let mut collapsed_sorted: Vec<&String> = self.collapsed.iter().collect();
        collapsed_sorted.sort();
        let out = json!({
            "_version": 1,
            "prefs": {
                "sort": self.sort.as_str(),
                "group": self.group.as_str(),
            },
            "sections": self.sections,
            "collapsed": collapsed_sorted,
            "pins": self.pins,
            "styles": self.styles,
            "stamps": self.stamps,
            "stampsSeeded": self.stamps_seeded,
        });
        serde_json::to_string_pretty(&out)
    }

    /// Atomically write the JSON sidecar to disk (no-op when `path` is `None` or on `wasm32`).
    #[cfg(target_arch = "wasm32")]
    pub fn save_atomic(&self) -> std::io::Result<()> {
        Ok(())
    }

    /// Atomically write the JSON sidecar to disk (no-op when `path` is `None`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_atomic(&self) -> std::io::Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = self
            .to_json_string()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = path.with_file_name(format!(
            "{}.{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("collection-style.json"),
            std::process::id(),
            nanos
        ));
        std::fs::write(&temp, body)?;
        if let Err(err) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        Ok(())
    }

    pub fn style_of(&self, key: &str) -> CollectionStyle {
        self.styles.get(key).cloned().unwrap_or_default()
    }

    pub fn is_pinned(&self, key: &str) -> bool {
        self.pins.iter().any(|k| k == key)
    }

    pub fn toggle_pin(&mut self, key: &str) -> bool {
        if let Some(pos) = self.pins.iter().position(|k| k == key) {
            self.pins.remove(pos);
            false
        } else {
            self.pins.push(key.to_owned());
            true
        }
    }

    pub fn pin(&mut self, key: &str) {
        if !self.is_pinned(key) {
            self.pins.push(key.to_owned());
        }
    }

    pub fn unpin(&mut self, key: &str) {
        self.pins.retain(|k| k != key);
    }

    pub fn set_color(&mut self, key: &str, color: Option<&str>) {
        let valid = color.filter(|c| palette_hex(c).is_some()).map(str::to_owned);
        let entry = self.styles.entry(key.to_owned()).or_default();
        entry.color = valid;
        if entry.is_empty() {
            self.styles.remove(key);
        }
    }

    pub fn set_icon(&mut self, key: &str, icon: Option<&str>) {
        let valid = icon
            .map(str::trim)
            .filter(|ic| !ic.is_empty() && *ic != "folder")
            .map(str::to_owned);
        let entry = self.styles.entry(key.to_owned()).or_default();
        entry.icon = valid;
        if entry.is_empty() {
            self.styles.remove(key);
        }
    }

    pub fn set_section(&mut self, key: &str, section: Option<&str>) {
        let valid = section
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let entry = self.styles.entry(key.to_owned()).or_default();
        entry.section = valid;
        if entry.is_empty() {
            self.styles.remove(key);
        }
    }

    /// Add a user-made section (`false` when empty or duplicate).
    pub fn add_section(&mut self, name: &str) -> bool {
        let n = name.trim();
        if n.is_empty() || self.sections.iter().any(|s| s == n) {
            return false;
        }
        self.sections.push(n.to_owned());
        true
    }

    pub fn rename_section(&mut self, from: &str, to: &str) -> bool {
        let n = to.trim();
        if n.is_empty()
            || n == from
            || self.sections.iter().any(|s| s == n)
            || !self.sections.iter().any(|s| s == from)
        {
            return false;
        }
        for s in &mut self.sections {
            if s == from {
                *s = n.to_owned();
            }
        }
        for st in self.styles.values_mut() {
            if st.section.as_deref() == Some(from) {
                st.section = Some(n.to_owned());
            }
        }
        let old_col = format!("sec:{from}");
        if self.collapsed.remove(&old_col) {
            self.collapsed.insert(format!("sec:{n}"));
        }
        true
    }

    pub fn delete_section(&mut self, name: &str) {
        self.sections.retain(|s| s != name);
        let affected: Vec<String> = self
            .styles
            .iter()
            .filter(|(_, st)| st.section.as_deref() == Some(name))
            .map(|(k, _)| k.clone())
            .collect();
        for k in affected {
            self.set_section(&k, None);
        }
        self.collapsed.remove(&format!("sec:{name}"));
    }

    pub fn set_sort(&mut self, sort: CollectionSortKey) {
        self.sort = sort;
    }

    pub fn set_group(&mut self, group: CollectionGroupKey) {
        self.group = group;
    }

    pub fn toggle_collapsed(&mut self, id: &str) -> bool {
        if self.collapsed.remove(id) {
            false
        } else {
            self.collapsed.insert(id.to_owned());
            true
        }
    }

    pub fn is_collapsed(&self, id: &str) -> bool {
        self.collapsed.contains(id)
    }

    /// Remove all stored style, stamp, and pin data for a deleted collection.
    pub fn forget(&mut self, key: &str) {
        self.styles.remove(key);
        self.stamps.remove(key);
        self.pins.retain(|k| k != key);
    }

    /// Record first-seen / last-changed timestamps for the flat collection list.
    /// First call seeds existing collections with time 0; subsequent calls stamp
    /// newly created collections and collections whose name/parent/item_count changed.
    pub fn sync_stamps(&mut self, collections: &[Collection], now_ms: i64) -> bool {
        if collections.is_empty() {
            return false;
        }
        let mut dirty = false;
        let seed = !self.stamps_seeded;
        for c in collections {
            let sig = format!(
                "{}|{}|{}",
                c.name,
                c.parent_key.as_deref().unwrap_or(""),
                c.item_count
            );
            match self.stamps.get_mut(&c.key) {
                None => {
                    let ts = if seed { 0 } else { now_ms };
                    self.stamps.insert(
                        c.key.clone(),
                        CollectionStamp { c: ts, m: ts, sig },
                    );
                    dirty = true;
                }
                Some(st) if st.sig != sig => {
                    st.sig = sig;
                    st.m = now_ms;
                    dirty = true;
                }
                _ => {}
            }
        }
        if seed {
            self.stamps_seeded = true;
            dirty = true;
        }
        dirty
    }
}

/// Group header row in the flattened Collections sidebar view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionHeaderRow {
    pub id: String,
    pub label: String,
    pub color: Option<String>,
    pub count: usize,
    pub collapsed: bool,
    pub section: Option<String>,
}

/// Collection item row in the flattened Collections sidebar view.
#[derive(Debug, Clone)]
pub struct CollectionItemRow {
    pub id: String,
    pub col: Collection,
    pub depth: usize,
    pub has_children: bool,
    pub pinned_copy: bool,
}

#[derive(Debug, Clone)]
pub enum CollectionListRow {
    Header(CollectionHeaderRow),
    Item(CollectionItemRow),
}

/// Case-insensitive natural string comparison (e.g. `"Paper 2"` < `"Paper 10"`).
pub fn compare_names_natural(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    while let (Some(&ac), Some(&bc)) = (ai.peek(), bi.peek()) {
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let mut an: u128 = 0;
            let mut alen = 0usize;
            while let Some(&d) = ai.peek() {
                if let Some(dig) = d.to_digit(10) {
                    an = an.saturating_mul(10).saturating_add(dig as u128);
                    alen += 1;
                    ai.next();
                } else {
                    break;
                }
            }
            let mut bn: u128 = 0;
            let mut blen = 0usize;
            while let Some(&d) = bi.peek() {
                if let Some(dig) = d.to_digit(10) {
                    bn = bn.saturating_mul(10).saturating_add(dig as u128);
                    blen += 1;
                    bi.next();
                } else {
                    break;
                }
            }
            let ord = an.cmp(&bn).then_with(|| alen.cmp(&blen));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let al = ac.to_ascii_lowercase();
            let bl = bc.to_ascii_lowercase();
            let ord = al.cmp(&bl);
            if ord != Ordering::Equal {
                return ord;
            }
            ai.next();
            bi.next();
        }
    }
    ai.count().cmp(&bi.count()).then_with(|| a.cmp(b))
}

pub fn sort_collections_level<'a>(
    list: &[&'a Collection],
    sort: CollectionSortKey,
    stamps: &HashMap<String, CollectionStamp>,
) -> Vec<&'a Collection> {
    let mut out: Vec<&'a Collection> = list.to_vec();
    match sort {
        CollectionSortKey::NameAsc => {
            out.sort_by(|a, b| compare_names_natural(&a.name, &b.name));
        }
        CollectionSortKey::NameDesc => {
            out.sort_by(|a, b| compare_names_natural(&b.name, &a.name));
        }
        CollectionSortKey::Created => {
            out.sort_by(|a, b| {
                let ca = stamps.get(&a.key).map(|s| s.c).unwrap_or(0);
                let cb = stamps.get(&b.key).map(|s| s.c).unwrap_or(0);
                cb.cmp(&ca).then_with(|| compare_names_natural(&a.name, &b.name))
            });
        }
        CollectionSortKey::Modified => {
            out.sort_by(|a, b| {
                let ma = stamps.get(&a.key).map(|s| s.m).unwrap_or(0);
                let mb = stamps.get(&b.key).map(|s| s.m).unwrap_or(0);
                mb.cmp(&ma).then_with(|| compare_names_natural(&a.name, &b.name))
            });
        }
        CollectionSortKey::Items => {
            out.sort_by(|a, b| {
                b.item_count
                    .cmp(&a.item_count)
                    .then_with(|| compare_names_natural(&a.name, &b.name))
            });
        }
    }
    out
}

/// Build the full ordered list of sidebar rows (Pinned subsection, group headers,
/// sorted top-level and expanded descendant collections) matching `collectionRows.ts`.
pub fn build_collection_rows(
    collections: &[Collection],
    store: &CollectionStyleStore,
    expanded: &HashSet<String>,
) -> Vec<CollectionListRow> {
    let by_key: HashMap<&str, &Collection> = collections
        .iter()
        .map(|c| (c.key.as_str(), c))
        .collect();

    let mut children_map: HashMap<Option<&str>, Vec<&Collection>> = HashMap::new();
    for c in collections {
        let parent = c
            .parent_key
            .as_deref()
            .filter(|pk| by_key.contains_key(pk) && *pk != c.key.as_str());
        children_map.entry(parent).or_default().push(c);
    }

    let mut out = Vec::with_capacity(collections.len() + 8);

    // 1. Pinned subsection (in exact pin order, plain rows with no expanded children).
    let mut seen_pins = HashSet::new();
    let pinned: Vec<&Collection> = store
        .pins
        .iter()
        .filter(|k| seen_pins.insert(k.as_str()))
        .filter_map(|k| by_key.get(k.as_str()).copied())
        .collect();

    if !pinned.is_empty() {
        let collapsed = store.is_collapsed("pinned");
        out.push(CollectionListRow::Header(CollectionHeaderRow {
            id: "pinned".into(),
            label: zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuPinned).to_string(),
            color: None,
            count: pinned.len(),
            collapsed,
            section: None,
        }));
        if !collapsed {
            for c in &pinned {
                out.push(CollectionListRow::Item(CollectionItemRow {
                    id: format!("p:{}", c.key),
                    col: (*c).clone(),
                    depth: 0,
                    has_children: false,
                    pinned_copy: true,
                }));
            }
        }
    }

    fn walk<'a>(
        list: &[&'a Collection],
        depth: usize,
        children_map: &HashMap<Option<&'a str>, Vec<&'a Collection>>,
        store: &CollectionStyleStore,
        expanded: &HashSet<String>,
        visited: &mut HashSet<&'a str>,
        out: &mut Vec<CollectionListRow>,
    ) {
        if depth > 32 {
            return;
        }
        for col in sort_collections_level(list, store.sort, &store.stamps) {
            if !visited.insert(col.key.as_str()) {
                continue;
            }
            let kids = children_map
                .get(&Some(col.key.as_str()))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let has_children = !kids.is_empty();
            out.push(CollectionListRow::Item(CollectionItemRow {
                id: format!("c:{}", col.key),
                col: (*col).clone(),
                depth,
                has_children,
                pinned_copy: false,
            }));
            if has_children && expanded.contains(&col.key) {
                walk(kids, depth + 1, children_map, store, expanded, visited, out);
            }
        }
    }

    let roots: Vec<&Collection> = children_map
        .get(&None)
        .cloned()
        .unwrap_or_default();
    let mut visited = HashSet::new();

    match store.group {
        CollectionGroupKey::None => {
            if !pinned.is_empty() {
                let collapsed = store.is_collapsed("all");
                out.push(CollectionListRow::Header(CollectionHeaderRow {
                    id: "all".into(),
                    label: zn_ui_theme::tr(zn_i18n::MsgId::StateAllCollections).to_string(),
                    color: None,
                    count: roots.len(),
                    collapsed,
                    section: None,
                }));
                if !collapsed {
                    walk(&roots, 0, &children_map, store, expanded, &mut visited, &mut out);
                }
            } else {
                walk(&roots, 0, &children_map, store, expanded, &mut visited, &mut out);
            }
        }
        CollectionGroupKey::Colour => {
            for &(pid, _pname, _) in COLLECTION_PALETTE {
                let members: Vec<&Collection> = roots
                    .iter()
                    .copied()
                    .filter(|c| {
                        store
                            .styles
                            .get(&c.key)
                            .and_then(|s| s.color.as_deref())
                            .filter(|cid| palette_hex(cid).is_some())
                            == Some(pid)
                    })
                    .collect();
                if members.is_empty() {
                    continue;
                }
                let id = format!("col:{pid}");
                let collapsed = store.is_collapsed(&id);
                out.push(CollectionListRow::Header(CollectionHeaderRow {
                    id,
                    label: palette_label_tr(pid).to_string(),
                    color: Some(pid.into()),
                    count: members.len(),
                    collapsed,
                    section: None,
                }));
                if !collapsed {
                    walk(&members, 0, &children_map, store, expanded, &mut visited, &mut out);
                }
            }
            let uncolored: Vec<&Collection> = roots
                .iter()
                .copied()
                .filter(|c| {
                    store
                        .styles
                        .get(&c.key)
                        .and_then(|s| s.color.as_deref())
                        .and_then(palette_hex)
                        .is_none()
                })
                .collect();
            if !uncolored.is_empty() {
                let collapsed = store.is_collapsed("col-none");
                out.push(CollectionListRow::Header(CollectionHeaderRow {
                    id: "col-none".into(),
                    label: zn_ui_theme::tr(zn_i18n::MsgId::StateNoColour).to_string(),
                    color: None,
                    count: uncolored.len(),
                    collapsed,
                    section: None,
                }));
                if !collapsed {
                    walk(&uncolored, 0, &children_map, store, expanded, &mut visited, &mut out);
                }
            }
        }
        CollectionGroupKey::Section => {
            let mut seen_sec = HashSet::new();
            let valid_sections: Vec<&str> = store
                .sections
                .iter()
                .map(String::as_str)
                .filter(|s| !s.is_empty() && seen_sec.insert(*s))
                .collect();
            for sec in &valid_sections {
                let members: Vec<&Collection> = roots
                    .iter()
                    .copied()
                    .filter(|c| {
                        store
                            .styles
                            .get(&c.key)
                            .and_then(|s| s.section.as_deref())
                            == Some(*sec)
                    })
                    .collect();
                let id = format!("sec:{sec}");
                let collapsed = store.is_collapsed(&id);
                // User-made sections show even when empty so newly created ones are visible.
                out.push(CollectionListRow::Header(CollectionHeaderRow {
                    id,
                    label: (*sec).to_owned(),
                    color: None,
                    count: members.len(),
                    collapsed,
                    section: Some((*sec).to_owned()),
                }));
                if !collapsed {
                    walk(&members, 0, &children_map, store, expanded, &mut visited, &mut out);
                }
            }
            let unsectioned: Vec<&Collection> = roots
                .iter()
                .copied()
                .filter(|c| {
                    let assigned = store
                        .styles
                        .get(&c.key)
                        .and_then(|s| s.section.as_deref());
                    !assigned.is_some_and(|s| valid_sections.contains(&s))
                })
                .collect();
            if !unsectioned.is_empty() {
                let collapsed = store.is_collapsed("sec-default");
                out.push(CollectionListRow::Header(CollectionHeaderRow {
                    id: "sec-default".into(),
                    label: zn_ui_theme::tr(zn_i18n::MsgId::SidebarCollections).to_string(),
                    color: None,
                    count: unsectioned.len(),
                    collapsed,
                    section: None,
                }));
                if !collapsed {
                    walk(&unsectioned, 0, &children_map, store, expanded, &mut visited, &mut out);
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_col(key: &str, name: &str, parent: Option<&str>, count: i64) -> Collection {
        Collection {
            key: key.into(),
            name: name.into(),
            parent_key: parent.map(str::to_owned),
            item_count: count,
            library_id: None,
        }
    }

    #[test]
    fn json_roundtrip_matches_gpui_ui_schema() {
        let sample = r#"{
            "_version": 1,
            "prefs": { "sort": "items", "group": "section" },
            "sections": ["Active", "Archive"],
            "collapsed": ["pinned", "sec:Archive"],
            "pins": ["COL2", "COL1"],
            "styles": {
                "COL1": { "color": "blue", "icon": "star", "section": "Active" },
                "COL2": { "color": "invalid-color", "icon": "flask-conical" }
            },
            "stamps": {
                "COL1": { "c": 100, "m": 200, "sig": "Alpha||5" }
            },
            "stampsSeeded": true
        }"#;

        let parsed = CollectionStyleStore::from_json_str(sample);
        assert_eq!(parsed.sort, CollectionSortKey::Items);
        assert_eq!(parsed.group, CollectionGroupKey::Section);
        assert_eq!(parsed.sections, vec!["Active", "Archive"]);
        assert!(parsed.is_collapsed("pinned"));
        assert!(parsed.is_collapsed("sec:Archive"));
        assert_eq!(parsed.pins, vec!["COL2", "COL1"]);
        assert_eq!(parsed.style_of("COL1").color.as_deref(), Some("blue"));
        assert_eq!(parsed.style_of("COL1").icon.as_deref(), Some("star"));
        assert_eq!(parsed.style_of("COL1").section.as_deref(), Some("Active"));
        // Invalid palette color dropped, valid icon kept
        assert_eq!(parsed.style_of("COL2").color, None);
        assert_eq!(parsed.style_of("COL2").icon.as_deref(), Some("flask-conical"));
        assert!(parsed.stamps_seeded);
        assert_eq!(parsed.stamps["COL1"].m, 200);

        let serialized = parsed.to_json_string().unwrap();
        let val: Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(val["_version"], 1);
        assert_eq!(val["prefs"]["sort"], "items");
        assert_eq!(val["prefs"]["group"], "section");
        assert_eq!(val["stampsSeeded"], true);
        assert_eq!(val["pins"], json!(["COL2", "COL1"]));

        let reparsed = CollectionStyleStore::from_json_str(&serialized);
        assert_eq!(reparsed.sort, parsed.sort);
        assert_eq!(reparsed.group, parsed.group);
        assert_eq!(reparsed.sections, parsed.sections);
        assert_eq!(reparsed.pins, parsed.pins);
        assert_eq!(reparsed.styles, parsed.styles);
        assert_eq!(reparsed.stamps, parsed.stamps);
    }

    #[test]
    fn pinning_order_and_crud_operations() {
        let mut store = CollectionStyleStore::new_in_memory();
        assert!(store.toggle_pin("B"));
        assert!(store.toggle_pin("A"));
        assert!(store.toggle_pin("C"));
        assert_eq!(store.pins, vec!["B", "A", "C"]);
        assert!(store.is_pinned("A"));
        assert!(!store.toggle_pin("A"));
        assert_eq!(store.pins, vec!["B", "C"]);

        // Color & icon CRUD + cleanup of empty style entries
        store.set_color("B", Some("rust"));
        store.set_icon("B", Some("microscope"));
        assert_eq!(store.style_of("B").color.as_deref(), Some("rust"));
        assert_eq!(store.style_of("B").icon.as_deref(), Some("microscope"));
        store.set_icon("B", Some("folder")); // default clears icon
        assert_eq!(store.style_of("B").icon, None);
        store.set_color("B", None);
        assert!(!store.styles.contains_key("B"));

        // Section CRUD propagates rename and delete to styles + collapsed
        assert!(store.add_section("Writing"));
        assert!(!store.add_section("Writing")); // duplicate rejected
        assert!(!store.add_section("   ")); // blank rejected
        store.set_section("C", Some("Writing"));
        store.toggle_collapsed("sec:Writing");
        assert!(store.rename_section("Writing", "Manuscripts"));
        assert_eq!(store.sections, vec!["Manuscripts"]);
        assert_eq!(store.style_of("C").section.as_deref(), Some("Manuscripts"));
        assert!(store.is_collapsed("sec:Manuscripts"));
        assert!(!store.is_collapsed("sec:Writing"));

        store.delete_section("Manuscripts");
        assert!(store.sections.is_empty());
        assert_eq!(store.style_of("C").section, None);
        assert!(!store.is_collapsed("sec:Manuscripts"));

        // Forget removes everything for a deleted collection
        store.set_color("C", Some("green"));
        store.forget("C");
        assert!(!store.is_pinned("C"));
        assert!(!store.styles.contains_key("C"));
    }

    #[test]
    fn sort_group_and_pinned_row_ordering() {
        let cols = vec![
            mk_col("C1", "Paper 10", None, 2),
            mk_col("C2", "Paper 2", None, 9),
            mk_col("C3", "alpha", None, 5),
            mk_col("C4", "Child", Some("C3"), 1),
        ];
        let mut store = CollectionStyleStore::new_in_memory();
        // First sync seeds with 0
        assert!(store.sync_stamps(&cols, 1000));
        assert_eq!(store.stamps["C1"].c, 0);
        // Updating C1 item count bumps modified timestamp
        let mut cols_updated = cols.clone();
        cols_updated[0].item_count = 4;
        assert!(store.sync_stamps(&cols_updated, 2000));
        assert_eq!(store.stamps["C1"].m, 2000);
        assert_eq!(store.stamps["C2"].m, 0);

        // Name A-Z natural sort: alpha, Paper 2, Paper 10
        let rows = build_collection_rows(&cols_updated, &store, &HashSet::new());
        let names: Vec<String> = rows
            .iter()
            .filter_map(|r| match r {
                CollectionListRow::Item(it) => Some(it.col.name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["alpha", "Paper 2", "Paper 10"]);

        // Items desc: Paper 2 (9), alpha (5), Paper 10 (4)
        store.set_sort(CollectionSortKey::Items);
        let rows = build_collection_rows(&cols_updated, &store, &HashSet::new());
        let names: Vec<String> = rows
            .iter()
            .filter_map(|r| match r {
                CollectionListRow::Item(it) => Some(it.col.name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["Paper 2", "alpha", "Paper 10"]);

        // Modified desc: Paper 10 (2000) first
        store.set_sort(CollectionSortKey::Modified);
        let rows = build_collection_rows(&cols_updated, &store, &HashSet::new());
        let first_item = rows.iter().find_map(|r| match r {
            CollectionListRow::Item(it) => Some(it.col.key.as_str()),
            _ => None,
        });
        assert_eq!(first_item, Some("C1"));

        // Pinned + Group by Colour
        store.set_sort(CollectionSortKey::NameAsc);
        store.set_group(CollectionGroupKey::Colour);
        store.pin("C4");
        store.set_color("C2", Some("blue"));
        let rows = build_collection_rows(&cols_updated, &store, &HashSet::new());
        let ids: Vec<String> = rows
            .iter()
            .map(|r| match r {
                CollectionListRow::Header(h) => format!("H:{}", h.id),
                CollectionListRow::Item(it) => format!("I:{}", it.id),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["H:pinned", "I:p:C4", "H:col:blue", "I:c:C2", "H:col-none", "I:c:C3", "I:c:C1"]
        );

        // Group by Section keeps empty user sections visible
        store.set_group(CollectionGroupKey::Section);
        store.add_section("EmptySec");
        store.add_section("Work");
        store.set_section("C1", Some("Work"));
        let rows = build_collection_rows(&cols_updated, &store, &HashSet::new());
        let headers: Vec<String> = rows
            .iter()
            .filter_map(|r| match r {
                CollectionListRow::Header(h) => Some(h.id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec!["pinned", "sec:EmptySec", "sec:Work", "sec-default"]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn save_atomic_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "zn-collection-style-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file = dir.join("collection-style.json");
        let mut store = CollectionStyleStore::load(Some(file.clone()));
        store.pin("ABC12345");
        store.set_color("ABC12345", Some("violet"));
        store.set_icon("ABC12345", Some("brain"));
        store.add_section("Labs");
        store.set_section("ABC12345", Some("Labs"));
        store.set_sort(CollectionSortKey::NameDesc);
        store.set_group(CollectionGroupKey::Section);
        store.save_atomic().unwrap();

        let reloaded = CollectionStyleStore::load(Some(file.clone()));
        assert_eq!(reloaded.pins, vec!["ABC12345"]);
        assert_eq!(reloaded.style_of("ABC12345").color.as_deref(), Some("violet"));
        assert_eq!(reloaded.style_of("ABC12345").icon.as_deref(), Some("brain"));
        assert_eq!(reloaded.style_of("ABC12345").section.as_deref(), Some("Labs"));
        assert_eq!(reloaded.sort, CollectionSortKey::NameDesc);
        assert_eq!(reloaded.group, CollectionGroupKey::Section);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
