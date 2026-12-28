//! Host side of `zinc:plugin/extend` (`plugin-api/wit/extend.wit`): what a plugin's registrations
//! do inside the app. It ports `gpui-ui/src/wasmplugins/extend/{handler,registry,menus,columns,data,
//! cache,conditions,Sections,InfoRows}` to plain Rust with no UI dependency.
//!
//! The module is a pure state machine. It owns no thread, no timer and never calls a plugin:
//!
//! * **Plugin calls the host.** The in-process dispatcher routes `extend` imports to
//!   [`ExtendRegistry::call`] (or [`SharedExtendRegistry::call`]). It returns `None` for functions
//!   this module does not own (tabs, banners, selection and navigation need a live window), so the
//!   caller can fall through to its other arms.
//! * **Host calls the plugin.** The UI asks the registry what it needs
//!   ([`ExtendRegistry::request_column_values`], [`ExtendRegistry::request_info_row`],
//!   [`ExtendRegistry::menu_command_call`], ...). Each answer is a [`PluginCall`] naming the
//!   `extend-handlers` function and its JSON arguments. The caller makes the call (off the UI
//!   thread, with the time limits from the WIT file) and hands the answer back with
//!   [`ExtendRegistry::complete_fetch`] or [`ExtendRegistry::apply_showing_result`].
//!
//! Wire encoding is the one `component_val_to_json` produces: records have camelCase keys and omit
//! `none` fields, enums are kebab-case strings, variants are `{"tag": ..., "val": ...}`, flags are
//! `{"camelName": true}` objects, `option` is the bare value or `null`.
//!
//! Rules kept from `extend.wit`:
//!
//! * Ids are chosen by the plugin and namespaced by the plugin id: the registry key is
//!   `(plugin, id)`, so two plugins may use the same id, and one plugin registering an id twice
//!   gets `conflict`.
//! * `register-columns` is all or none.
//! * Everything a plugin registered goes away with [`ExtendRegistry::clear_plugin`].
//! * Plugin columns are fetched in batches (200 keys for rows on screen, 1000 when the column is
//!   the sort key), cached per item, and a failed call keeps the last good value (Zotero's
//!   `fallbackReturn`).
//!
//! Functions handled by [`ExtendRegistry::call`] (see [`HANDLED_FUNCTIONS`]):
//! `register-menu`, `replace-menu-entries`, `patch-menu`, `register-section`, `register-info-row`,
//! `refresh-info-row`, `register-column`, `register-columns`, `invalidate-columns`,
//! `register-row-style`, `invalidate-row-styles`, `register-collection-decoration`,
//! `invalidate-collection-decorations`, `register-virtual-collection`,
//! `invalidate-virtual-collection`, `register-toolbar-button`, `set-toolbar-button-state`,
//! `register-toolbar-view`, `register-side-panel` (`ui.windows`), `set-side-panel-open`,
//! `register-shortcut`, `register-pref-pane`, `replace-pref-rows`, `register-drop-target`
//! (`ui.drop`), `register-drag-format` (`ui.drop`), `subscribe-events`, `unregister`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::sandbox::ComponentImportError;

/// Result of an `extend` import: `Value::Null` for `result<_, error>` success.
pub type CallResult = Result<Value, ComponentImportError>;

/// The interface a [`PluginCall`] goes to.
pub const HANDLERS_INTERFACE: &str = "extend-handlers";

/// Keys per `on-column-values` / `on-row-styles` / `on-collection-decorations` call for the rows on screen.
pub const VISIBLE_BATCH: usize = 200;
/// Keys per `on-column-values` call when the column is the sort key (background fetch of the whole view).
pub const SORT_BATCH: usize = 1000;
/// Wait for `on-menu-showing` this long (extend.wit: 120 ms).
pub const MENU_SHOWING_WAIT_MS: u64 = 120;
/// A failed batch is asked for again no sooner than this.
pub const RETRY_MS: u64 = 5_000;
/// Most columns one plugin may register.
pub const MAX_COLUMNS_PER_PLUGIN: usize = 32;
/// Most UTF-8 bytes in a column `data_key`.
pub const MAX_COLUMN_KEY_BYTES: usize = 64;
/// Most UTF-8 bytes in a column label.
pub const MAX_COLUMN_LABEL_BYTES: usize = 128;
/// Most UTF-8 bytes in a cell's text.
pub const MAX_CELL_TEXT_BYTES: usize = 1_024;
/// Most chips in one chip cell.
pub const MAX_CELL_CHIPS: usize = 16;
/// Most UTF-8 bytes in one chip's text.
pub const MAX_CHIP_TEXT_BYTES: usize = 64;
/// Most UTF-8 bytes in a cell's tooltip.
pub const MAX_CELL_TOOLTIP_BYTES: usize = 1_024;
/// Most UTF-8 bytes in a text `sort_key`.
pub const MAX_CELL_SORT_KEY_BYTES: usize = 256;
/// Most cached entries kept in one column's cache before rows no longer listed are dropped.
pub const MAX_COLUMN_CACHE_ENTRIES: usize = 20_000;

/// Every `extend` function [`ExtendRegistry::call`] answers. Anything else returns `None`.
pub const HANDLED_FUNCTIONS: &[&str] = &[
    "register-menu",
    "replace-menu-entries",
    "patch-menu",
    "register-section",
    "register-info-row",
    "refresh-info-row",
    "register-column",
    "register-columns",
    "invalidate-columns",
    "register-row-style",
    "invalidate-row-styles",
    "register-collection-decoration",
    "invalidate-collection-decorations",
    "register-virtual-collection",
    "invalidate-virtual-collection",
    "register-toolbar-button",
    "set-toolbar-button-state",
    "register-toolbar-view",
    "register-side-panel",
    "set-side-panel-open",
    "register-shortcut",
    "register-pref-pane",
    "replace-pref-rows",
    "register-drop-target",
    "register-drag-format",
    "subscribe-events",
    "unregister",
];

// ---------------------------------------------------------------------------------------------------------------------
// Errors and argument decoding
// ---------------------------------------------------------------------------------------------------------------------

fn invalid(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::invalid_argument(message)
}

fn conflict(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::wit("conflict", message)
}

fn not_found(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::not_found(message)
}

fn limit_exceeded(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::limit_exceeded(message)
}

fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

fn clamp_cell(mut cell: Cell) -> Cell {
    match &mut cell.body {
        CellBody::Text(t) => truncate_utf8(t, MAX_CELL_TEXT_BYTES),
        CellBody::Chips(chips) => {
            chips.truncate(MAX_CELL_CHIPS);
            for chip in chips {
                truncate_utf8(&mut chip.text, MAX_CHIP_TEXT_BYTES);
            }
        }
        CellBody::Icon(_) | CellBody::Bar(_) | CellBody::Rating(_) => {}
    }
    if let Some(tooltip) = &mut cell.tooltip {
        truncate_utf8(tooltip, MAX_CELL_TOOLTIP_BYTES);
    }
    if let Some(SortKey::Text(k)) = &mut cell.sort_key {
        truncate_utf8(k, MAX_CELL_SORT_KEY_BYTES);
    }
    cell
}

fn arg<'a>(args: &'a [Value], index: usize, what: &str) -> Result<&'a Value, ComponentImportError> {
    args.get(index)
        .ok_or_else(|| invalid(format!("missing argument: {what}")))
}

fn decode<T: DeserializeOwned>(
    args: &[Value],
    index: usize,
    what: &str,
) -> Result<T, ComponentImportError> {
    serde_json::from_value(arg(args, index, what)?.clone())
        .map_err(|e| invalid(format!("{what}: {e}")))
}

fn str_arg<'a>(
    args: &'a [Value],
    index: usize,
    what: &str,
) -> Result<&'a str, ComponentImportError> {
    arg(args, index, what)?
        .as_str()
        .ok_or_else(|| invalid(format!("{what} must be a string")))
}

fn opt_str(args: &[Value], index: usize) -> Option<&str> {
    args.get(index).and_then(Value::as_str)
}

fn opt_str_list(args: &[Value], index: usize) -> Option<Vec<String>> {
    args.get(index).and_then(Value::as_array).map(|list| {
        list.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

type Key = (String, String);

fn key(plugin: &str, id: &str) -> Key {
    (plugin.to_owned(), id.to_owned())
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------------------------------------------------
// Wire enums
// ---------------------------------------------------------------------------------------------------------------------

macro_rules! wit_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl $name {
            /// The kebab-case name on the wire.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }

            /// Parse the kebab-case wire name.
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

wit_enum! {
    /// `extend.menu-target`.
    MenuTarget {
        MenubarFile => "menubar-file",
        MenubarEdit => "menubar-edit",
        MenubarView => "menubar-view",
        MenubarGo => "menubar-go",
        MenubarTools => "menubar-tools",
        MenubarHelp => "menubar-help",
        LibraryItem => "library-item",
        LibraryCollection => "library-collection",
        LibraryAddAttachment => "library-add-attachment",
        LibraryAddNote => "library-add-note",
        LibraryAdd => "library-add",
        Tab => "tab",
        ItemInfoRow => "item-info-row",
        NotesAddItemNote => "notes-add-item-note",
        NotesAddStandaloneNote => "notes-add-standalone-note",
        SidenavLocate => "sidenav-locate",
    }
}

impl MenuTarget {
    /// The six `menubar-*` targets (shown in the overflow "Plugins" menu until Zinc has a full menubar).
    pub fn is_menubar(self) -> bool {
        matches!(
            self,
            Self::MenubarFile
                | Self::MenubarEdit
                | Self::MenubarView
                | Self::MenubarGo
                | Self::MenubarTools
                | Self::MenubarHelp
        )
    }
}

wit_enum! {
    /// `extend.entry-kind`.
    EntryKind {
        Item => "item",
        Separator => "separator",
        Submenu => "submenu",
    }
}

wit_enum! {
    /// `extend.row-kind`: what a row of the collection tree is.
    RowKind {
        Library => "library",
        GroupLibrary => "group-library",
        Collection => "collection",
        SavedSearch => "saved-search",
        Unfiled => "unfiled",
        Trash => "trash",
        Duplicates => "duplicates",
        Publications => "publications",
        Feed => "feed",
        Other => "other",
    }
}

wit_enum! {
    /// `extend.info-row-position`.
    InfoRowPosition {
        Start => "start",
        AfterCreators => "after-creators",
        End => "end",
    }
}

wit_enum! {
    /// `extend.sort-mode`.
    SortMode {
        None => "none",
        Text => "text",
        Number => "number",
    }
}

impl Default for SortMode {
    fn default() -> Self {
        Self::None
    }
}

wit_enum! {
    /// `extend.column-align`.
    ColumnAlign {
        Start => "start",
        End => "end",
        Center => "center",
    }
}

impl Default for ColumnAlign {
    fn default() -> Self {
        Self::Start
    }
}

wit_enum! {
    /// `extend.text-style`.
    TextStyle {
        Normal => "normal",
        Bold => "bold",
        Italic => "italic",
        Muted => "muted",
        Strikethrough => "strikethrough",
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        Self::Normal
    }
}

wit_enum! {
    /// `extend.registration-kind`: the first argument of `unregister`.
    RegistrationKind {
        Menu => "menu",
        Section => "section",
        InfoRow => "info-row",
        Column => "column",
        RowStyle => "row-style",
        CollectionDecoration => "collection-decoration",
        VirtualCollection => "virtual-collection",
        ToolbarButton => "toolbar-button",
        ToolbarView => "toolbar-view",
        SidePanel => "side-panel",
        Shortcut => "shortcut",
        PrefPane => "pref-pane",
        DropTarget => "drop-target",
        DragFormat => "drag-format",
    }
}

wit_enum! {
    /// `extend-handlers.menu-phase`.
    MenuPhase {
        Shown => "shown",
        Hiding => "hiding",
        Hidden => "hidden",
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Shared value types
// ---------------------------------------------------------------------------------------------------------------------

/// `types.l10n-ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct L10nRef {
    pub id: String,
    #[serde(default)]
    pub args: Vec<Value>,
    #[serde(default)]
    pub fallback: Option<String>,
}

/// `types.localized-string`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", content = "val", rename_all = "kebab-case")]
pub enum LocalizedString {
    Plain(String),
    Localized(L10nRef),
}

impl LocalizedString {
    /// The text without a Fluent lookup: the plain text, or the fallback, or the message id.
    pub fn text(&self) -> String {
        match self {
            Self::Plain(s) => s.clone(),
            Self::Localized(r) => r.fallback.clone().unwrap_or_else(|| r.id.clone()),
        }
    }
}

/// Text of an optional localized string (`default` when it is `none`).
pub fn lstr(s: &Option<LocalizedString>, default: &str) -> String {
    s.as_ref()
        .map(LocalizedString::text)
        .unwrap_or_else(|| default.to_owned())
}

/// The built-in icon name of an `icon-ref` (`{"tag":"builtin","val":"tag"}`) or a `themed-icon`
/// (`{"light": <icon-ref>}`; the host tints icons itself, so the light one serves both modes).
/// `bundled` and `svg` icons have no name.
pub fn icon_name(icon: &Value) -> Option<String> {
    let r = if icon.get("tag").is_some() {
        icon
    } else {
        icon.get("light")?
    };
    if r.get("tag").and_then(Value::as_str) != Some("builtin") {
        return None;
    }
    r.get("val")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `extend.tab-ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabRef {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
}

/// `extend.tree-row`: a row of the collection tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeRow {
    pub kind: RowKind,
    pub library: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl TreeRow {
    /// A stable string for cache keys: `kind|library|key`.
    pub fn id(&self) -> String {
        format!(
            "{}|{}|{}",
            self.kind.as_str(),
            self.library,
            self.key.as_deref().unwrap_or("")
        )
    }

    /// The inverse of [`TreeRow::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        let mut parts = id.splitn(3, '|');
        let kind = RowKind::parse(parts.next()?)?;
        let library = parts.next()?.parse().ok()?;
        let key = parts.next().filter(|k| !k.is_empty()).map(str::to_owned);
        Some(Self { kind, library, key })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Conditions
// ---------------------------------------------------------------------------------------------------------------------

/// `extend.condition`: a declarative rule over the current context. Every field that is set must hold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Condition {
    pub tab_kinds: Vec<String>,
    pub min_items: Option<u32>,
    pub max_items: Option<u32>,
    pub item_types: Vec<String>,
    pub row_kinds: Vec<RowKind>,
    pub require_editable: bool,
}

/// What a [`Condition`] is checked against.
#[derive(Debug, Clone, PartialEq)]
pub struct CondCtx {
    pub tab: TabRef,
    pub item_count: u32,
    /// Item types of the selected items the host knows. An item the host does not know cannot fail `item-types`.
    pub item_types: Vec<String>,
    pub row_kinds: Vec<RowKind>,
    pub editable: bool,
}

fn tab_kind_matches(pattern: &str, tab: &TabRef) -> bool {
    if pattern == tab.kind {
        return true;
    }
    let (kind, sub) = match pattern.split_once('/') {
        Some((k, s)) => (k, Some(s)),
        None => (pattern, None),
    };
    if kind != tab.kind {
        return false;
    }
    match sub {
        None | Some("*") => true,
        Some(s) => tab.subtype.as_deref() == Some(s),
    }
}

impl Condition {
    /// True when every set field holds.
    pub fn holds(&self, cx: &CondCtx) -> bool {
        if !self.tab_kinds.is_empty()
            && !self.tab_kinds.iter().any(|p| tab_kind_matches(p, &cx.tab))
        {
            return false;
        }
        if self.min_items.is_some_and(|n| cx.item_count < n) {
            return false;
        }
        if self.max_items.is_some_and(|n| cx.item_count > n) {
            return false;
        }
        if !self.item_types.is_empty() && !cx.item_types.iter().all(|t| self.item_types.contains(t))
        {
            return false;
        }
        if !self.row_kinds.is_empty() && !cx.row_kinds.iter().all(|r| self.row_kinds.contains(r)) {
            return false;
        }
        !(self.require_editable && !cx.editable)
    }
}

/// True when the condition holds or there is none.
pub fn condition_holds(condition: &Option<Condition>, cx: &CondCtx) -> bool {
    condition.as_ref().is_none_or(|c| c.holds(cx))
}

// ---------------------------------------------------------------------------------------------------------------------
// Menus
// ---------------------------------------------------------------------------------------------------------------------

/// `extend.menu-hooks` flags (`command` is always delivered for `item` entries).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MenuHooks {
    pub showing: bool,
    pub shown: bool,
    pub hiding: bool,
    pub hidden: bool,
}

/// `extend.menu-entry`. A tree is a flat list: a child names its `parent` entry id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuEntry {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub kind: EntryKind,
    #[serde(default)]
    pub label: Option<LocalizedString>,
    /// `themed-icon`.
    #[serde(default)]
    pub icon: Option<Value>,
    /// `types.color`.
    #[serde(default)]
    pub swatch: Option<Value>,
    #[serde(default)]
    pub check: Option<bool>,
    #[serde(default)]
    pub accelerator: Option<String>,
    #[serde(default)]
    pub visible_when: Option<Condition>,
    #[serde(default)]
    pub enabled_when: Option<Condition>,
    #[serde(default)]
    pub hooks: MenuHooks,
}

/// `extend.menu-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuRegistration {
    pub menu_id: String,
    pub target: MenuTarget,
    #[serde(default)]
    pub entries: Vec<MenuEntry>,
}

/// `extend.entry-patch`: a change to one entry (from `on-menu-showing` or `patch-menu`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryPatch {
    pub id: String,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub label: Option<LocalizedString>,
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(default)]
    pub checked: Option<bool>,
}

impl EntryPatch {
    fn merge(&mut self, newer: EntryPatch) {
        if newer.hidden.is_some() {
            self.hidden = newer.hidden;
        }
        if newer.disabled.is_some() {
            self.disabled = newer.disabled;
        }
        if newer.label.is_some() {
            self.label = newer.label;
        }
        if newer.icon.is_some() {
            self.icon = newer.icon;
        }
        if newer.checked.is_some() {
            self.checked = newer.checked;
        }
    }
}

/// A menu entry after conditions and patches, ready for the UI to turn into its own menu item. Hidden entries are gone.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedEntry {
    pub plugin: String,
    /// The registration (or toolbar button) the entry belongs to. `on-menu-command` gets it as `menu-id`.
    pub menu_id: String,
    pub id: String,
    pub kind: EntryKind,
    pub label: String,
    /// Built-in icon name, when the entry has one.
    pub icon: Option<String>,
    /// `types.color` of a colour swatch drawn before the label.
    pub swatch: Option<Value>,
    pub checked: Option<bool>,
    pub accelerator: Option<String>,
    pub disabled: bool,
    pub children: Vec<ResolvedEntry>,
}

fn check_entries(entries: &[MenuEntry], what: &str) -> Result<(), ComponentImportError> {
    let mut ids: HashSet<&str> = HashSet::new();
    for e in entries {
        if e.id.is_empty() {
            return Err(invalid(format!("{what}: entry without id")));
        }
        if !ids.insert(e.id.as_str()) {
            return Err(invalid(format!("{what}: duplicate entry id {}", e.id)));
        }
    }
    for e in entries {
        if let Some(parent) = &e.parent {
            if !ids.contains(parent.as_str()) {
                return Err(invalid(format!(
                    "{what}: entry {} names an unknown parent {parent}",
                    e.id
                )));
            }
        }
    }
    Ok(())
}

fn resolve_entry(
    patches: Option<&BTreeMap<String, EntryPatch>>,
    plugin: &str,
    menu_id: &str,
    entries: &[MenuEntry],
    e: &MenuEntry,
    cx: &CondCtx,
) -> Option<ResolvedEntry> {
    let patch = patches.and_then(|m| m.get(&e.id));
    if patch.is_some_and(|p| p.hidden == Some(true)) || !condition_holds(&e.visible_when, cx) {
        return None;
    }
    let children = if e.kind == EntryKind::Submenu {
        let list: Vec<ResolvedEntry> = entries
            .iter()
            .filter(|c| c.parent.as_deref() == Some(e.id.as_str()))
            .filter_map(|c| resolve_entry(patches, plugin, menu_id, entries, c, cx))
            .collect();
        tidy_separators(list)
    } else {
        Vec::new()
    };
    if e.kind == EntryKind::Submenu && children.is_empty() {
        return None;
    }
    let label = patch
        .and_then(|p| p.label.as_ref())
        .or(e.label.as_ref())
        .map(LocalizedString::text)
        .unwrap_or_default();
    let icon = patch
        .and_then(|p| p.icon.as_ref())
        .or(e.icon.as_ref())
        .and_then(icon_name);
    Some(ResolvedEntry {
        plugin: plugin.to_owned(),
        menu_id: menu_id.to_owned(),
        id: e.id.clone(),
        kind: e.kind,
        label,
        icon,
        swatch: e.swatch.clone(),
        checked: patch.and_then(|p| p.checked).or(e.check),
        accelerator: e.accelerator.clone(),
        disabled: patch.is_some_and(|p| p.disabled == Some(true))
            || !condition_holds(&e.enabled_when, cx),
        children,
    })
}

/// Drop leading, trailing and doubled separators.
fn tidy_separators(list: Vec<ResolvedEntry>) -> Vec<ResolvedEntry> {
    let mut out: Vec<ResolvedEntry> = Vec::with_capacity(list.len());
    for e in list {
        if e.kind == EntryKind::Separator
            && out.last().is_none_or(|l| l.kind == EntryKind::Separator)
        {
            continue;
        }
        out.push(e);
    }
    while out.last().is_some_and(|l| l.kind == EntryKind::Separator) {
        out.pop();
    }
    out
}

/// Turn a flat entry list into the tree, applying conditions and patches. Hidden entries and empty submenus are left out.
pub fn resolve_entries(
    patches: Option<&BTreeMap<String, EntryPatch>>,
    plugin: &str,
    menu_id: &str,
    entries: &[MenuEntry],
    cx: &CondCtx,
) -> Vec<ResolvedEntry> {
    let top: Vec<ResolvedEntry> = entries
        .iter()
        .filter(|e| e.parent.is_none())
        .filter_map(|e| resolve_entry(patches, plugin, menu_id, entries, e, cx))
        .collect();
    tidy_separators(top)
}

// ---------------------------------------------------------------------------------------------------------------------
// Item pane sections and Info rows
// ---------------------------------------------------------------------------------------------------------------------

/// `extend.section-header`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionHeader {
    pub label: LocalizedString,
    /// `themed-icon`.
    #[serde(default)]
    pub icon: Value,
}

/// `extend.section-sidenav`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionSidenav {
    pub label: LocalizedString,
    #[serde(default)]
    pub icon: Value,
    #[serde(default)]
    pub orderable: bool,
}

/// `extend.section-button`: a button in the section header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionButton {
    /// Sent back as `ui-event.handler`. Must not contain ",".
    pub id: String,
    #[serde(default)]
    pub icon: Value,
    #[serde(default)]
    pub tooltip: Option<LocalizedString>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub disabled: bool,
}

/// `extend.section-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionRegistration {
    pub pane_id: String,
    pub header: SectionHeader,
    pub sidenav: SectionSidenav,
    #[serde(default)]
    pub enabled_for: Option<Condition>,
    #[serde(default)]
    pub buttons: Vec<SectionButton>,
    #[serde(default)]
    pub body_height: Option<u32>,
    #[serde(default)]
    pub default_open: bool,
    #[serde(default)]
    pub decides_enabled: bool,
}

/// A side nav tab of the item pane for one visible section.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionTab {
    /// [`section_dom_id`].
    pub id: String,
    pub plugin: String,
    pub pane_id: String,
    /// The tooltip of the side nav button.
    pub label: String,
    pub icon: Option<String>,
    pub orderable: bool,
}

/// The id of a plugin section in the item pane (tab row, collapse state, scroll-to): `plug:<plugin>:<pane-id>`.
pub fn section_dom_id(plugin: &str, pane_id: &str) -> String {
    format!("plug:{plugin}:{pane_id}")
}

/// The id of a plugin Info row in the Details section: `plug:<plugin>:info:<row-id>`.
pub fn info_row_dom_id(plugin: &str, row_id: &str) -> String {
    format!("plug:{plugin}:info:{row_id}")
}

/// `ui.view-context.params` of an `item-pane-section` view (the shape the old host sent).
pub fn section_view_params(
    tab: &TabRef,
    item_key: &str,
    library: u32,
    editable: bool,
    window: u32,
) -> Value {
    json!({
        "window": window,
        "tabID": tab.id,
        "tabType": tab.kind,
        "tabSubType": tab.subtype,
        "itemKey": item_key,
        "libraryID": library,
        "editable": editable,
    })
}

/// `extend.info-row-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoRowRegistration {
    pub row_id: String,
    pub label: LocalizedString,
    pub position: InfoRowPosition,
    #[serde(default)]
    pub multiline: bool,
    #[serde(default)]
    pub nowrap: bool,
    #[serde(default)]
    pub editable: bool,
    #[serde(default)]
    pub enabled_for: Option<Condition>,
}

/// `extend.info-row-value`: what `on-info-row-get` returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoRowValue {
    pub value: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub editable: bool,
}

impl InfoRowRegistration {
    /// Whether the user may edit the row now: the registration allows it, the plugin allows it for this item,
    /// and the library is editable.
    pub fn is_editable_now(&self, value: Option<&InfoRowValue>, library_editable: bool) -> bool {
        self.editable && value.is_some_and(|v| v.editable) && library_editable
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Columns, cells, row styles, decorations, virtual collections
// ---------------------------------------------------------------------------------------------------------------------

/// Zotero's name for the library list.
const ZOTERO_MAIN_TREE: &str = "item-tree-main-default";

/// `extend.column-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnRegistration {
    /// The column id (Zotero's `dataKey`).
    pub data_key: String,
    pub label: LocalizedString,
    /// Item lists the column is offered in. `main` is the library list, `*` every list. Empty means `main`.
    #[serde(default)]
    pub trees: Vec<String>,
    #[serde(default)]
    pub sort: SortMode,
    /// The first click sorts descending.
    #[serde(default)]
    pub sort_reverse: bool,
    #[serde(default)]
    pub flex: Option<f32>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub fixed_width: bool,
    #[serde(default)]
    pub static_width: bool,
    #[serde(default)]
    pub no_padding: bool,
    /// `themed-icon`, shown in the header instead of the label.
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(default)]
    pub align: ColumnAlign,
    #[serde(default = "default_true")]
    pub show_in_picker: bool,
    /// List the column under "More Columns".
    #[serde(default)]
    pub picker_submenu: bool,
}

impl ColumnRegistration {
    /// True when the column is offered in item list `tree` (`main` for the library list). The SDKs register columns
    /// with [`ZOTERO_MAIN_TREE`].
    pub fn offered_in(&self, tree: &str) -> bool {
        if self.trees.is_empty() {
            return tree == "main";
        }
        self.trees
            .iter()
            .any(|t| t == tree || t == "*" || (tree == "main" && t == ZOTERO_MAIN_TREE))
    }

    /// Width in px: `width`, or `flex` x 160, or 120.
    pub fn pixel_width(&self) -> u32 {
        self.width
            .or_else(|| {
                self.flex
                    .filter(|f| *f > 0.0)
                    .map(|f| (f * 160.0).round() as u32)
            })
            .unwrap_or(120)
    }
}

/// The id of a plugin column in the item list: `plugin:<plugin id>:<data key>`.
pub fn plugin_column_id(plugin: &str, data_key: &str) -> String {
    format!("plugin:{plugin}:{data_key}")
}

/// True for an id built by [`plugin_column_id`].
pub fn is_plugin_column(id: &str) -> bool {
    id.starts_with("plugin:")
}

/// Split a [`plugin_column_id`] into `(plugin, data key)`. The data key never contains `:`.
pub fn parse_plugin_column_id(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix("plugin:")?;
    let (plugin, data_key) = rest.rsplit_once(':')?;
    (!plugin.is_empty() && !data_key.is_empty()).then_some((plugin, data_key))
}

/// `extend.sort-key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", content = "val", rename_all = "kebab-case")]
pub enum SortKey {
    Text(String),
    Number(f64),
}

impl SortKey {
    fn compare(&self, other: &SortKey) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.total_cmp(b),
            (Self::Text(a), Self::Text(b)) => a
                .to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b)),
            (Self::Number(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Number(_)) => Ordering::Greater,
        }
    }
}

/// `extend.chip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chip {
    pub text: String,
    #[serde(default)]
    pub color: Option<Value>,
}

/// `extend.rating`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rating {
    pub value: f32,
    pub max: u8,
}

/// `extend.cell-body`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", content = "val", rename_all = "kebab-case")]
pub enum CellBody {
    Text(String),
    /// `types.icon-ref`.
    Icon(Value),
    /// A progress bar, 0.0 to 1.0.
    Bar(f32),
    Rating(Rating),
    Chips(Vec<Chip>),
}

/// `extend.cell`: the content of one cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub body: CellBody,
    #[serde(default)]
    pub tooltip: Option<String>,
    /// `types.color`.
    #[serde(default)]
    pub color: Option<Value>,
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default)]
    pub sort_key: Option<SortKey>,
}

impl Cell {
    /// The text a plain text column shows: chips joined with ", ", a bar as a percentage, a rating as stars,
    /// an icon as nothing.
    pub fn text(&self) -> String {
        match &self.body {
            CellBody::Text(t) => t.clone(),
            CellBody::Bar(v) => format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i64),
            CellBody::Rating(r) => {
                let stars = r.value.round().max(0.0) as usize;
                "\u{2605}".repeat(stars.min(r.max as usize))
            }
            CellBody::Chips(chips) => chips
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            CellBody::Icon(_) => String::new(),
        }
    }

    /// What the host sorts this cell by for a column of `mode`: the explicit `sort-key`, else the text
    /// (`text` columns) or the text read as a number (`number` columns). `None` sorts as blank.
    pub fn sort_value(&self, mode: SortMode) -> Option<SortKey> {
        if mode == SortMode::None {
            return None;
        }
        if let Some(k) = &self.sort_key {
            return Some(k.clone());
        }
        match mode {
            SortMode::Text => Some(SortKey::Text(self.text())),
            SortMode::Number => self.text().trim().parse::<f64>().ok().map(SortKey::Number),
            SortMode::None => None,
        }
    }
}

/// Compare two cells of a column of `mode` ascending. A missing or unsortable cell sorts first. The caller
/// reverses the result for a descending sort.
pub fn compare_cells(mode: SortMode, a: Option<&Cell>, b: Option<&Cell>) -> Ordering {
    let ka = a.and_then(|c| c.sort_value(mode));
    let kb = b.and_then(|c| c.sort_value(mode));
    match (ka, kb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => x.compare(&y),
    }
}

/// `extend.row-style-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowStyleRegistration {
    pub style_id: String,
    #[serde(default)]
    pub trees: Vec<String>,
    /// Higher wins when two plugins style the same property.
    #[serde(default)]
    pub priority: i32,
}

/// `extend.row-style`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowStyle {
    #[serde(default)]
    pub text_color: Option<Value>,
    #[serde(default)]
    pub background: Option<Value>,
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default)]
    pub leading_icon: Option<Value>,
    #[serde(default)]
    pub tooltip: Option<String>,
}

impl RowStyle {
    /// Overwrite every property that `higher` sets. `normal` text style counts as "not set".
    fn overlay(&mut self, higher: &RowStyle) {
        if higher.text_color.is_some() {
            self.text_color = higher.text_color.clone();
        }
        if higher.background.is_some() {
            self.background = higher.background.clone();
        }
        if higher.style != TextStyle::Normal {
            self.style = higher.style;
        }
        if higher.leading_icon.is_some() {
            self.leading_icon = higher.leading_icon.clone();
        }
        if higher.tooltip.is_some() {
            self.tooltip = higher.tooltip.clone();
        }
    }
}

/// `extend.collection-decoration-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecorationRegistration {
    pub decoration_id: String,
}

/// `extend.collection-decoration`: a badge, an icon, a colour for an existing row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decoration {
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(default)]
    pub color: Option<Value>,
    #[serde(default)]
    pub tooltip: Option<String>,
}

impl Decoration {
    /// Keep what `self` has, fill the gaps from `later`.
    fn fill_gaps(&mut self, later: &Decoration) {
        if self.badge.is_none() {
            self.badge = later.badge.clone();
        }
        if self.icon.is_none() {
            self.icon = later.icon.clone();
        }
        if self.color.is_none() {
            self.color = later.color.clone();
        }
        if self.tooltip.is_none() {
            self.tooltip = later.tooltip.clone();
        }
    }
}

/// `extend.virtual-collection-registration`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualCollectionRegistration {
    pub view_id: String,
    pub label: LocalizedString,
    /// `types.icon-ref`.
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub libraries: Vec<u32>,
    #[serde(default)]
    pub order: i32,
}

/// `extend.subscribed-events` flags (`subscribe-events` replaces the previous set).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubscribedEvents {
    pub selection_changed: bool,
    pub view_changed: bool,
    pub tab_changed: bool,
    pub theme_changed: bool,
}

// ---------------------------------------------------------------------------------------------------------------------
// Registries, caches, calls into the plugin
// ---------------------------------------------------------------------------------------------------------------------

/// A registration with the plugin that owns it and the id the plugin chose.
#[derive(Debug, Clone, PartialEq)]
pub struct Owned<T> {
    pub plugin: String,
    pub id: String,
    pub reg: T,
}

/// Registrations of one kind in registration order, keyed by `(plugin, id)`.
#[derive(Debug, Clone)]
pub struct Reg<T> {
    items: Vec<Owned<T>>,
}

impl<T> Default for Reg<T> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

impl<T> Reg<T> {
    /// Every registration, in registration order.
    pub fn list(&self) -> &[Owned<T>] {
        &self.items
    }

    pub fn lookup(&self, plugin: &str, id: &str) -> Option<&Owned<T>> {
        self.items.iter().find(|e| e.plugin == plugin && e.id == id)
    }

    fn add(
        &mut self,
        plugin: &str,
        id: &str,
        reg: T,
        what: &str,
    ) -> Result<(), ComponentImportError> {
        if id.is_empty() {
            return Err(invalid(format!("{what}: empty id")));
        }
        if self.lookup(plugin, id).is_some() {
            return Err(conflict(format!("{what} {id} is already registered")));
        }
        self.items.push(Owned {
            plugin: plugin.to_owned(),
            id: id.to_owned(),
            reg,
        });
        Ok(())
    }

    fn replace(&mut self, plugin: &str, id: &str, reg: T) -> bool {
        match self
            .items
            .iter_mut()
            .find(|e| e.plugin == plugin && e.id == id)
        {
            Some(e) => {
                e.reg = reg;
                true
            }
            None => false,
        }
    }

    fn remove(&mut self, plugin: &str, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|e| !(e.plugin == plugin && e.id == id));
        self.items.len() != before
    }

    fn clear(&mut self, plugin: &str) {
        self.items.retain(|e| e.plugin != plugin);
    }
}

/// A call the host must make into the plugin's `extend-handlers` export. `args` are in WIT parameter order,
/// in the JSON encoding (the in-process dispatcher's `Value` form).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginCall {
    pub plugin: String,
    pub interface: &'static str,
    pub func: &'static str,
    pub args: Vec<Value>,
}

impl PluginCall {
    fn new(plugin: &str, func: &'static str, args: Vec<Value>) -> Self {
        Self {
            plugin: plugin.to_owned(),
            interface: HANDLERS_INTERFACE,
            func,
            args,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Fresh,
    Stale,
    /// Asked for by the request with this generation.
    Loading(u64),
    /// Failed at this time (ms).
    Failed(u64),
}

#[derive(Debug, Clone)]
struct Slot<V> {
    value: Option<V>,
    state: SlotState,
}

/// Values of one plugin surface by key, filled in batches. [`BatchCache::request`] says which keys need a call
/// (and marks them loading), [`BatchCache::fill`] stores the answer. The old value stays readable while a new one
/// loads and after a failed call.
#[derive(Debug, Clone)]
pub struct BatchCache<V> {
    slots: HashMap<String, Slot<V>>,
    calls: usize,
    call_sizes: Vec<usize>,
    generation: u64,
    revision: u64,
}

/// A number that is higher than every number given before, also for a cache that replaces an earlier one.
fn next_count() -> u64 {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl<V> Default for BatchCache<V> {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            calls: 0,
            call_sizes: Vec::new(),
            generation: 0,
            revision: 0,
        }
    }
}

impl<V> BatchCache<V> {
    /// The cached value, if any (also while a refresh is loading).
    pub fn get(&self, key: &str) -> Option<&V> {
        self.slots.get(key).and_then(|s| s.value.as_ref())
    }

    /// The generation of the last [`BatchCache::request`] that asked for keys.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Changes when an answer is stored or keys become stale.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Number of calls requested so far.
    pub fn calls(&self) -> usize {
        self.calls
    }

    /// Key count of each requested call.
    pub fn call_sizes(&self) -> &[usize] {
        &self.call_sizes
    }

    /// Drop everything (the plugin went).
    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// Number of cached slots.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the cache has no slots.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The keys among `wanted` that need a plugin call (unknown, stale, or failed long enough ago), in `batch`-sized
    /// chunks. They are marked loading, so a repeated request does not ask twice.
    pub fn request(&mut self, wanted: &[String], now_ms: u64, batch: usize) -> Vec<Vec<String>> {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut need: Vec<String> = Vec::new();
        for k in wanted {
            if !seen.insert(k.as_str()) {
                continue;
            }
            let due = match self.slots.get(k) {
                None => true,
                Some(s) => match s.state {
                    SlotState::Stale => true,
                    SlotState::Failed(at) => now_ms.saturating_sub(at) >= RETRY_MS,
                    SlotState::Fresh | SlotState::Loading(_) => false,
                },
            };
            if due {
                need.push(k.clone());
            }
        }
        if !need.is_empty() {
            self.generation = next_count();
        }
        let loading = SlotState::Loading(self.generation);
        for k in &need {
            match self.slots.get_mut(k) {
                Some(s) => s.state = loading,
                None => {
                    self.slots.insert(
                        k.clone(),
                        Slot {
                            value: None,
                            state: loading,
                        },
                    );
                }
            }
        }
        let batches: Vec<Vec<String>> = need.chunks(batch.max(1)).map(<[String]>::to_vec).collect();
        self.calls += batches.len();
        self.call_sizes.extend(batches.iter().map(Vec::len));
        batches
    }

    /// Store the answer of one call. `values` is one entry per key in the same order, or `None` when the call
    /// failed, was too slow or answered with the wrong number of entries: the keys then keep their last good value
    /// and are asked for again after [`RETRY_MS`]. Keys invalidated while the call ran are skipped, also when a newer
    /// request asked for them again: only the answer with the newest `generation` counts. Returns whether the call
    /// gave values.
    pub fn fill(
        &mut self,
        keys: &[String],
        values: Option<Vec<Option<V>>>,
        generation: u64,
        now_ms: u64,
    ) -> bool {
        let loading = SlotState::Loading(generation);
        match values {
            Some(values) if values.len() == keys.len() => {
                for (k, v) in keys.iter().zip(values) {
                    if let Some(s) = self.slots.get_mut(k) {
                        if s.state == loading {
                            s.value = v;
                            s.state = SlotState::Fresh;
                            self.revision = next_count();
                        }
                    }
                }
                true
            }
            _ => {
                for k in keys {
                    if let Some(s) = self.slots.get_mut(k) {
                        if s.state == loading {
                            s.state = SlotState::Failed(now_ms);
                        }
                    }
                }
                false
            }
        }
    }

    /// The call for these keys is not made after all.
    pub fn drop_request(&mut self, keys: &[String], generation: u64) {
        for k in keys {
            if let Some(s) = self.slots.get_mut(k) {
                if s.state == SlotState::Loading(generation) {
                    s.state = SlotState::Stale;
                }
            }
        }
    }

    /// Mark these keys (all when `None`) stale: they are asked for again, the old value stays visible until then.
    pub fn invalidate(&mut self, keys: Option<&[String]>) {
        self.revision = next_count();
        match keys {
            None => {
                for s in self.slots.values_mut() {
                    s.state = SlotState::Stale;
                }
            }
            Some(keys) => {
                for k in keys {
                    if let Some(s) = self.slots.get_mut(k) {
                        s.state = SlotState::Stale;
                    }
                }
            }
        }
    }
}

/// Which plugin surface a [`PendingFetch`] fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchKind {
    ColumnValues,
    RowStyles,
    CollectionDecorations,
    InfoRow,
}

/// One batched call the host has to make, plus what is needed to hand the answer back with
/// [`ExtendRegistry::complete_fetch`]. `keys` are item keys, or [`TreeRow::id`]s for decorations.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingFetch {
    pub kind: FetchKind,
    pub plugin: String,
    /// The data key, style id, decoration id or row id of the registration.
    pub id: String,
    pub keys: Vec<String>,
    /// Which request of the keys this is ([`BatchCache::generation`]).
    pub generation: u64,
    pub call: PluginCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum InvalidationKind {
    Column,
    RowStyle,
    Decoration,
    InfoRow,
    VirtualCollection,
}

/// `result<T, error>` in the encoding the dispatcher hands back (`{"tag":"ok","val":..}`), or a bare value.
fn unwrap_wit_result(v: Value) -> Result<Value, String> {
    if let Value::Object(m) = &v {
        match m.get("tag").and_then(Value::as_str) {
            Some("ok") => return Ok(m.get("val").cloned().unwrap_or(Value::Null)),
            Some("err") => {
                let detail = m.get("val").map(Value::to_string).unwrap_or_default();
                return Err(format!("the plugin returned an error: {detail}"));
            }
            _ => {}
        }
    }
    Ok(v)
}

/// A list of `option<T>`: `null` or an element that does not parse is `None` (a blank cell).
fn parse_list<T: DeserializeOwned>(v: Value) -> Result<Vec<Option<T>>, String> {
    let Value::Array(items) = v else {
        return Err("expected a list".to_owned());
    };
    Ok(items
        .into_iter()
        .map(|item| match item {
            Value::Null => None,
            other => match serde_json::from_value::<T>(other) {
                Ok(t) => Some(t),
                Err(e) => {
                    log::warn!("extend: ignoring an unreadable value from a plugin: {e}");
                    None
                }
            },
        })
        .collect())
}

fn finish_fetch<V>(
    cache: Option<&mut BatchCache<V>>,
    what: &str,
    fetch: &PendingFetch,
    values: Result<Vec<Option<V>>, String>,
    now_ms: u64,
) -> bool {
    let Some(cache) = cache else {
        return true;
    };
    let values = values
        .inspect_err(|e| log::warn!("plugin {}: {what} failed: {e}", fetch.plugin))
        .ok();
    cache.fill(&fetch.keys, values, fetch.generation, now_ms)
}

/// Parse the answer of `on-menu-showing`: a list of `entry-patch`.
pub fn parse_entry_patches(v: Value) -> Result<Vec<EntryPatch>, String> {
    let v = unwrap_wit_result(v)?;
    serde_json::from_value(v).map_err(|e| format!("bad entry patches: {e}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------------------------------------------------

/// Everything plugins registered through `extend`, plus the caches of what the plugins answered.
#[derive(Debug, Default)]
pub struct ExtendRegistry {
    revision: u64,
    menus: Reg<MenuRegistration>,
    sections: Reg<SectionRegistration>,
    info_rows: Reg<InfoRowRegistration>,
    columns: Reg<ColumnRegistration>,
    row_styles: Reg<RowStyleRegistration>,
    decorations: Reg<DecorationRegistration>,
    virtuals: Reg<VirtualCollectionRegistration>,
    // Surfaces this module only stores (the UI for them reads the raw registration).
    toolbar_buttons: Reg<Value>,
    toolbar_views: Reg<Value>,
    side_panels: Reg<Value>,
    shortcuts: Reg<Value>,
    pref_panes: Reg<Value>,
    drop_targets: Reg<Value>,
    drag_formats: Reg<Value>,
    menu_patches: HashMap<Key, BTreeMap<String, EntryPatch>>,
    button_states: HashMap<Key, Value>,
    panel_open: HashMap<Key, bool>,
    pref_rows: HashMap<Key, Vec<Value>>,
    subscriptions: HashMap<String, SubscribedEvents>,
    section_disabled: HashSet<Key>,
    section_summaries: HashMap<Key, String>,
    cells: HashMap<Key, BatchCache<Cell>>,
    row_style_cache: HashMap<Key, BatchCache<RowStyle>>,
    decoration_cache: HashMap<Key, BatchCache<Decoration>>,
    info_cache: HashMap<Key, BatchCache<InfoRowValue>>,
    invalidations: HashMap<(InvalidationKind, String, String), u64>,
    column_reg_rev: u64,
    plugin_epochs: HashMap<String, u64>,
}

impl ExtendRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bumped by every change the UI may need to redraw for: a registration, a patch, an invalidation, an answer
    /// stored in a cache. Compare it with the last value to know whether to repaint.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn touch(&mut self) {
        self.revision += 1;
    }

    fn bump(&mut self, kind: InvalidationKind, plugin: &str, id: &str) {
        *self
            .invalidations
            .entry((kind, plugin.to_owned(), id.to_owned()))
            .or_insert(0) += 1;
        self.touch();
    }

    /// How often `invalidate-columns` hit this column. `kind`: see [`InvalidationTarget`].
    pub fn invalidation_rev(&self, target: InvalidationTarget, plugin: &str, id: &str) -> u64 {
        let kind = match target {
            InvalidationTarget::Column => InvalidationKind::Column,
            InvalidationTarget::RowStyle => InvalidationKind::RowStyle,
            InvalidationTarget::Decoration => InvalidationKind::Decoration,
            InvalidationTarget::InfoRow => InvalidationKind::InfoRow,
            InvalidationTarget::VirtualCollection => InvalidationKind::VirtualCollection,
        };
        self.invalidations
            .get(&(kind, plugin.to_owned(), id.to_owned()))
            .copied()
            .unwrap_or(0)
    }

    // ---- reading the registrations ----

    pub fn menus(&self) -> &Reg<MenuRegistration> {
        &self.menus
    }
    pub fn sections(&self) -> &Reg<SectionRegistration> {
        &self.sections
    }
    pub fn info_rows(&self) -> &Reg<InfoRowRegistration> {
        &self.info_rows
    }
    pub fn columns(&self) -> &Reg<ColumnRegistration> {
        &self.columns
    }
    pub fn row_styles(&self) -> &Reg<RowStyleRegistration> {
        &self.row_styles
    }
    pub fn decorations(&self) -> &Reg<DecorationRegistration> {
        &self.decorations
    }
    pub fn virtual_collections(&self) -> &Reg<VirtualCollectionRegistration> {
        &self.virtuals
    }
    /// Raw `toolbar-button-registration` records.
    pub fn toolbar_buttons(&self) -> &Reg<Value> {
        &self.toolbar_buttons
    }
    /// Raw `toolbar-view-registration` records.
    pub fn toolbar_views(&self) -> &Reg<Value> {
        &self.toolbar_views
    }
    /// Raw `side-panel-registration` records.
    pub fn side_panels(&self) -> &Reg<Value> {
        &self.side_panels
    }
    /// Raw `shortcut-registration` records.
    pub fn shortcuts(&self) -> &Reg<Value> {
        &self.shortcuts
    }
    /// Raw `pref-pane-registration` records.
    pub fn pref_panes(&self) -> &Reg<Value> {
        &self.pref_panes
    }
    /// Raw `drop-registration` records.
    pub fn drop_targets(&self) -> &Reg<Value> {
        &self.drop_targets
    }
    /// Raw `drag-format-registration` records.
    pub fn drag_formats(&self) -> &Reg<Value> {
        &self.drag_formats
    }

    /// The `subscribe-events` flags of a plugin (none: nothing subscribed).
    pub fn subscriptions(&self, plugin: &str) -> SubscribedEvents {
        self.subscriptions.get(plugin).copied().unwrap_or_default()
    }

    /// Plugins subscribed to at least one event, with their flags.
    pub fn subscribers(&self) -> impl Iterator<Item = (&str, SubscribedEvents)> {
        self.subscriptions.iter().map(|(p, e)| (p.as_str(), *e))
    }

    /// `button-state` pushed with `set-toolbar-button-state` (plus the starting `toggled`), merged: a JSON object.
    pub fn button_state(&self, plugin: &str, button_id: &str) -> Option<&Value> {
        self.button_states.get(&key(plugin, button_id))
    }

    /// Whether a side panel is open (starts at `default-open`).
    pub fn side_panel_open(&self, plugin: &str, panel_id: &str) -> Option<bool> {
        self.panel_open.get(&key(plugin, panel_id)).copied()
    }

    /// Rows pushed with `replace-pref-rows` for a `rows` pane.
    pub fn replaced_pref_rows(&self, plugin: &str, pane_id: &str) -> Option<&[Value]> {
        self.pref_rows.get(&key(plugin, pane_id)).map(Vec::as_slice)
    }

    // ---- registering (typed API) ----

    /// `register-menu`. Entry ids must be unique and every `parent` must name an entry of the registration.
    pub fn register_menu(
        &mut self,
        plugin: &str,
        reg: MenuRegistration,
    ) -> Result<(), ComponentImportError> {
        check_entries(&reg.entries, &format!("menu {}", reg.menu_id))?;
        let id = reg.menu_id.clone();
        self.menus.add(plugin, &id, reg, "menu")?;
        self.touch();
        Ok(())
    }

    /// `replace-menu-entries`.
    pub fn replace_menu_entries(
        &mut self,
        plugin: &str,
        menu_id: &str,
        entries: Vec<MenuEntry>,
    ) -> Result<(), ComponentImportError> {
        let mut reg = self
            .menus
            .lookup(plugin, menu_id)
            .map(|o| o.reg.clone())
            .ok_or_else(|| not_found(format!("menu {menu_id}")))?;
        check_entries(&entries, &format!("menu {menu_id}"))?;
        reg.entries = entries;
        self.menus.replace(plugin, menu_id, reg);
        self.touch();
        Ok(())
    }

    /// `patch-menu`. Works for menu registrations and for the menu of a toolbar button.
    pub fn patch_menu(
        &mut self,
        plugin: &str,
        menu_id: &str,
        patches: Vec<EntryPatch>,
    ) -> Result<(), ComponentImportError> {
        if self.menus.lookup(plugin, menu_id).is_none()
            && self.toolbar_buttons.lookup(plugin, menu_id).is_none()
        {
            return Err(not_found(format!("menu {menu_id}")));
        }
        let set = self.menu_patches.entry(key(plugin, menu_id)).or_default();
        for p in patches {
            match set.get_mut(&p.id) {
                Some(cur) => cur.merge(p),
                None => {
                    set.insert(p.id.clone(), p);
                }
            }
        }
        self.touch();
        Ok(())
    }

    /// `register-section`. Header button ids are not empty, unique and contain no ",".
    pub fn register_section(
        &mut self,
        plugin: &str,
        reg: SectionRegistration,
    ) -> Result<(), ComponentImportError> {
        let mut ids: HashSet<&str> = HashSet::new();
        for b in &reg.buttons {
            if b.id.is_empty() {
                return Err(invalid("section button without id"));
            }
            if b.id.contains(',') {
                return Err(invalid(format!(
                    "section button id {} contains \",\"",
                    b.id
                )));
            }
            if !ids.insert(b.id.as_str()) {
                return Err(invalid(format!("duplicate section button id {}", b.id)));
            }
        }
        let id = reg.pane_id.clone();
        self.sections.add(plugin, &id, reg, "section")?;
        self.touch();
        Ok(())
    }

    /// `register-info-row`.
    pub fn register_info_row(
        &mut self,
        plugin: &str,
        reg: InfoRowRegistration,
    ) -> Result<(), ComponentImportError> {
        let id = reg.row_id.clone();
        self.info_rows.add(plugin, &id, reg, "info row")?;
        self.touch();
        Ok(())
    }

    /// `refresh-info-row`: read the row again (`item` none: every item).
    pub fn refresh_info_row(&mut self, plugin: &str, row_id: &str, item: Option<&str>) {
        if let Some(cache) = self.info_cache.get_mut(&key(plugin, row_id)) {
            match item {
                Some(k) => cache.invalidate(Some(&[k.to_owned()][..])),
                None => cache.invalidate(None),
            }
        }
        self.bump(InvalidationKind::InfoRow, plugin, row_id);
    }

    fn check_column(reg: &ColumnRegistration) -> Result<(), ComponentImportError> {
        if reg.data_key.is_empty() {
            return Err(invalid("column: empty id"));
        }
        if reg.data_key.contains(':') {
            return Err(invalid(format!(
                "column id {} contains \":\"",
                reg.data_key
            )));
        }
        if reg.data_key.len() > MAX_COLUMN_KEY_BYTES {
            return Err(limit_exceeded(format!(
                "column id is longer than {MAX_COLUMN_KEY_BYTES} bytes"
            )));
        }
        if reg.label.text().len() > MAX_COLUMN_LABEL_BYTES {
            return Err(limit_exceeded(format!(
                "column label is longer than {MAX_COLUMN_LABEL_BYTES} bytes"
            )));
        }
        Ok(())
    }

    /// `register-column`.
    pub fn register_column(
        &mut self,
        plugin: &str,
        reg: ColumnRegistration,
    ) -> Result<(), ComponentImportError> {
        Self::check_column(&reg)?;
        if self.columns.lookup(plugin, &reg.data_key).is_none()
            && self
                .columns
                .list()
                .iter()
                .filter(|c| c.plugin == plugin)
                .count()
                >= MAX_COLUMNS_PER_PLUGIN
        {
            return Err(limit_exceeded(format!(
                "a plugin can register at most {MAX_COLUMNS_PER_PLUGIN} columns"
            )));
        }
        let id = reg.data_key.clone();
        self.columns.add(plugin, &id, reg, "column")?;
        self.column_reg_rev += 1;
        self.touch();
        Ok(())
    }

    /// `register-columns`: all or none. Nothing is registered when one id repeats or is taken,
    /// or when the plugin would exceed [`MAX_COLUMNS_PER_PLUGIN`].
    pub fn register_columns(
        &mut self,
        plugin: &str,
        regs: Vec<ColumnRegistration>,
    ) -> Result<(), ComponentImportError> {
        let mut seen: HashSet<&str> = HashSet::new();
        for r in &regs {
            Self::check_column(r)?;
            if !seen.insert(r.data_key.as_str())
                || self.columns.lookup(plugin, &r.data_key).is_some()
            {
                return Err(conflict(format!(
                    "column {} is already registered",
                    r.data_key
                )));
            }
        }
        let existing = self
            .columns
            .list()
            .iter()
            .filter(|c| c.plugin == plugin)
            .count();
        if existing.saturating_add(regs.len()) > MAX_COLUMNS_PER_PLUGIN {
            return Err(limit_exceeded(format!(
                "a plugin can register at most {MAX_COLUMNS_PER_PLUGIN} columns"
            )));
        }
        let added = !regs.is_empty();
        for r in regs {
            let id = r.data_key.clone();
            self.columns.add(plugin, &id, r, "column")?;
        }
        if added {
            self.column_reg_rev += 1;
        }
        self.touch();
        Ok(())
    }

    /// `invalidate-columns`: throw away cached values. `data_key` none: every column of this plugin.
    /// `keys` none: every item.
    pub fn invalidate_columns(
        &mut self,
        plugin: &str,
        data_key: Option<&str>,
        keys: Option<&[String]>,
    ) {
        let ids: Vec<String> = match data_key {
            Some(k) => vec![k.to_owned()],
            None => self
                .columns
                .list()
                .iter()
                .filter(|c| c.plugin == plugin)
                .map(|c| c.id.clone())
                .collect(),
        };
        for id in ids {
            if let Some(cache) = self.cells.get_mut(&key(plugin, &id)) {
                cache.invalidate(keys);
            }
            self.bump(InvalidationKind::Column, plugin, &id);
        }
    }

    /// `register-row-style`.
    pub fn register_row_style(
        &mut self,
        plugin: &str,
        reg: RowStyleRegistration,
    ) -> Result<(), ComponentImportError> {
        let id = reg.style_id.clone();
        self.row_styles.add(plugin, &id, reg, "row style")?;
        self.touch();
        Ok(())
    }

    /// `invalidate-row-styles`.
    pub fn invalidate_row_styles(&mut self, plugin: &str, style_id: &str, keys: Option<&[String]>) {
        if let Some(cache) = self.row_style_cache.get_mut(&key(plugin, style_id)) {
            cache.invalidate(keys);
        }
        self.bump(InvalidationKind::RowStyle, plugin, style_id);
    }

    /// `register-collection-decoration`.
    pub fn register_collection_decoration(
        &mut self,
        plugin: &str,
        reg: DecorationRegistration,
    ) -> Result<(), ComponentImportError> {
        let id = reg.decoration_id.clone();
        self.decorations
            .add(plugin, &id, reg, "collection decoration")?;
        self.touch();
        Ok(())
    }

    /// `invalidate-collection-decorations`.
    pub fn invalidate_collection_decorations(&mut self, plugin: &str, decoration_id: &str) {
        if let Some(cache) = self.decoration_cache.get_mut(&key(plugin, decoration_id)) {
            cache.invalidate(None);
        }
        self.bump(InvalidationKind::Decoration, plugin, decoration_id);
    }

    /// `register-virtual-collection`.
    pub fn register_virtual_collection(
        &mut self,
        plugin: &str,
        reg: VirtualCollectionRegistration,
    ) -> Result<(), ComponentImportError> {
        let id = reg.view_id.clone();
        self.virtuals.add(plugin, &id, reg, "virtual collection")?;
        self.touch();
        Ok(())
    }

    /// `invalidate-virtual-collection`: the UI asks `on-virtual-collection-items` again when the row is shown
    /// (watch [`ExtendRegistry::invalidation_rev`]).
    pub fn invalidate_virtual_collection(&mut self, plugin: &str, view_id: &str) {
        self.bump(InvalidationKind::VirtualCollection, plugin, view_id);
    }

    /// `subscribe-events`.
    pub fn subscribe_events(&mut self, plugin: &str, events: SubscribedEvents) {
        self.subscriptions.insert(plugin.to_owned(), events);
    }

    fn generic_reg_mut(&mut self, kind: RegistrationKind) -> Option<&mut Reg<Value>> {
        match kind {
            RegistrationKind::ToolbarButton => Some(&mut self.toolbar_buttons),
            RegistrationKind::ToolbarView => Some(&mut self.toolbar_views),
            RegistrationKind::SidePanel => Some(&mut self.side_panels),
            RegistrationKind::Shortcut => Some(&mut self.shortcuts),
            RegistrationKind::PrefPane => Some(&mut self.pref_panes),
            RegistrationKind::DropTarget => Some(&mut self.drop_targets),
            RegistrationKind::DragFormat => Some(&mut self.drag_formats),
            _ => None,
        }
    }

    /// Store a registration this module does not interpret (toolbar button/view, side panel, shortcut, preference
    /// pane, drop target, drag format). `reg` is the raw record; its id field is read by kind.
    fn register_raw(
        &mut self,
        plugin: &str,
        kind: RegistrationKind,
        reg: Value,
    ) -> Result<(), ComponentImportError> {
        let (id_field, what) = match kind {
            RegistrationKind::ToolbarButton => ("buttonId", "toolbar button"),
            RegistrationKind::ToolbarView => ("viewId", "toolbar view"),
            RegistrationKind::SidePanel => ("panelId", "side panel"),
            RegistrationKind::Shortcut => ("shortcutId", "shortcut"),
            RegistrationKind::PrefPane => ("paneId", "preference pane"),
            RegistrationKind::DropTarget => ("dropId", "drop target"),
            RegistrationKind::DragFormat => ("formatId", "drag format"),
            other => {
                return Err(invalid(format!(
                    "{} is not a raw registration",
                    other.as_str()
                )))
            }
        };
        let id = reg
            .get(id_field)
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("{what}: missing {id_field}")))?
            .to_owned();

        match kind {
            RegistrationKind::ToolbarButton => {
                if let Some(menu) = reg
                    .get("menu")
                    .filter(|m| m.as_array().is_some_and(|a| !a.is_empty()))
                {
                    let entries: Vec<MenuEntry> = serde_json::from_value(menu.clone())
                        .map_err(|e| invalid(format!("toolbar button {id}: menu: {e}")))?;
                    check_entries(&entries, &format!("toolbar button {id}"))?;
                }
            }
            RegistrationKind::PrefPane => {
                if let Some(parent) = reg.get("parent").and_then(Value::as_str) {
                    if self.pref_panes.lookup(plugin, parent).is_none() {
                        return Err(invalid(format!("parent pane {parent} is not registered")));
                    }
                }
            }
            _ => {}
        }

        let toggle = reg.get("toggle").and_then(Value::as_bool);
        let default_open = reg
            .get("defaultOpen")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reg_slot = self
            .generic_reg_mut(kind)
            .ok_or_else(|| invalid(format!("{} is not a raw registration", kind.as_str())))?;
        reg_slot.add(plugin, &id, reg, what)?;

        match kind {
            RegistrationKind::ToolbarButton => {
                if let Some(t) = toggle {
                    self.button_states
                        .insert(key(plugin, &id), json!({ "toggled": t }));
                }
            }
            RegistrationKind::SidePanel => {
                self.panel_open.insert(key(plugin, &id), default_open);
            }
            _ => {}
        }
        self.touch();
        Ok(())
    }

    /// `set-toolbar-button-state`: the pushed fields replace the earlier ones (`toggled` included).
    pub fn set_toolbar_button_state(
        &mut self,
        plugin: &str,
        button_id: &str,
        state: &Value,
    ) -> Result<(), ComponentImportError> {
        if self.toolbar_buttons.lookup(plugin, button_id).is_none() {
            return Err(not_found(format!("toolbar button {button_id}")));
        }
        let Value::Object(pushed) = state else {
            return Err(invalid("button state must be a record"));
        };
        let slot = self
            .button_states
            .entry(key(plugin, button_id))
            .or_insert_with(|| json!({}));
        if let Value::Object(cur) = slot {
            for (k, v) in pushed {
                if !v.is_null() {
                    cur.insert(k.clone(), v.clone());
                }
            }
        }
        self.touch();
        Ok(())
    }

    /// `set-side-panel-open`.
    pub fn set_side_panel_open(
        &mut self,
        plugin: &str,
        panel_id: &str,
        open: bool,
    ) -> Result<(), ComponentImportError> {
        if self.side_panels.lookup(plugin, panel_id).is_none() {
            return Err(not_found(format!("side panel {panel_id}")));
        }
        self.panel_open.insert(key(plugin, panel_id), open);
        self.touch();
        Ok(())
    }

    /// `replace-pref-rows`: only for a pane whose content is `rows`.
    pub fn replace_pref_rows(
        &mut self,
        plugin: &str,
        pane_id: &str,
        rows: Vec<Value>,
    ) -> Result<(), ComponentImportError> {
        let pane = self
            .pref_panes
            .lookup(plugin, pane_id)
            .ok_or_else(|| not_found(format!("preference pane {pane_id}")))?;
        let is_rows = pane
            .reg
            .pointer("/content/tag")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "rows");
        if !is_rows {
            return Err(invalid(format!("pane {pane_id} is a view pane")));
        }
        self.pref_rows.insert(key(plugin, pane_id), rows);
        self.touch();
        Ok(())
    }

    /// `unregister`: remove one registration early. `not-found` when the plugin has none with that id.
    pub fn unregister(
        &mut self,
        plugin: &str,
        kind: RegistrationKind,
        id: &str,
    ) -> Result<(), ComponentImportError> {
        let k = key(plugin, id);
        let removed = match kind {
            RegistrationKind::Menu => {
                self.menu_patches.remove(&k);
                self.menus.remove(plugin, id)
            }
            RegistrationKind::Section => {
                self.section_disabled.remove(&k);
                self.section_summaries.remove(&k);
                self.sections.remove(plugin, id)
            }
            RegistrationKind::InfoRow => {
                self.info_cache.remove(&k);
                self.info_rows.remove(plugin, id)
            }
            RegistrationKind::Column => {
                self.cells.remove(&k);
                let removed = self.columns.remove(plugin, id);
                if removed {
                    self.column_reg_rev += 1;
                }
                removed
            }
            RegistrationKind::RowStyle => {
                self.row_style_cache.remove(&k);
                self.row_styles.remove(plugin, id)
            }
            RegistrationKind::CollectionDecoration => {
                self.decoration_cache.remove(&k);
                self.decorations.remove(plugin, id)
            }
            RegistrationKind::VirtualCollection => self.virtuals.remove(plugin, id),
            RegistrationKind::ToolbarButton => {
                self.menu_patches.remove(&k);
                self.button_states.remove(&k);
                self.toolbar_buttons.remove(plugin, id)
            }
            RegistrationKind::SidePanel => {
                self.panel_open.remove(&k);
                self.side_panels.remove(plugin, id)
            }
            RegistrationKind::PrefPane => {
                self.pref_rows.remove(&k);
                self.pref_panes.remove(plugin, id)
            }
            RegistrationKind::ToolbarView => self.toolbar_views.remove(plugin, id),
            RegistrationKind::Shortcut => self.shortcuts.remove(plugin, id),
            RegistrationKind::DropTarget => self.drop_targets.remove(plugin, id),
            RegistrationKind::DragFormat => self.drag_formats.remove(plugin, id),
        };
        if !removed {
            return Err(not_found(format!("{} {id}", kind.as_str())));
        }
        self.touch();
        Ok(())
    }

    /// Remove everything one plugin registered, with its caches and state. Call it when the plugin stops, is
    /// disabled or uninstalled.
    pub fn clear_plugin(&mut self, plugin: &str) {
        self.menus.clear(plugin);
        self.sections.clear(plugin);
        self.info_rows.clear(plugin);
        self.columns.clear(plugin);
        self.row_styles.clear(plugin);
        self.decorations.clear(plugin);
        self.virtuals.clear(plugin);
        self.toolbar_buttons.clear(plugin);
        self.toolbar_views.clear(plugin);
        self.side_panels.clear(plugin);
        self.shortcuts.clear(plugin);
        self.pref_panes.clear(plugin);
        self.drop_targets.clear(plugin);
        self.drag_formats.clear(plugin);
        self.menu_patches.retain(|k, _| k.0 != plugin);
        self.button_states.retain(|k, _| k.0 != plugin);
        self.panel_open.retain(|k, _| k.0 != plugin);
        self.pref_rows.retain(|k, _| k.0 != plugin);
        self.section_disabled.retain(|k| k.0 != plugin);
        self.section_summaries.retain(|k, _| k.0 != plugin);
        self.cells.retain(|k, _| k.0 != plugin);
        self.row_style_cache.retain(|k, _| k.0 != plugin);
        self.decoration_cache.retain(|k, _| k.0 != plugin);
        self.info_cache.retain(|k, _| k.0 != plugin);
        self.invalidations.retain(|k, _| k.1 != plugin);
        self.subscriptions.remove(plugin);
        self.column_reg_rev += 1;
        *self.plugin_epochs.entry(plugin.to_owned()).or_insert(0) += 1;
        self.touch();
    }

    /// Remove everything every plugin registered (host restart).
    pub fn clear_all(&mut self) {
        let revision = self.revision + 1;
        let column_reg_rev = self.column_reg_rev + 1;
        let mut plugin_epochs = std::mem::take(&mut self.plugin_epochs);
        plugin_epochs.values_mut().for_each(|epoch| *epoch += 1);
        *self = Self::default();
        self.plugin_epochs = plugin_epochs;
        self.revision = revision;
        self.column_reg_rev = column_reg_rev;
    }

    // ---- the dispatcher entry point ----

    /// Answer one `extend` import of a plugin. `func` is the kebab-case WIT name, `args` the JSON arguments in
    /// parameter order, `has_permission` says whether the plugin holds a permission id (`ui.windows`, `ui.drop`).
    /// Returns `None` for a function this module does not own, so the caller can try its other arms.
    pub fn call(
        &mut self,
        plugin: &str,
        func: &str,
        args: &[Value],
        has_permission: &dyn Fn(&str) -> bool,
    ) -> Option<CallResult> {
        if !HANDLED_FUNCTIONS.contains(&func) {
            return None;
        }
        Some(self.dispatch(plugin, func, args, has_permission))
    }

    fn dispatch(
        &mut self,
        plugin: &str,
        func: &str,
        args: &[Value],
        has_permission: &dyn Fn(&str) -> bool,
    ) -> CallResult {
        let need = |permission: &str| -> Result<(), ComponentImportError> {
            if has_permission(permission) {
                Ok(())
            } else {
                Err(ComponentImportError::permission_denied(permission))
            }
        };
        match func {
            // ---- menus ----
            "register-menu" => self.register_menu(plugin, decode(args, 0, "menu registration")?)?,
            "replace-menu-entries" => {
                let menu_id = str_arg(args, 0, "menu-id")?;
                let entries: Vec<MenuEntry> = decode(args, 1, "entries")?;
                self.replace_menu_entries(plugin, menu_id, entries)?;
            }
            "patch-menu" => {
                let menu_id = str_arg(args, 0, "menu-id")?;
                let patches: Vec<EntryPatch> = decode(args, 1, "patches")?;
                self.patch_menu(plugin, menu_id, patches)?;
            }

            // ---- item pane ----
            "register-section" => {
                self.register_section(plugin, decode(args, 0, "section registration")?)?
            }
            "register-info-row" => {
                self.register_info_row(plugin, decode(args, 0, "info row registration")?)?
            }
            "refresh-info-row" => match str_arg(args, 0, "row-id") {
                Ok(row_id) => self.refresh_info_row(plugin, row_id, opt_str(args, 1)),
                Err(e) => log::warn!("plugin {plugin}: refresh-info-row ignored: {e:?}"),
            },

            // ---- columns and row styles ----
            "register-column" => {
                self.register_column(plugin, decode(args, 0, "column registration")?)?
            }
            "register-columns" => {
                self.register_columns(plugin, decode(args, 0, "column registrations")?)?
            }
            "invalidate-columns" => {
                let keys = opt_str_list(args, 1);
                self.invalidate_columns(plugin, opt_str(args, 0), keys.as_deref());
            }
            "register-row-style" => {
                self.register_row_style(plugin, decode(args, 0, "row style registration")?)?
            }
            "invalidate-row-styles" => match str_arg(args, 0, "style-id") {
                Ok(style_id) => {
                    let keys = opt_str_list(args, 1);
                    self.invalidate_row_styles(plugin, style_id, keys.as_deref());
                }
                Err(e) => log::warn!("plugin {plugin}: invalidate-row-styles ignored: {e:?}"),
            },

            // ---- collection tree ----
            "register-collection-decoration" => self.register_collection_decoration(
                plugin,
                decode(args, 0, "decoration registration")?,
            )?,
            "invalidate-collection-decorations" => match str_arg(args, 0, "decoration-id") {
                Ok(id) => self.invalidate_collection_decorations(plugin, id),
                Err(e) => {
                    log::warn!("plugin {plugin}: invalidate-collection-decorations ignored: {e:?}")
                }
            },
            "register-virtual-collection" => self.register_virtual_collection(
                plugin,
                decode(args, 0, "virtual collection registration")?,
            )?,
            "invalidate-virtual-collection" => match str_arg(args, 0, "view-id") {
                Ok(id) => self.invalidate_virtual_collection(plugin, id),
                Err(e) => {
                    log::warn!("plugin {plugin}: invalidate-virtual-collection ignored: {e:?}")
                }
            },

            // ---- toolbar, side panels, shortcuts, preference panes ----
            "register-toolbar-button" => self.register_raw(
                plugin,
                RegistrationKind::ToolbarButton,
                arg(args, 0, "registration")?.clone(),
            )?,
            "set-toolbar-button-state" => {
                let button_id = str_arg(args, 0, "button-id")?;
                self.set_toolbar_button_state(plugin, button_id, arg(args, 1, "state")?)?;
            }
            "register-toolbar-view" => self.register_raw(
                plugin,
                RegistrationKind::ToolbarView,
                arg(args, 0, "registration")?.clone(),
            )?,
            "register-side-panel" => {
                need("ui.windows")?;
                self.register_raw(
                    plugin,
                    RegistrationKind::SidePanel,
                    arg(args, 0, "registration")?.clone(),
                )?
            }
            "set-side-panel-open" => {
                let panel_id = str_arg(args, 0, "panel-id")?;
                let open = arg(args, 1, "open")?
                    .as_bool()
                    .ok_or_else(|| invalid("open must be a bool"))?;
                self.set_side_panel_open(plugin, panel_id, open)?;
            }
            "register-shortcut" => self.register_raw(
                plugin,
                RegistrationKind::Shortcut,
                arg(args, 0, "registration")?.clone(),
            )?,
            "register-pref-pane" => self.register_raw(
                plugin,
                RegistrationKind::PrefPane,
                arg(args, 0, "registration")?.clone(),
            )?,
            "replace-pref-rows" => {
                let pane_id = str_arg(args, 0, "pane-id")?;
                let rows: Vec<Value> = decode(args, 1, "rows")?;
                self.replace_pref_rows(plugin, pane_id, rows)?;
            }

            // ---- drag and drop ----
            "register-drop-target" => {
                need("ui.drop")?;
                self.register_raw(
                    plugin,
                    RegistrationKind::DropTarget,
                    arg(args, 0, "registration")?.clone(),
                )?
            }
            "register-drag-format" => {
                need("ui.drop")?;
                self.register_raw(
                    plugin,
                    RegistrationKind::DragFormat,
                    arg(args, 0, "registration")?.clone(),
                )?
            }

            // ---- events and unregister ----
            "subscribe-events" => match decode::<SubscribedEvents>(args, 0, "events") {
                Ok(events) => self.subscribe_events(plugin, events),
                Err(e) => log::warn!("plugin {plugin}: subscribe-events ignored: {e:?}"),
            },
            "unregister" => {
                let kind_name = str_arg(args, 0, "kind")?;
                let kind = RegistrationKind::parse(kind_name)
                    .ok_or_else(|| invalid(format!("unknown registration kind {kind_name}")))?;
                self.unregister(plugin, kind, str_arg(args, 1, "id")?)?;
            }

            other => {
                return Err(ComponentImportError::unavailable(format!(
                    "unsupported: no handler for zinc:plugin/extend#{other}"
                )));
            }
        }
        Ok(Value::Null)
    }

    // ---- menus: resolving for the UI and calling the plugin ----

    /// The registrations of a menu target, in registration order.
    pub fn menus_for_target(&self, target: MenuTarget) -> Vec<&Owned<MenuRegistration>> {
        self.menus
            .list()
            .iter()
            .filter(|m| m.reg.target == target)
            .collect()
    }

    /// Resolve the entries of one menu registration (or toolbar button menu) with the patches pushed so far.
    pub fn resolve_menu_entries(
        &self,
        plugin: &str,
        menu_id: &str,
        entries: &[MenuEntry],
        cx: &CondCtx,
    ) -> Vec<ResolvedEntry> {
        resolve_entries(
            self.menu_patches.get(&key(plugin, menu_id)),
            plugin,
            menu_id,
            entries,
            cx,
        )
    }

    /// Everything registered for a target, resolved for the context. Entries of different plugins or registrations
    /// are separated by a separator (id `-`).
    pub fn resolve_target(&self, target: MenuTarget, cx: &CondCtx) -> Vec<ResolvedEntry> {
        let mut out: Vec<ResolvedEntry> = Vec::new();
        for m in self.menus.list().iter().filter(|m| m.reg.target == target) {
            let list = self.resolve_menu_entries(&m.plugin, &m.id, &m.reg.entries, cx);
            if list.is_empty() {
                continue;
            }
            if out.last().is_some_and(|l| l.kind != EntryKind::Separator) {
                out.push(ResolvedEntry {
                    plugin: m.plugin.clone(),
                    menu_id: m.id.clone(),
                    id: "-".to_owned(),
                    kind: EntryKind::Separator,
                    label: String::new(),
                    icon: None,
                    swatch: None,
                    checked: None,
                    accelerator: None,
                    disabled: false,
                    children: Vec::new(),
                });
            }
            out.extend(list);
        }
        out
    }

    /// The entries of a toolbar button's menu (`menu` field of its registration).
    pub fn toolbar_menu_entries(&self, plugin: &str, button_id: &str) -> Vec<MenuEntry> {
        self.toolbar_buttons
            .lookup(plugin, button_id)
            .and_then(|b| b.reg.get("menu"))
            .and_then(|m| serde_json::from_value(m.clone()).ok())
            .unwrap_or_default()
    }

    /// `(plugin, menu-id)` of the registrations of `target` that have an entry with the `showing` hook. Call
    /// [`ExtendRegistry::menu_showing_call`] for each before the menu opens and wait at most
    /// [`MENU_SHOWING_WAIT_MS`].
    pub fn showing_menus(&self, target: MenuTarget) -> Vec<(String, String)> {
        self.menus
            .list()
            .iter()
            .filter(|m| m.reg.target == target && m.reg.entries.iter().any(|e| e.hooks.showing))
            .map(|m| (m.plugin.clone(), m.id.clone()))
            .collect()
    }

    /// `extend-handlers.on-menu-showing(menu-id, ctx)`. `ctx` is the `extend.context` record as JSON.
    pub fn menu_showing_call(&self, plugin: &str, menu_id: &str, ctx: &Value) -> PluginCall {
        PluginCall::new(plugin, "on-menu-showing", vec![json!(menu_id), ctx.clone()])
    }

    /// Store the answer of `on-menu-showing`. A good answer replaces the earlier patches (the plugin decides again
    /// each time the menu opens). A failure keeps the last patches.
    pub fn apply_showing_result(
        &mut self,
        plugin: &str,
        menu_id: &str,
        result: Result<Value, String>,
    ) {
        match result.and_then(parse_entry_patches) {
            Ok(patches) => {
                let set: BTreeMap<String, EntryPatch> =
                    patches.into_iter().map(|p| (p.id.clone(), p)).collect();
                self.menu_patches.insert(key(plugin, menu_id), set);
                self.touch();
            }
            Err(e) => log::warn!("plugin {plugin}: on-menu-showing for {menu_id} failed: {e}"),
        }
    }

    /// `extend-handlers.on-menu-command(menu-id, entry-id, checked, ctx)`: an entry was chosen. `checked` is the new
    /// state of a check entry.
    pub fn menu_command_call(
        &self,
        plugin: &str,
        menu_id: &str,
        entry_id: &str,
        checked: Option<bool>,
        ctx: &Value,
    ) -> PluginCall {
        PluginCall::new(
            plugin,
            "on-menu-command",
            vec![json!(menu_id), json!(entry_id), json!(checked), ctx.clone()],
        )
    }

    /// `extend-handlers.on-menu-phase(menu-id, entry-id, phase, ctx)`: fire and forget.
    pub fn menu_phase_call(
        &self,
        plugin: &str,
        menu_id: &str,
        entry_id: &str,
        phase: MenuPhase,
        ctx: &Value,
    ) -> PluginCall {
        PluginCall::new(
            plugin,
            "on-menu-phase",
            vec![
                json!(menu_id),
                json!(entry_id),
                json!(phase.as_str()),
                ctx.clone(),
            ],
        )
    }

    // ---- sections ----

    /// The sections to show for an item in a tab: `enabled-for` holds and the plugin did not disable the section
    /// (the latter only counts when the section `decides-enabled`). No item, no sections.
    pub fn visible_sections(
        &self,
        item_key: Option<&str>,
        cx: &CondCtx,
    ) -> Vec<&Owned<SectionRegistration>> {
        if item_key.is_none() {
            return Vec::new();
        }
        self.sections
            .list()
            .iter()
            .filter(|s| condition_holds(&s.reg.enabled_for, cx))
            .filter(|s| {
                !(s.reg.decides_enabled && self.section_disabled.contains(&key(&s.plugin, &s.id)))
            })
            .collect()
    }

    /// Side nav tabs of the item pane for the visible sections.
    pub fn section_tabs(&self, item_key: Option<&str>, cx: &CondCtx) -> Vec<SectionTab> {
        self.visible_sections(item_key, cx)
            .into_iter()
            .map(|s| SectionTab {
                id: section_dom_id(&s.plugin, &s.id),
                plugin: s.plugin.clone(),
                pane_id: s.id.clone(),
                label: s.reg.sidenav.label.text(),
                icon: icon_name(&s.reg.sidenav.icon),
                orderable: s.reg.sidenav.orderable,
            })
            .collect()
    }

    /// A header button, when it exists and is neither hidden nor disabled (a press is then delivered as
    /// `ui-events.on-event` with kind `press` and `handler` = the button id).
    pub fn pressable_section_button(
        &self,
        plugin: &str,
        pane_id: &str,
        button_id: &str,
    ) -> Option<&SectionButton> {
        self.sections
            .lookup(plugin, pane_id)?
            .reg
            .buttons
            .iter()
            .find(|b| b.id == button_id && !b.hidden && !b.disabled)
    }

    /// Store the `render-result.meta` of a section view: `enabled` (honoured only for `decides-enabled` sections)
    /// and `summary` (a `localized-string`).
    pub fn apply_section_meta(&mut self, plugin: &str, pane_id: &str, meta: &Value) {
        let k = key(plugin, pane_id);
        match meta.get("enabled").and_then(Value::as_bool) {
            Some(false) => {
                self.section_disabled.insert(k.clone());
            }
            Some(true) => {
                self.section_disabled.remove(&k);
            }
            None => {}
        }
        if let Some(summary) = meta.get("summary") {
            if let Ok(text) = serde_json::from_value::<LocalizedString>(summary.clone()) {
                self.section_summaries.insert(k, text.text());
            }
        }
        self.touch();
    }

    /// The summary a section view last reported.
    pub fn section_summary(&self, plugin: &str, pane_id: &str) -> Option<&str> {
        self.section_summaries
            .get(&key(plugin, pane_id))
            .map(String::as_str)
    }

    // ---- info rows ----

    /// Info rows registered for `position` whose `enabled-for` holds.
    pub fn info_rows_at(
        &self,
        position: InfoRowPosition,
        cx: &CondCtx,
    ) -> Vec<&Owned<InfoRowRegistration>> {
        self.info_rows
            .list()
            .iter()
            .filter(|r| r.reg.position == position && condition_holds(&r.reg.enabled_for, cx))
            .collect()
    }

    /// The value of an Info row for an item, once the plugin has answered (the last good one while it refreshes).
    pub fn info_row_value(
        &self,
        plugin: &str,
        row_id: &str,
        item_key: &str,
    ) -> Option<&InfoRowValue> {
        self.info_cache.get(&key(plugin, row_id))?.get(item_key)
    }

    /// Ask for an Info row value: a call per row and item (`on-info-row-get`), or `None` when it is cached or
    /// loading. `tab` is the `extend.tab-ref` record as JSON.
    pub fn request_info_row(
        &mut self,
        plugin: &str,
        row_id: &str,
        item_key: &str,
        tab: &Value,
        editable: bool,
        now_ms: u64,
    ) -> Option<PendingFetch> {
        self.info_rows.lookup(plugin, row_id)?;
        let cache = self.info_cache.entry(key(plugin, row_id)).or_default();
        let batches = cache.request(&[item_key.to_owned()], now_ms, 1);
        let generation = cache.generation();
        let keys = batches.into_iter().next()?;
        let call = PluginCall::new(
            plugin,
            "on-info-row-get",
            vec![json!(row_id), json!(item_key), tab.clone(), json!(editable)],
        );
        Some(PendingFetch {
            kind: FetchKind::InfoRow,
            plugin: plugin.to_owned(),
            id: row_id.to_owned(),
            keys,
            generation,
            call,
        })
    }

    /// `extend-handlers.on-info-row-set(row-id, item, tab, value)`: the user edited the row. After the call,
    /// run [`ExtendRegistry::info_row_set_done`] so the value is read again.
    pub fn info_row_set_call(
        &self,
        plugin: &str,
        row_id: &str,
        item_key: &str,
        tab: &Value,
        value: &str,
    ) -> PluginCall {
        PluginCall::new(
            plugin,
            "on-info-row-set",
            vec![json!(row_id), json!(item_key), tab.clone(), json!(value)],
        )
    }

    /// Read the row again after an edit.
    pub fn info_row_set_done(&mut self, plugin: &str, row_id: &str, item_key: &str) {
        self.refresh_info_row(plugin, row_id, Some(item_key));
    }

    // ---- columns ----

    /// The plugin columns for the column picker of item list `tree` (`main` for the library list): offered there
    /// and `show-in-picker`.
    pub fn picker_columns(&self, tree: &str) -> Vec<&Owned<ColumnRegistration>> {
        self.columns
            .list()
            .iter()
            .filter(|c| c.reg.show_in_picker && c.reg.offered_in(tree))
            .collect()
    }

    /// The column registration behind a `plugin:<plugin>:<data key>` column id.
    pub fn column_by_id(&self, column_id: &str) -> Option<&Owned<ColumnRegistration>> {
        let (plugin, data_key) = parse_plugin_column_id(column_id)?;
        self.columns.lookup(plugin, data_key)
    }

    /// The cached cell of a plugin column for an item (blank until the plugin has answered).
    pub fn column_cell(&self, plugin: &str, data_key: &str, item_key: &str) -> Option<&Cell> {
        self.cells.get(&key(plugin, data_key))?.get(item_key)
    }

    /// Changes when a cell of this column got an answer or became stale. 0 before the plugin was asked.
    pub fn column_cells_revision(&self, plugin: &str, data_key: &str) -> u64 {
        self.cells
            .get(&key(plugin, data_key))
            .map_or(0, BatchCache::revision)
    }

    /// Changes whenever a plugin column is registered, unregistered, or cleared.
    pub fn column_reg_revision(&self) -> u64 {
        self.column_reg_rev
    }

    /// Incremented whenever [`ExtendRegistry::clear_plugin`] runs for `plugin`.
    pub fn plugin_epoch(&self, plugin: &str) -> u64 {
        self.plugin_epochs.get(plugin).copied().unwrap_or(0)
    }

    /// Entry count of the largest column cell cache.
    pub fn max_column_cache_len(&self) -> usize {
        self.cells.values().map(BatchCache::len).max().unwrap_or(0)
    }

    /// Drop cached values for rows not in `keep` from any column cache with more than `max_entries` slots.
    /// In-flight (`Loading`) slots are kept so pending answers still land cleanly.
    pub fn prune_column_caches(&mut self, keep: &HashSet<&str>, max_entries: usize) {
        for cache in self.cells.values_mut() {
            if cache.slots.len() > max_entries {
                cache
                    .slots
                    .retain(|k, s| matches!(s.state, SlotState::Loading(_)) || keep.contains(k.as_str()));
            }
        }
    }

    fn request_columns(
        &mut self,
        plugin: &str,
        data_key: &str,
        wanted: &[String],
        now_ms: u64,
        batch: usize,
    ) -> Vec<PendingFetch> {
        if self.columns.lookup(plugin, data_key).is_none() {
            return Vec::new();
        }
        let cache = self.cells.entry(key(plugin, data_key)).or_default();
        let batches = cache.request(wanted, now_ms, batch);
        let generation = cache.generation();
        batches
            .into_iter()
            .map(|keys| {
                let call = PluginCall::new(
                    plugin,
                    "on-column-values",
                    vec![json!(data_key), json!(keys)],
                );
                PendingFetch {
                    kind: FetchKind::ColumnValues,
                    plugin: plugin.to_owned(),
                    id: data_key.to_owned(),
                    keys,
                    generation,
                    call,
                }
            })
            .collect()
    }

    /// Calls needed to show these rows of a plugin column: one `on-column-values` per [`VISIBLE_BATCH`] keys that are
    /// not cached, never one call per row. Empty when everything is cached or loading.
    pub fn request_column_values(
        &mut self,
        plugin: &str,
        data_key: &str,
        visible_keys: &[String],
        now_ms: u64,
    ) -> Vec<PendingFetch> {
        self.request_columns(plugin, data_key, visible_keys, now_ms, VISIBLE_BATCH)
    }

    /// Like [`ExtendRegistry::request_column_values`] for the whole view when the column is the sort key (background
    /// fetch, [`SORT_BATCH`] keys per call).
    pub fn request_column_values_for_sort(
        &mut self,
        plugin: &str,
        data_key: &str,
        view_keys: &[String],
        now_ms: u64,
    ) -> Vec<PendingFetch> {
        self.request_columns(plugin, data_key, view_keys, now_ms, SORT_BATCH)
    }

    /// Item data changed (the app's data-changed counter moved, or the items in `keys` were edited): every cached
    /// cell, row style, decoration and Info row value of those items is read again. `None`: all items.
    pub fn items_changed(&mut self, keys: Option<&[String]>) {
        for c in self.cells.values_mut() {
            c.invalidate(keys);
        }
        for c in self.row_style_cache.values_mut() {
            c.invalidate(keys);
        }
        for c in self.info_cache.values_mut() {
            c.invalidate(keys);
        }
        if keys.is_none() {
            for c in self.decoration_cache.values_mut() {
                c.invalidate(None);
            }
        }
        self.touch();
    }

    // ---- row styles and decorations ----

    /// Calls needed to style these items in item list `tree`: one `on-row-styles` per registered style and
    /// [`VISIBLE_BATCH`] uncached keys.
    pub fn request_row_styles(
        &mut self,
        tree: &str,
        item_keys: &[String],
        now_ms: u64,
    ) -> Vec<PendingFetch> {
        let regs: Vec<(String, String)> = self
            .row_styles
            .list()
            .iter()
            .filter(|r| {
                if r.reg.trees.is_empty() {
                    tree == "main"
                } else {
                    r.reg.trees.iter().any(|t| t == tree || t == "*")
                }
            })
            .map(|r| (r.plugin.clone(), r.id.clone()))
            .collect();
        let mut out = Vec::new();
        for (plugin, style_id) in regs {
            let cache = self
                .row_style_cache
                .entry(key(&plugin, &style_id))
                .or_default();
            for keys in cache.request(item_keys, now_ms, VISIBLE_BATCH) {
                let call =
                    PluginCall::new(&plugin, "on-row-styles", vec![json!(style_id), json!(keys)]);
                out.push(PendingFetch {
                    kind: FetchKind::RowStyles,
                    plugin: plugin.clone(),
                    id: style_id.clone(),
                    keys,
                    generation: cache.generation(),
                    call,
                });
            }
        }
        out
    }

    /// The row styles of every registered plugin for an item, merged: a higher `priority` wins per property.
    pub fn row_style_for(&self, item_key: &str) -> Option<RowStyle> {
        let mut found: Vec<(i32, &RowStyle)> = Vec::new();
        for r in self.row_styles.list() {
            if let Some(style) = self
                .row_style_cache
                .get(&key(&r.plugin, &r.id))
                .and_then(|c| c.get(item_key))
            {
                found.push((r.reg.priority, style));
            }
        }
        if found.is_empty() {
            return None;
        }
        found.sort_by_key(|(priority, _)| *priority);
        let mut out = RowStyle::default();
        for (_, style) in found {
            out.overlay(style);
        }
        Some(out)
    }

    /// Calls needed to decorate these collection tree rows: one `on-collection-decorations` per registered
    /// decoration and [`VISIBLE_BATCH`] uncached rows.
    pub fn request_decorations(&mut self, rows: &[TreeRow], now_ms: u64) -> Vec<PendingFetch> {
        let regs: Vec<(String, String)> = self
            .decorations
            .list()
            .iter()
            .map(|r| (r.plugin.clone(), r.id.clone()))
            .collect();
        let wanted: Vec<String> = rows.iter().map(TreeRow::id).collect();
        let mut out = Vec::new();
        for (plugin, decoration_id) in regs {
            let cache = self
                .decoration_cache
                .entry(key(&plugin, &decoration_id))
                .or_default();
            for keys in cache.request(&wanted, now_ms, VISIBLE_BATCH) {
                let batch_rows: Vec<TreeRow> =
                    keys.iter().filter_map(|k| TreeRow::from_id(k)).collect();
                let call = PluginCall::new(
                    &plugin,
                    "on-collection-decorations",
                    vec![json!(decoration_id), json!(batch_rows)],
                );
                out.push(PendingFetch {
                    kind: FetchKind::CollectionDecorations,
                    plugin: plugin.clone(),
                    id: decoration_id.clone(),
                    keys,
                    generation: cache.generation(),
                    call,
                });
            }
        }
        out
    }

    /// The decorations of every registered plugin for a row, merged: the first plugin's value wins, later plugins
    /// fill the gaps.
    pub fn decoration_for(&self, row: &TreeRow) -> Option<Decoration> {
        let row_id = row.id();
        let mut out: Option<Decoration> = None;
        for r in self.decorations.list() {
            if let Some(d) = self
                .decoration_cache
                .get(&key(&r.plugin, &r.id))
                .and_then(|c| c.get(&row_id))
            {
                let merged = match out.take() {
                    Some(mut cur) => {
                        cur.fill_gaps(d);
                        cur
                    }
                    None => d.clone(),
                };
                out = Some(merged);
            }
        }
        out
    }

    // ---- answers ----

    /// Hand back the answer of a [`PendingFetch`]. `result` is the plugin's `result<..>` value (the `ok` payload, or
    /// the `{"tag":"ok","val":..}` form), or the error text of a failed, too slow or trapped call. A failure keeps
    /// the last good values and the keys are asked for again after [`RETRY_MS`].
    pub fn complete_fetch(
        &mut self,
        fetch: &PendingFetch,
        result: Result<Value, String>,
        now_ms: u64,
    ) -> bool {
        let k = key(&fetch.plugin, &fetch.id);
        let parsed = result.and_then(unwrap_wit_result);
        let answered = match fetch.kind {
            FetchKind::ColumnValues => {
                let values = parsed
                    .and_then(parse_list::<Cell>)
                    .map(|list| list.into_iter().map(|c| c.map(clamp_cell)).collect());
                finish_fetch(
                    self.cells.get_mut(&k),
                    "on-column-values",
                    fetch,
                    values,
                    now_ms,
                )
            }
            FetchKind::RowStyles => {
                let values = parsed.and_then(parse_list::<RowStyle>);
                finish_fetch(
                    self.row_style_cache.get_mut(&k),
                    "on-row-styles",
                    fetch,
                    values,
                    now_ms,
                )
            }
            FetchKind::CollectionDecorations => {
                let values = parsed.and_then(parse_list::<Decoration>);
                finish_fetch(
                    self.decoration_cache.get_mut(&k),
                    "on-collection-decorations",
                    fetch,
                    values,
                    now_ms,
                )
            }
            FetchKind::InfoRow => {
                let values = parsed.and_then(|v| {
                    serde_json::from_value::<InfoRowValue>(v)
                        .map(|row| vec![Some(row)])
                        .map_err(|e| format!("bad info row value: {e}"))
                });
                finish_fetch(
                    self.info_cache.get_mut(&k),
                    "on-info-row-get",
                    fetch,
                    values,
                    now_ms,
                )
            }
        };
        self.touch();
        answered
    }

    /// The app does not make this call for column values after all; its keys are asked for again when they are needed.
    pub fn drop_column_fetch(&mut self, fetch: &PendingFetch) {
        if let Some(cache) = self.cells.get_mut(&key(&fetch.plugin, &fetch.id)) {
            cache.drop_request(&fetch.keys, fetch.generation);
        }
    }
}

/// What an [`ExtendRegistry::invalidation_rev`] counter belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidationTarget {
    Column,
    RowStyle,
    Decoration,
    InfoRow,
    VirtualCollection,
}

/// A registry the dispatcher and the UI share. Cloning shares the same registry.
#[derive(Debug, Clone, Default)]
pub struct SharedExtendRegistry(Arc<Mutex<ExtendRegistry>>);

impl SharedExtendRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lock the registry. A poisoned lock still yields the data (registrations are plain values).
    pub fn lock(&self) -> MutexGuard<'_, ExtendRegistry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`ExtendRegistry::call`] under the lock.
    pub fn call(
        &self,
        plugin: &str,
        func: &str,
        args: &[Value],
        has_permission: &dyn Fn(&str) -> bool,
    ) -> Option<CallResult> {
        self.lock().call(plugin, func, args, has_permission)
    }
    /// Removes all registrations and cached values owned by one plugin.
    pub fn clear_plugin(&self, plugin: &str) {
        self.lock().clear_plugin(plugin);
    }

}

/// Converts registrations already consumed by the host into the app's existing contribution list.
/// The GPUI state bridge uses this while richer extension views are added.
pub fn plugin_contributions(registry: &ExtendRegistry) -> Vec<crate::plugins::PluginContribution> {
    use crate::plugins::{ContributionKind, PluginContribution};

    let mut out = Vec::new();
    for owned in registry.menus().list() {
        let mut metadata = serde_json::to_value(&owned.reg).unwrap_or(Value::Null);
        if let Some(object) = metadata.as_object_mut() {
            object.insert(
                "location".to_owned(),
                Value::String(owned.reg.target.as_str().to_owned()),
            );
        }
        let title = owned
            .reg
            .entries
            .iter()
            .find_map(|entry| entry.label.as_ref().map(LocalizedString::text));
        out.push(PluginContribution {
            plugin_id: owned.plugin.clone(),
            kind: ContributionKind::Menu,
            id: owned.id.clone(),
            title,
            title_l10n: None,
            icon: None,
            accelerator: None,
            when: Some(owned.reg.target.as_str().to_owned()),
            metadata,
        });
    }
    for owned in registry.sections().list() {
        out.push(PluginContribution {
            plugin_id: owned.plugin.clone(),
            kind: ContributionKind::ItemPaneSection,
            id: owned.id.clone(),
            title: Some(owned.reg.header.label.text()),
            title_l10n: None,
            icon: icon_name(&owned.reg.header.icon),
            accelerator: None,
            when: None,
            metadata: serde_json::to_value(&owned.reg).unwrap_or(Value::Null),
        });
    }
    for owned in registry.columns().list() {
        out.push(PluginContribution {
            plugin_id: owned.plugin.clone(),
            kind: ContributionKind::Column,
            id: owned.id.clone(),
            title: Some(owned.reg.label.text()),
            title_l10n: None,
            icon: owned.reg.icon.as_ref().and_then(icon_name),
            accelerator: None,
            when: None,
            metadata: serde_json::to_value(&owned.reg).unwrap_or(Value::Null),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "t@zinc.test";
    const OTHER: &str = "other@zinc.test";

    fn deny(_: &str) -> bool {
        false
    }

    fn allow(_: &str) -> bool {
        true
    }

    fn plain(s: &str) -> Value {
        json!({ "tag": "plain", "val": s })
    }

    fn call(r: &mut ExtendRegistry, plugin: &str, func: &str, args: Vec<Value>) -> CallResult {
        r.call(plugin, func, &args, &deny)
            .expect("function is handled")
    }

    fn tag_of(e: &ComponentImportError) -> String {
        match e {
            ComponentImportError::Wit(v) => v
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            ComponentImportError::Trap(m) => format!("trap: {m}"),
        }
    }

    fn err_message(e: &ComponentImportError) -> String {
        match e {
            ComponentImportError::Wit(v) => v
                .get("val")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            ComponentImportError::Trap(m) => m.clone(),
        }
    }

    fn cx(count: u32) -> CondCtx {
        CondCtx {
            tab: TabRef {
                id: "library".to_owned(),
                kind: "library".to_owned(),
                subtype: None,
            },
            item_count: count,
            item_types: Vec::new(),
            row_kinds: Vec::new(),
            editable: true,
        }
    }

    fn entry(id: &str, kind: &str) -> Value {
        json!({ "id": id, "kind": kind, "label": plain(id), "hooks": {} })
    }

    fn column(key: &str) -> Value {
        json!({ "dataKey": key, "label": plain(key), "trees": [], "sort": "text", "align": "start" })
    }

    fn keys(prefix: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{prefix}{i:04}")).collect()
    }

    fn text_cells(texts: &[String]) -> Value {
        Value::Array(
            texts
                .iter()
                .map(|t| json!({ "body": { "tag": "text", "val": t }, "style": "normal" }))
                .collect(),
        )
    }

    #[test]
    fn registrations_are_namespaced_and_duplicates_conflict() {
        let mut r = ExtendRegistry::new();
        let reg =
            json!({ "menuId": "m", "target": "library-item", "entries": [entry("e", "item")] });
        call(&mut r, P, "register-menu", vec![reg.clone()]).unwrap();
        call(&mut r, OTHER, "register-menu", vec![reg.clone()]).unwrap();
        let err = call(&mut r, P, "register-menu", vec![reg]).unwrap_err();
        assert_eq!(tag_of(&err), "conflict");
        assert!(err_message(&err).contains("already registered"));
        let owners: Vec<&str> = r.menus().list().iter().map(|m| m.plugin.as_str()).collect();
        assert_eq!(owners, [P, OTHER]);

        call(&mut r, P, "unregister", vec![json!("menu"), json!("m")]).unwrap();
        assert_eq!(r.menus().list().len(), 1);
        let err = call(&mut r, P, "unregister", vec![json!("menu"), json!("m")]).unwrap_err();
        assert_eq!(tag_of(&err), "not-found");
    }

    #[test]
    fn a_menu_with_a_bad_entry_list_is_refused_whole() {
        let mut r = ExtendRegistry::new();
        let orphan = json!({ "id": "e", "parent": "nope", "kind": "item", "hooks": {} });
        let err = call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "m", "target": "library-item", "entries": [orphan] })],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
        assert!(err_message(&err).contains("unknown parent"));

        let err = call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "m", "target": "library-item", "entries": [entry("a", "item"), entry("a", "item")] })],
        )
        .unwrap_err();
        assert!(err_message(&err).contains("duplicate entry id a"));
        assert!(r.menus().list().is_empty());
    }

    #[test]
    fn register_columns_is_all_or_none() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("a")]).unwrap();
        let err = call(
            &mut r,
            P,
            "register-columns",
            vec![json!([column("b"), column("a")])],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "conflict");
        let err = call(
            &mut r,
            P,
            "register-columns",
            vec![json!([column("c"), column("c")])],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "conflict");
        let ids: Vec<&str> = r.columns().list().iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a"]);

        call(
            &mut r,
            P,
            "register-columns",
            vec![json!([column("b"), column("c")])],
        )
        .unwrap();
        // the same data key under another plugin is fine
        call(&mut r, OTHER, "register-column", vec![column("a")]).unwrap();
        assert_eq!(r.columns().list().len(), 4);
    }

    #[test]
    fn a_column_id_with_a_colon_is_refused_and_ids_round_trip() {
        let mut r = ExtendRegistry::new();
        let err = call(&mut r, P, "register-column", vec![column("a:b")]).unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
        let id = plugin_column_id(P, "score");
        assert_eq!(id, "plugin:t@zinc.test:score");
        assert!(is_plugin_column(&id));
        assert_eq!(parse_plugin_column_id(&id), Some((P, "score")));
        assert_eq!(parse_plugin_column_id("title"), None);
    }

    #[test]
    fn registration_fields_decode_from_the_wire_form() {
        let mut r = ExtendRegistry::new();
        let reg = json!({
            "dataKey": "score",
            "label": { "tag": "localized", "val": { "id": "col-score", "args": [], "fallback": "Score" } },
            "trees": ["main"],
            "sort": "number",
            "sortReverse": true,
            "flex": 0.5,
            "minWidth": 40,
            "fixedWidth": false,
            "staticWidth": false,
            "noPadding": false,
            "icon": { "light": { "tag": "builtin", "val": "star" } },
            "align": "end",
            "showInPicker": true,
            "pickerSubmenu": true,
        });
        call(&mut r, P, "register-column", vec![reg]).unwrap();
        let c = &r.columns().lookup(P, "score").unwrap().reg;
        assert_eq!(c.label.text(), "Score");
        assert_eq!(c.sort, SortMode::Number);
        assert_eq!(c.align, ColumnAlign::End);
        assert!(c.sort_reverse && c.picker_submenu);
        assert_eq!(c.pixel_width(), 80);
        assert_eq!(icon_name(c.icon.as_ref().unwrap()).as_deref(), Some("star"));
        assert!(c.offered_in("main") && !c.offered_in("other"));
        assert_eq!(r.picker_columns("main").len(), 1);
        // The name both plugin SDKs give the library list.
        let mut sdk = c.clone();
        sdk.trees = vec!["item-tree-main-default".into()];
        assert!(sdk.offered_in("main") && !sdk.offered_in("other"));
        assert!(r.column_by_id(&plugin_column_id(P, "score")).is_some());
    }

    #[test]
    fn a_malformed_registration_is_an_invalid_argument() {
        let mut r = ExtendRegistry::new();
        let err = call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "m", "target": "nowhere" })],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
        let err = call(&mut r, P, "register-column", vec![]).unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
        assert!(
            r.call(P, "open-tab", &[], &deny).is_none(),
            "tabs are not handled here"
        );
        assert!(r.call(P, "get-context", &[], &deny).is_none());
    }

    #[test]
    fn column_values_are_fetched_in_batches_and_cached() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("score")]).unwrap();
        let wanted = keys("K", 250);

        let fetches = r.request_column_values(P, "score", &wanted, 0);
        let sizes: Vec<usize> = fetches.iter().map(|f| f.keys.len()).collect();
        assert_eq!(sizes, [200, 50], "one call per 200 keys, never per row");
        let first = &fetches[0];
        assert_eq!(first.call.func, "on-column-values");
        assert_eq!(first.call.interface, "extend-handlers");
        assert_eq!(first.call.args[0], json!("score"));
        assert_eq!(first.call.args[1].as_array().unwrap().len(), 200);

        // asking again while the calls are in flight asks for nothing
        assert!(r.request_column_values(P, "score", &wanted, 1).is_empty());

        for f in &fetches {
            let texts: Vec<String> = f.keys.iter().map(|k| format!("v-{k}")).collect();
            r.complete_fetch(f, Ok(text_cells(&texts)), 2);
        }
        assert_eq!(
            r.column_cell(P, "score", "K0007").unwrap().text(),
            "v-K0007"
        );
        assert!(r.column_cell(P, "score", "K0249").is_some());
        assert!(r.request_column_values(P, "score", &wanted, 3).is_empty());
    }

    #[test]
    fn the_answer_may_arrive_in_result_form() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let f = r
            .request_column_values(P, "c", &["A".to_owned()], 0)
            .remove(0);
        let ok = json!({ "tag": "ok", "val": text_cells(&["x".to_owned()]) });
        r.complete_fetch(&f, Ok(ok), 1);
        assert_eq!(r.column_cell(P, "c", "A").unwrap().text(), "x");
    }

    #[test]
    fn invalidate_columns_refreshes_only_what_was_named() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "register-columns",
            vec![json!([column("a"), column("b")])],
        )
        .unwrap();
        call(&mut r, OTHER, "register-column", vec![column("a")]).unwrap();
        let ks = keys("K", 3);
        for (plugin, key) in [(P, "a"), (P, "b"), (OTHER, "a")] {
            for f in r.request_column_values(plugin, key, &ks, 0) {
                r.complete_fetch(&f, Ok(text_cells(&["1".into(), "2".into(), "3".into()])), 1);
            }
        }

        // two items of one column
        call(
            &mut r,
            P,
            "invalidate-columns",
            vec![json!("a"), json!(["K0001", "K0002"])],
        )
        .unwrap();
        let again = r.request_column_values(P, "a", &ks, 2);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].keys, ["K0001", "K0002"]);
        // the old value stays readable while the new one loads
        assert!(r.column_cell(P, "a", "K0001").is_some());
        assert!(r.request_column_values(P, "b", &ks, 2).is_empty());

        // no data key: every column of this plugin, not another plugin's
        let before = r.invalidation_rev(InvalidationTarget::Column, OTHER, "a");
        call(
            &mut r,
            P,
            "invalidate-columns",
            vec![Value::Null, Value::Null],
        )
        .unwrap();
        assert_eq!(r.request_column_values(P, "b", &ks, 3).len(), 1);
        assert!(r.request_column_values(OTHER, "a", &ks, 3).is_empty());
        assert_eq!(
            r.invalidation_rev(InvalidationTarget::Column, OTHER, "a"),
            before
        );
        assert!(r.invalidation_rev(InvalidationTarget::Column, P, "b") > 0);
    }

    #[test]
    fn a_failed_call_keeps_the_last_value_and_retries_later() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned()];
        let f = r.request_column_values(P, "c", &ks, 0).remove(0);
        r.complete_fetch(&f, Ok(text_cells(&["good".to_owned()])), 1);

        r.items_changed(None);
        let f = r.request_column_values(P, "c", &ks, 10).remove(0);
        r.complete_fetch(&f, Err("timed out".to_owned()), 11);
        assert_eq!(
            r.column_cell(P, "c", "A").unwrap().text(),
            "good",
            "last good value stays"
        );
        assert!(
            r.request_column_values(P, "c", &ks, 1_000).is_empty(),
            "too early to ask again"
        );
        assert_eq!(r.request_column_values(P, "c", &ks, 5_011).len(), 1);
    }

    #[test]
    fn a_wrong_number_of_cells_counts_as_a_failure() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned(), "B".to_owned()];
        let f = r.request_column_values(P, "c", &ks, 0).remove(0);
        r.complete_fetch(&f, Ok(text_cells(&["only one".to_owned()])), 1);
        assert!(r.column_cell(P, "c", "A").is_none());
        assert!(r.request_column_values(P, "c", &ks, 2).is_empty());
        assert_eq!(r.request_column_values(P, "c", &ks, 6_000).len(), 1);
    }

    #[test]
    fn an_invalidation_during_a_call_wins_over_its_late_answer() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned()];
        let f = r.request_column_values(P, "c", &ks, 0).remove(0);
        call(
            &mut r,
            P,
            "invalidate-columns",
            vec![json!("c"), Value::Null],
        )
        .unwrap();
        r.complete_fetch(&f, Ok(text_cells(&["stale".to_owned()])), 1);
        assert!(
            r.column_cell(P, "c", "A").is_none(),
            "the late answer is dropped"
        );
        assert_eq!(r.request_column_values(P, "c", &ks, 2).len(), 1);
    }

    #[test]
    fn only_the_answer_to_the_newest_request_counts() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned()];
        let before_edit = r.request_column_values(P, "c", &ks, 0).remove(0);
        r.items_changed(Some(&ks));
        let after_edit = r.request_column_values(P, "c", &ks, 1).remove(0);
        let revision = r.column_cells_revision(P, "c");
        assert!(r.complete_fetch(&before_edit, Ok(text_cells(&["old".to_owned()])), 2));
        assert!(r.column_cell(P, "c", "A").is_none());
        assert_eq!(r.column_cells_revision(P, "c"), revision);
        assert!(r.complete_fetch(&after_edit, Ok(text_cells(&["new".to_owned()])), 3));
        assert_eq!(r.column_cell(P, "c", "A").unwrap().text(), "new");
        assert_ne!(r.column_cells_revision(P, "c"), revision);
    }

    #[test]
    fn a_dropped_call_is_asked_for_again() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned()];
        let fetch = r.request_column_values(P, "c", &ks, 0).remove(0);
        assert!(r.request_column_values(P, "c", &ks, 0).is_empty());
        r.drop_column_fetch(&fetch);
        assert_eq!(r.request_column_values(P, "c", &ks, 0).len(), 1);
    }

    #[test]
    fn sort_batches_use_the_larger_page() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let sizes: Vec<usize> = r
            .request_column_values_for_sort(P, "c", &keys("K", 2500), 0)
            .iter()
            .map(|f| f.keys.len())
            .collect();
        assert_eq!(sizes, [1000, 1000, 500]);
        assert!(
            r.request_column_values(OTHER, "c", &keys("K", 3), 0)
                .is_empty(),
            "unregistered column"
        );
    }

    #[test]
    fn cells_show_text_and_sort() {
        let parse = |v: Value| serde_json::from_value::<Cell>(v).unwrap();
        let bar = parse(json!({ "body": { "tag": "bar", "val": 0.256 } }));
        assert_eq!(bar.text(), "26%");
        let rating =
            parse(json!({ "body": { "tag": "rating", "val": { "value": 4.2, "max": 3 } } }));
        assert_eq!(rating.text(), "\u{2605}\u{2605}\u{2605}");
        let chips = parse(
            json!({ "body": { "tag": "chips", "val": [{ "text": "a" }, { "text": "b", "color": { "tag": "token", "val": "primary" } }] } }),
        );
        assert_eq!(chips.text(), "a, b");
        assert_eq!(
            parse(json!({ "body": { "tag": "icon", "val": { "tag": "builtin", "val": "tag" } } }))
                .text(),
            ""
        );

        let days = parse(
            json!({ "body": { "tag": "text", "val": "3 days" }, "sortKey": { "tag": "number", "val": 3.0 } }),
        );
        let week = parse(
            json!({ "body": { "tag": "text", "val": "7 days" }, "sortKey": { "tag": "number", "val": 7.0 } }),
        );
        assert_eq!(
            compare_cells(SortMode::Number, Some(&days), Some(&week)),
            Ordering::Less
        );
        assert_eq!(
            compare_cells(SortMode::Number, None, Some(&days)),
            Ordering::Less,
            "blank first"
        );
        assert_eq!(
            compare_cells(SortMode::None, Some(&days), Some(&week)),
            Ordering::Equal
        );

        let ten = parse(json!({ "body": { "tag": "text", "val": "10" } }));
        let nine = parse(json!({ "body": { "tag": "text", "val": "9" } }));
        assert_eq!(
            compare_cells(SortMode::Number, Some(&nine), Some(&ten)),
            Ordering::Less,
            "numbers, not text"
        );
        assert_eq!(
            compare_cells(SortMode::Text, Some(&nine), Some(&ten)),
            Ordering::Greater,
            "text order"
        );
        let upper = parse(json!({ "body": { "tag": "text", "val": "Banana" } }));
        let lower = parse(json!({ "body": { "tag": "text", "val": "apple" } }));
        assert_eq!(
            compare_cells(SortMode::Text, Some(&lower), Some(&upper)),
            Ordering::Less,
            "case-insensitive"
        );
    }

    #[test]
    fn conditions_follow_the_tab_selection_and_library() {
        let c = |v: Value| serde_json::from_value::<Condition>(v).unwrap();
        assert!(c(json!({})).holds(&cx(0)));
        assert!(!c(json!({ "minItems": 2 })).holds(&cx(1)));
        assert!(c(json!({ "minItems": 2, "maxItems": 3 })).holds(&cx(3)));
        assert!(!c(json!({ "maxItems": 3 })).holds(&cx(4)));

        let mut reader = cx(1);
        reader.tab = TabRef {
            id: "r1".to_owned(),
            kind: "reader".to_owned(),
            subtype: Some("pdf".to_owned()),
        };
        assert!(c(json!({ "tabKinds": ["reader/*"] })).holds(&reader));
        assert!(c(json!({ "tabKinds": ["reader/pdf"] })).holds(&reader));
        assert!(c(json!({ "tabKinds": ["reader"] })).holds(&reader));
        assert!(!c(json!({ "tabKinds": ["reader/epub"] })).holds(&reader));
        assert!(!c(json!({ "tabKinds": ["library"] })).holds(&reader));

        let mut items = cx(2);
        items.item_types = vec!["book".to_owned(), "note".to_owned()];
        assert!(
            !c(json!({ "itemTypes": ["book"] })).holds(&items),
            "every item must match"
        );
        assert!(c(json!({ "itemTypes": ["book", "note"] })).holds(&items));
        items.row_kinds = vec![RowKind::Collection];
        assert!(c(json!({ "rowKinds": ["collection", "saved-search"] })).holds(&items));
        assert!(!c(json!({ "rowKinds": ["trash"] })).holds(&items));
        items.editable = false;
        assert!(!c(json!({ "requireEditable": true })).holds(&items));
    }

    fn sample_entries() -> Value {
        json!([
            entry("a", "item"),
            entry("sep", "separator"),
            entry("sub", "submenu"),
            { "id": "c", "parent": "sub", "kind": "item", "label": plain("C"), "hooks": {}, "visibleWhen": { "minItems": 2 } },
            { "id": "d", "parent": "sub", "kind": "item", "label": plain("D"), "hooks": {}, "enabledWhen": { "minItems": 2 }, "check": true },
        ])
    }

    #[test]
    fn menus_resolve_children_conditions_and_patches() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "m", "target": "library-item", "entries": sample_entries() })],
        )
        .unwrap();

        let list = r.resolve_target(MenuTarget::LibraryItem, &cx(1));
        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["a", "sep", "sub"]);
        let kids: Vec<(&str, bool, Option<bool>)> = list[2]
            .children
            .iter()
            .map(|c| (c.id.as_str(), c.disabled, c.checked))
            .collect();
        assert_eq!(
            kids,
            [("d", true, Some(true))],
            "c is hidden (needs 2 items), d is disabled"
        );
        assert!(r.resolve_target(MenuTarget::Tab, &cx(1)).is_empty());

        call(
            &mut r,
            P,
            "patch-menu",
            vec![
                json!("m"),
                json!([
                    { "id": "a", "disabled": true, "label": plain("A2") },
                    { "id": "sub", "hidden": true },
                ]),
            ],
        )
        .unwrap();
        // a later patch of the same entry merges
        call(
            &mut r,
            P,
            "patch-menu",
            vec![json!("m"), json!([{ "id": "a", "checked": true }])],
        )
        .unwrap();
        let patched = r.resolve_target(MenuTarget::LibraryItem, &cx(1));
        let shown: Vec<(&str, &str, bool, Option<bool>)> = patched
            .iter()
            .map(|e| (e.id.as_str(), e.label.as_str(), e.disabled, e.checked))
            .collect();
        assert_eq!(
            shown,
            [("a", "A2", true, Some(true))],
            "the separator after the last entry goes too"
        );

        let err = call(&mut r, P, "patch-menu", vec![json!("nope"), json!([])]).unwrap_err();
        assert_eq!(tag_of(&err), "not-found");
    }

    #[test]
    fn menus_of_one_target_are_separated_and_replace_menu_entries_swaps_them() {
        let mut r = ExtendRegistry::new();
        for (plugin, id) in [(P, "m1"), (OTHER, "m2")] {
            call(
                &mut r,
                plugin,
                "register-menu",
                vec![json!({ "menuId": id, "target": "library-collection", "entries": [entry(id, "item")] })],
            )
            .unwrap();
        }
        let list = r.resolve_target(MenuTarget::LibraryCollection, &cx(0));
        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["m1", "-", "m2"]);
        assert_eq!(list[2].plugin, OTHER);
        assert_eq!(list[2].menu_id, "m2");

        call(
            &mut r,
            P,
            "replace-menu-entries",
            vec![json!("m1"), json!([entry("x", "item"), entry("y", "item")])],
        )
        .unwrap();
        let list = r.resolve_target(MenuTarget::LibraryCollection, &cx(0));
        assert_eq!(list.iter().filter(|e| e.plugin == P).count(), 2);
        let err = call(
            &mut r,
            P,
            "replace-menu-entries",
            vec![json!("m1"), json!([entry("x", "item"), entry("x", "item")])],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
        assert_eq!(
            r.menus().lookup(P, "m1").unwrap().reg.entries.len(),
            2,
            "a bad replacement changes nothing"
        );
        let err = call(
            &mut r,
            OTHER,
            "replace-menu-entries",
            vec![json!("m1"), json!([])],
        )
        .unwrap_err();
        assert_eq!(
            tag_of(&err),
            "not-found",
            "another plugin's menu is not reachable"
        );
    }

    #[test]
    fn menu_hooks_drive_showing_calls_and_results_replace_patches() {
        let mut r = ExtendRegistry::new();
        let hooked =
            json!({ "id": "e", "kind": "item", "label": plain("E"), "hooks": { "showing": true } });
        call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "m", "target": "tab", "entries": [hooked] })],
        )
        .unwrap();
        call(
            &mut r,
            P,
            "register-menu",
            vec![json!({ "menuId": "plain", "target": "tab", "entries": [entry("p", "item")] })],
        )
        .unwrap();
        assert_eq!(
            r.showing_menus(MenuTarget::Tab),
            [(P.to_owned(), "m".to_owned())]
        );
        assert!(r.showing_menus(MenuTarget::LibraryItem).is_empty());

        let ctx = json!({ "window": 1 });
        let c = r.menu_showing_call(P, "m", &ctx);
        assert_eq!(
            (c.interface, c.func),
            ("extend-handlers", "on-menu-showing")
        );
        assert_eq!(c.args, vec![json!("m"), ctx.clone()]);

        r.apply_showing_result(
            P,
            "m",
            Ok(json!({ "tag": "ok", "val": [{ "id": "e", "hidden": true }] })),
        );
        assert!(r
            .resolve_target(MenuTarget::Tab, &cx(0))
            .iter()
            .all(|e| e.id != "e"));
        // the next answer replaces the previous one
        r.apply_showing_result(P, "m", Ok(json!([])));
        assert!(r
            .resolve_target(MenuTarget::Tab, &cx(0))
            .iter()
            .any(|e| e.id == "e"));
        // a failing handler keeps the last patches
        r.apply_showing_result(P, "m", Ok(json!([{ "id": "e", "disabled": true }])));
        r.apply_showing_result(P, "m", Err("slow".to_owned()));
        assert!(
            r.resolve_target(MenuTarget::Tab, &cx(0))
                .iter()
                .find(|e| e.id == "e")
                .unwrap()
                .disabled
        );
    }

    #[test]
    fn command_and_phase_calls_carry_the_wit_arguments() {
        let r = ExtendRegistry::new();
        let ctx = json!({ "window": 1, "items": ["A"] });
        let c = r.menu_command_call(P, "m", "e", Some(true), &ctx);
        assert_eq!(c.func, "on-menu-command");
        assert_eq!(
            c.args,
            vec![json!("m"), json!("e"), json!(true), ctx.clone()]
        );
        let c = r.menu_command_call(P, "m", "e", None, &ctx);
        assert_eq!(c.args[2], Value::Null);
        let c = r.menu_phase_call(P, "m", "e", MenuPhase::Hiding, &ctx);
        assert_eq!(
            (c.func, c.args[2].clone()),
            ("on-menu-phase", json!("hiding"))
        );
    }

    #[test]
    fn toolbar_button_menus_and_state() {
        let mut r = ExtendRegistry::new();
        let bad = json!({ "buttonId": "b", "slot": "top-bar", "menu": [{ "id": "x", "parent": "gone", "kind": "item", "hooks": {} }] });
        let err = call(&mut r, P, "register-toolbar-button", vec![bad]).unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");

        let reg = json!({ "buttonId": "b", "slot": "top-bar", "toggle": false, "menu": [entry("x", "item")] });
        call(&mut r, P, "register-toolbar-button", vec![reg]).unwrap();
        assert_eq!(r.toolbar_menu_entries(P, "b").len(), 1);
        assert_eq!(r.button_state(P, "b"), Some(&json!({ "toggled": false })));

        call(
            &mut r,
            P,
            "set-toolbar-button-state",
            vec![json!("b"), json!({ "toggled": true, "badge": "3" })],
        )
        .unwrap();
        call(
            &mut r,
            P,
            "set-toolbar-button-state",
            vec![json!("b"), json!({ "badge": "4" })],
        )
        .unwrap();
        assert_eq!(
            r.button_state(P, "b"),
            Some(&json!({ "toggled": true, "badge": "4" }))
        );
        let err = call(
            &mut r,
            P,
            "set-toolbar-button-state",
            vec![json!("nope"), json!({})],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "not-found");

        // patch-menu reaches a toolbar button menu
        call(
            &mut r,
            P,
            "patch-menu",
            vec![json!("b"), json!([{ "id": "x", "hidden": true }])],
        )
        .unwrap();
        let entries = r.toolbar_menu_entries(P, "b");
        assert!(r.resolve_menu_entries(P, "b", &entries, &cx(0)).is_empty());
    }

    #[test]
    fn sections_validate_buttons_and_follow_conditions_and_plugin_meta() {
        let mut r = ExtendRegistry::new();
        let section = |buttons: Value, extra: Value| {
            let mut v = json!({
                "paneId": "pane",
                "header": { "label": plain("Header"), "icon": { "light": { "tag": "builtin", "val": "book" } } },
                "sidenav": { "label": plain("Nav"), "icon": { "light": { "tag": "builtin", "val": "tag" } }, "orderable": true },
                "buttons": buttons,
                "defaultOpen": true,
                "decidesEnabled": false,
            });
            if let (Some(obj), Some(more)) = (v.as_object_mut(), extra.as_object()) {
                obj.extend(more.clone());
            }
            v
        };
        let comma = json!([{ "id": "a,b", "icon": {}, "hidden": false, "disabled": false }]);
        let err = call(
            &mut r,
            P,
            "register-section",
            vec![section(comma, json!({}))],
        )
        .unwrap_err();
        assert!(err_message(&err).contains("contains \",\""));
        let dup = json!([{ "id": "a", "hidden": false, "disabled": false }, { "id": "a", "hidden": false, "disabled": false }]);
        assert_eq!(
            tag_of(
                &call(&mut r, P, "register-section", vec![section(dup, json!({}))]).unwrap_err()
            ),
            "invalid-argument"
        );

        let buttons = json!([
            { "id": "go", "hidden": false, "disabled": false },
            { "id": "off", "hidden": false, "disabled": true },
            { "id": "gone", "hidden": true, "disabled": false },
        ]);
        let extra = json!({ "enabledFor": { "minItems": 1, "maxItems": 1 }, "decidesEnabled": true, "bodyHeight": 120 });
        call(&mut r, P, "register-section", vec![section(buttons, extra)]).unwrap();
        let err = call(
            &mut r,
            P,
            "register-section",
            vec![section(json!([]), json!({}))],
        )
        .unwrap_err();
        assert_eq!(tag_of(&err), "conflict");

        assert!(
            r.visible_sections(None, &cx(1)).is_empty(),
            "no item, no sections"
        );
        assert_eq!(r.visible_sections(Some("A"), &cx(1)).len(), 1);
        assert!(
            r.visible_sections(Some("A"), &cx(2)).is_empty(),
            "enabled-for is checked by the host"
        );

        let tabs = r.section_tabs(Some("A"), &cx(1));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "plug:t@zinc.test:pane");
        assert_eq!(
            (
                tabs[0].label.as_str(),
                tabs[0].icon.as_deref(),
                tabs[0].orderable
            ),
            ("Nav", Some("tag"), true)
        );

        assert!(r.pressable_section_button(P, "pane", "go").is_some());
        assert!(r.pressable_section_button(P, "pane", "off").is_none());
        assert!(r.pressable_section_button(P, "pane", "gone").is_none());
        assert!(r.pressable_section_button(P, "pane", "missing").is_none());

        r.apply_section_meta(
            P,
            "pane",
            &json!({ "enabled": false, "summary": plain("3 notes") }),
        );
        assert!(
            r.visible_sections(Some("A"), &cx(1)).is_empty(),
            "the plugin disabled it"
        );
        assert_eq!(r.section_summary(P, "pane"), Some("3 notes"));
        r.apply_section_meta(P, "pane", &json!({ "enabled": true }));
        assert_eq!(r.visible_sections(Some("A"), &cx(1)).len(), 1);

        let p = section_view_params(
            &TabRef {
                id: "library".into(),
                kind: "library".into(),
                subtype: None,
            },
            "A",
            1,
            true,
            1,
        );
        assert_eq!(p["tabID"], "library");
        assert_eq!(p["tabSubType"], Value::Null);
        assert_eq!(p["libraryID"], 1);
    }

    #[test]
    fn a_section_that_does_not_decide_ignores_the_plugin_disabling_it() {
        let mut r = ExtendRegistry::new();
        let reg = json!({
            "paneId": "p",
            "header": { "label": plain("H"), "icon": {} },
            "sidenav": { "label": plain("N"), "icon": {}, "orderable": false },
            "buttons": [], "defaultOpen": false, "decidesEnabled": false,
        });
        call(&mut r, P, "register-section", vec![reg]).unwrap();
        r.apply_section_meta(P, "p", &json!({ "enabled": false }));
        assert_eq!(r.visible_sections(Some("A"), &cx(1)).len(), 1);
    }

    fn info_row(id: &str, position: &str) -> Value {
        json!({ "rowId": id, "label": plain("Label"), "position": position, "multiline": false, "nowrap": true, "editable": true })
    }

    #[test]
    fn info_rows_register_fetch_once_per_item_and_refresh() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "register-info-row",
            vec![info_row("r", "after-creators")],
        )
        .unwrap();
        call(&mut r, P, "register-info-row", vec![info_row("e", "end")]).unwrap();
        let err = call(&mut r, P, "register-info-row", vec![info_row("r", "start")]).unwrap_err();
        assert_eq!(tag_of(&err), "conflict");
        assert_eq!(
            r.info_rows_at(InfoRowPosition::AfterCreators, &cx(1)).len(),
            1
        );
        assert_eq!(r.info_rows_at(InfoRowPosition::Start, &cx(1)).len(), 0);

        let tab = json!({ "id": "library", "kind": "library" });
        let f = r
            .request_info_row(P, "r", "ITEM", &tab, true, 0)
            .expect("first read calls the plugin");
        assert_eq!(f.call.func, "on-info-row-get");
        assert_eq!(
            f.call.args,
            vec![json!("r"), json!("ITEM"), tab.clone(), json!(true)]
        );
        assert!(
            r.request_info_row(P, "r", "ITEM", &tab, true, 1).is_none(),
            "loading: no second call"
        );
        assert!(r
            .request_info_row(P, "missing", "ITEM", &tab, true, 1)
            .is_none());

        r.complete_fetch(&f, Ok(json!({ "tag": "ok", "val": { "value": "hello", "enabled": true, "editable": true } })), 2);
        let value = r.info_row_value(P, "r", "ITEM").unwrap();
        assert_eq!(value.value, "hello");
        let reg = &r.info_rows().lookup(P, "r").unwrap().reg;
        assert!(reg.is_editable_now(Some(value), true));
        assert!(
            !reg.is_editable_now(Some(value), false),
            "read-only library"
        );
        assert!(!reg.is_editable_now(None, true));
        assert!(
            r.request_info_row(P, "r", "ITEM", &tab, true, 3).is_none(),
            "cached"
        );

        call(
            &mut r,
            P,
            "refresh-info-row",
            vec![json!("r"), json!("ITEM")],
        )
        .unwrap();
        assert!(r.request_info_row(P, "r", "ITEM", &tab, true, 4).is_some());
        assert_eq!(
            r.info_row_value(P, "r", "ITEM").unwrap().value,
            "hello",
            "old value stays while it reloads"
        );

        let set = r.info_row_set_call(P, "r", "ITEM", &tab, "new");
        assert_eq!(
            (set.func, set.args[3].clone()),
            ("on-info-row-set", json!("new"))
        );
        assert_eq!(info_row_dom_id(P, "r"), "plug:t@zinc.test:info:r");
    }

    #[test]
    fn row_styles_merge_by_priority() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "register-row-style",
            vec![json!({ "styleId": "low", "trees": [], "priority": 1 })],
        )
        .unwrap();
        call(
            &mut r,
            OTHER,
            "register-row-style",
            vec![json!({ "styleId": "high", "trees": ["*"], "priority": 5 })],
        )
        .unwrap();
        call(
            &mut r,
            P,
            "register-row-style",
            vec![json!({ "styleId": "side", "trees": ["side-list"], "priority": 9 })],
        )
        .unwrap();

        let fetches = r.request_row_styles("main", &["A".to_owned()], 0);
        assert_eq!(
            fetches.len(),
            2,
            "the side-list style is not for the main list"
        );
        for f in &fetches {
            let styles = if f.id == "low" {
                json!([{ "textColor": { "tag": "token", "val": "primary" }, "background": { "tag": "rgba", "val": 255 }, "style": "bold" }])
            } else {
                json!([{ "textColor": { "tag": "token", "val": "error" }, "style": "normal" }])
            };
            r.complete_fetch(f, Ok(styles), 1);
        }
        let merged = r.row_style_for("A").unwrap();
        assert_eq!(
            merged.text_color,
            Some(json!({ "tag": "token", "val": "error" })),
            "higher priority wins"
        );
        assert_eq!(
            merged.background,
            Some(json!({ "tag": "rgba", "val": 255 })),
            "unset property comes from the lower one"
        );
        assert_eq!(merged.style, TextStyle::Bold, "normal does not erase bold");
        assert!(r.row_style_for("B").is_none());

        // an unstyled item (`none`) is cached as unstyled
        let f = r.request_row_styles("main", &["B".to_owned()], 2);
        for f in &f {
            r.complete_fetch(f, Ok(json!([null])), 3);
        }
        assert!(r.row_style_for("B").is_none());
        assert!(r
            .request_row_styles("main", &["B".to_owned()], 4)
            .is_empty());
    }

    #[test]
    fn decorations_use_tree_row_ids_and_the_first_plugin_wins() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "register-collection-decoration",
            vec![json!({ "decorationId": "d" })],
        )
        .unwrap();
        call(
            &mut r,
            OTHER,
            "register-collection-decoration",
            vec![json!({ "decorationId": "d" })],
        )
        .unwrap();
        let rows = vec![
            TreeRow {
                kind: RowKind::Collection,
                library: 1,
                key: Some("COLL1234".to_owned()),
            },
            TreeRow {
                kind: RowKind::Trash,
                library: 1,
                key: None,
            },
        ];
        assert_eq!(TreeRow::from_id(&rows[0].id()), Some(rows[0].clone()));
        assert_eq!(TreeRow::from_id(&rows[1].id()), Some(rows[1].clone()));

        let fetches = r.request_decorations(&rows, 0);
        assert_eq!(fetches.len(), 2);
        assert_eq!(fetches[0].call.func, "on-collection-decorations");
        assert_eq!(
            fetches[0].call.args[1],
            json!([{ "kind": "collection", "library": 1, "key": "COLL1234" }, { "kind": "trash", "library": 1 }])
        );
        r.complete_fetch(&fetches[0], Ok(json!([{ "badge": "3" }, null])), 1);
        r.complete_fetch(&fetches[1], Ok(json!([{ "badge": "9", "tooltip": "from other" }, { "icon": { "tag": "builtin", "val": "trash" } }])), 1);

        let d = r.decoration_for(&rows[0]).unwrap();
        assert_eq!(d.badge.as_deref(), Some("3"));
        assert_eq!(
            d.tooltip.as_deref(),
            Some("from other"),
            "later plugin fills the gap"
        );
        assert!(r.decoration_for(&rows[1]).unwrap().icon.is_some());
    }

    #[test]
    fn items_changed_marks_every_cache_of_those_items_stale() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = keys("K", 2);
        for f in r.request_column_values(P, "c", &ks, 0) {
            r.complete_fetch(&f, Ok(text_cells(&["a".into(), "b".into()])), 1);
        }
        r.items_changed(Some(&["K0001".to_owned()][..]));
        let again = r.request_column_values(P, "c", &ks, 2);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].keys, ["K0001"]);
    }

    #[test]
    fn restricted_registrations_need_their_permission() {
        let mut r = ExtendRegistry::new();
        let drop = json!({ "dropId": "d", "target": "item-list", "accepts": { "files": true }, "extensions": [], "label": plain("Drop") });
        let err = call(&mut r, P, "register-drop-target", vec![drop.clone()]).unwrap_err();
        assert_eq!(
            (tag_of(&err), err_message(&err)),
            ("permission-denied".to_owned(), "ui.drop".to_owned())
        );
        let fmt = json!({ "formatId": "f", "mimeType": "text/plain", "label": plain("F") });
        assert_eq!(
            tag_of(&call(&mut r, P, "register-drag-format", vec![fmt.clone()]).unwrap_err()),
            "permission-denied"
        );
        let panel = json!({ "panelId": "p", "title": plain("P"), "icon": {}, "side": "right", "defaultWidth": 300, "minWidth": 200, "tabKinds": [], "defaultOpen": true });
        let err = call(&mut r, P, "register-side-panel", vec![panel.clone()]).unwrap_err();
        assert_eq!(err_message(&err), "ui.windows");
        assert!(r.drop_targets().list().is_empty() && r.side_panels().list().is_empty());

        r.call(P, "register-drop-target", &[drop], &allow)
            .unwrap()
            .unwrap();
        r.call(P, "register-drag-format", &[fmt], &allow)
            .unwrap()
            .unwrap();
        r.call(P, "register-side-panel", &[panel], &allow)
            .unwrap()
            .unwrap();
        assert_eq!(r.side_panel_open(P, "p"), Some(true));
        call(
            &mut r,
            P,
            "set-side-panel-open",
            vec![json!("p"), json!(false)],
        )
        .unwrap();
        assert_eq!(r.side_panel_open(P, "p"), Some(false));
        assert_eq!(
            tag_of(
                &call(
                    &mut r,
                    P,
                    "set-side-panel-open",
                    vec![json!("nope"), json!(true)]
                )
                .unwrap_err()
            ),
            "not-found"
        );
    }

    #[test]
    fn pref_panes_check_their_parent_and_rows() {
        let mut r = ExtendRegistry::new();
        let child = json!({ "paneId": "child", "parent": "root", "order": 0, "content": { "tag": "view" }, "openCloseHooks": false });
        let err = call(&mut r, P, "register-pref-pane", vec![child.clone()]).unwrap_err();
        assert!(err_message(&err).contains("parent pane root is not registered"));

        let root = json!({ "paneId": "root", "order": 0, "content": { "tag": "rows", "val": [] }, "openCloseHooks": false });
        call(&mut r, P, "register-pref-pane", vec![root]).unwrap();
        call(&mut r, P, "register-pref-pane", vec![child]).unwrap();

        call(
            &mut r,
            P,
            "replace-pref-rows",
            vec![json!("root"), json!([{ "id": "r1" }])],
        )
        .unwrap();
        assert_eq!(r.replaced_pref_rows(P, "root").map(<[Value]>::len), Some(1));
        let err = call(
            &mut r,
            P,
            "replace-pref-rows",
            vec![json!("child"), json!([])],
        )
        .unwrap_err();
        assert!(err_message(&err).contains("is a view pane"));
        assert_eq!(
            tag_of(
                &call(
                    &mut r,
                    P,
                    "replace-pref-rows",
                    vec![json!("none"), json!([])]
                )
                .unwrap_err()
            ),
            "not-found"
        );
    }

    #[test]
    fn subscribe_events_replaces_the_flags_and_unknown_kinds_are_refused() {
        let mut r = ExtendRegistry::new();
        call(
            &mut r,
            P,
            "subscribe-events",
            vec![json!({ "selectionChanged": true, "themeChanged": true })],
        )
        .unwrap();
        assert_eq!(
            r.subscriptions(P),
            SubscribedEvents {
                selection_changed: true,
                view_changed: false,
                tab_changed: false,
                theme_changed: true
            }
        );
        call(
            &mut r,
            P,
            "subscribe-events",
            vec![json!({ "viewChanged": true })],
        )
        .unwrap();
        assert!(!r.subscriptions(P).selection_changed && r.subscriptions(P).view_changed);
        assert_eq!(r.subscribers().count(), 1);

        let err = call(&mut r, P, "unregister", vec![json!("tab"), json!("x")]).unwrap_err();
        assert_eq!(tag_of(&err), "invalid-argument");
    }

    #[test]
    fn unregister_removes_registrations_of_every_kind_and_their_state() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        for f in r.request_column_values(P, "c", &["A".to_owned()], 0) {
            r.complete_fetch(&f, Ok(text_cells(&["x".to_owned()])), 1);
        }
        call(&mut r, P, "unregister", vec![json!("column"), json!("c")]).unwrap();
        assert!(r.column_cell(P, "c", "A").is_none());
        assert!(r
            .request_column_values(P, "c", &["A".to_owned()], 2)
            .is_empty());

        call(&mut r, P, "register-shortcut", vec![json!({ "shortcutId": "s", "label": plain("S"), "scope": "global", "inCommandSearch": false })]).unwrap();
        call(
            &mut r,
            P,
            "register-virtual-collection",
            vec![json!({ "viewId": "v", "label": plain("V"), "libraries": [], "order": 0 })],
        )
        .unwrap();
        call(
            &mut r,
            P,
            "register-toolbar-view",
            vec![json!({ "viewId": "tv", "slot": "top-bar", "order": 0 })],
        )
        .unwrap();
        for (kind, id) in [
            ("shortcut", "s"),
            ("virtual-collection", "v"),
            ("toolbar-view", "tv"),
        ] {
            call(&mut r, P, "unregister", vec![json!(kind), json!(id)]).unwrap();
        }
        assert!(
            r.shortcuts().list().is_empty()
                && r.virtual_collections().list().is_empty()
                && r.toolbar_views().list().is_empty()
        );
    }

    #[test]
    fn clear_plugin_removes_only_that_plugins_registrations() {
        let mut r = ExtendRegistry::new();
        for plugin in [P, OTHER] {
            call(&mut r, plugin, "register-column", vec![column("c")]).unwrap();
            call(
                &mut r,
                plugin,
                "register-menu",
                vec![json!({ "menuId": "m", "target": "tab", "entries": [entry("e", "item")] })],
            )
            .unwrap();
            call(
                &mut r,
                plugin,
                "register-info-row",
                vec![info_row("r", "end")],
            )
            .unwrap();
            call(
                &mut r,
                plugin,
                "subscribe-events",
                vec![json!({ "tabChanged": true })],
            )
            .unwrap();
            for f in r.request_column_values(plugin, "c", &["A".to_owned()], 0) {
                r.complete_fetch(&f, Ok(text_cells(&["x".to_owned()])), 1);
            }
        }
        let before = r.revision();
        r.clear_plugin(P);
        assert!(r.revision() > before);
        assert!(r.columns().lookup(P, "c").is_none() && r.columns().lookup(OTHER, "c").is_some());
        assert!(r.menus().lookup(P, "m").is_none() && r.menus().lookup(OTHER, "m").is_some());
        assert!(r.info_rows().lookup(P, "r").is_none());
        assert!(r.column_cell(P, "c", "A").is_none() && r.column_cell(OTHER, "c", "A").is_some());
        assert_eq!(r.subscribers().count(), 1);
        // the id is free again for the restarted plugin
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();

        r.clear_all();
        assert!(r.columns().list().is_empty() && r.menus().list().is_empty());
    }

    #[test]
    fn shared_registry_routes_calls_and_ignores_functions_it_does_not_own() {
        let shared = SharedExtendRegistry::new();
        let other_handle = shared.clone();
        let args = [column("c")];
        assert_eq!(
            shared
                .call(P, "register-column", &args, &deny)
                .unwrap()
                .unwrap(),
            Value::Null
        );
        assert_eq!(
            other_handle.lock().columns().list().len(),
            1,
            "clones share one registry"
        );
        assert!(shared.call(P, "open-tab", &[], &deny).is_none());
        for f in HANDLED_FUNCTIONS {
            assert!(
                f.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
                "handled names are kebab-case: {f}"
            );
        }
    }

    #[test]
    fn column_limits_refuse_excess_registrations_and_long_ids_or_labels() {
        let mut r = ExtendRegistry::new();
        let long_key = "k".repeat(MAX_COLUMN_KEY_BYTES + 1);
        let err = call(&mut r, P, "register-column", vec![column(&long_key)]).unwrap_err();
        assert_eq!(tag_of(&err), "limit-exceeded");

        let long_label = json!({
            "dataKey": "lbl",
            "label": plain(&"l".repeat(MAX_COLUMN_LABEL_BYTES + 1)),
            "trees": [],
            "sort": "text",
            "align": "start",
        });
        let err = call(&mut r, P, "register-column", vec![long_label]).unwrap_err();
        assert_eq!(tag_of(&err), "limit-exceeded");

        for i in 0..MAX_COLUMNS_PER_PLUGIN {
            call(&mut r, P, "register-column", vec![column(&format!("c{i}"))]).unwrap();
        }
        let err = call(&mut r, P, "register-column", vec![column("over")]).unwrap_err();
        assert_eq!(tag_of(&err), "limit-exceeded");

        // All-or-none batch limit for a second plugin.
        let batch: Vec<Value> = (0..=MAX_COLUMNS_PER_PLUGIN)
            .map(|i| column(&format!("b{i}")))
            .collect();
        let err = call(&mut r, OTHER, "register-columns", vec![Value::Array(batch)]).unwrap_err();
        assert_eq!(tag_of(&err), "limit-exceeded");
        assert!(
            r.columns().list().iter().all(|c| c.plugin != OTHER),
            "rejected batch must register nothing"
        );
    }

    #[test]
    fn cell_payloads_are_shortened_on_utf8_boundaries() {
        let mut r = ExtendRegistry::new();
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        let ks = vec!["A".to_owned(), "B".to_owned()];
        let f = r.request_column_values(P, "c", &ks, 0).remove(0);
        let long_text = "é".repeat(MAX_CELL_TEXT_BYTES); // 2 bytes per char
        let long_tooltip = "中".repeat(MAX_CELL_TOOLTIP_BYTES); // 3 bytes per char
        let long_sort = "é".repeat(MAX_CELL_SORT_KEY_BYTES);
        let chips: Vec<Value> = (0..MAX_CELL_CHIPS + 5)
            .map(|_| json!({ "text": "é".repeat(MAX_CHIP_TEXT_BYTES) }))
            .collect();
        let answer = json!([
            {
                "body": { "tag": "text", "val": long_text },
                "tooltip": long_tooltip,
                "style": "normal",
                "sortKey": { "tag": "text", "val": long_sort },
            },
            {
                "body": { "tag": "chips", "val": chips },
                "style": "normal",
            },
        ]);
        assert!(r.complete_fetch(&f, Ok(answer), 1));

        let a = r.column_cell(P, "c", "A").unwrap();
        assert!(a.text().len() <= MAX_CELL_TEXT_BYTES);
        assert!(a.tooltip.as_deref().unwrap().len() <= MAX_CELL_TOOLTIP_BYTES);
        match a.sort_key.as_ref().unwrap() {
            SortKey::Text(s) => assert!(s.len() <= MAX_CELL_SORT_KEY_BYTES),
            SortKey::Number(_) => panic!("expected text sort key"),
        }
        let b = r.column_cell(P, "c", "B").unwrap();
        match &b.body {
            CellBody::Chips(list) => {
                assert_eq!(list.len(), MAX_CELL_CHIPS);
                assert!(list.iter().all(|c| c.text.len() <= MAX_CHIP_TEXT_BYTES));
            }
            _ => panic!("expected chips"),
        }
    }

    #[test]
    fn prune_column_caches_drops_unlisted_keys_and_tracks_reg_rev_and_epoch() {
        let mut r = ExtendRegistry::new();
        let reg0 = r.column_reg_revision();
        let epoch0 = r.plugin_epoch(P);
        call(&mut r, P, "register-column", vec![column("c")]).unwrap();
        assert!(r.column_reg_revision() > reg0);

        let ks = keys("K", 6);
        let f = r.request_column_values(P, "c", &ks, 0).remove(0);
        let vals: Vec<String> = (0..6).map(|i| i.to_string()).collect();
        r.complete_fetch(&f, Ok(text_cells(&vals)), 1);
        assert_eq!(r.max_column_cache_len(), 6);

        let keep: HashSet<&str> = ["K0000", "K0003"].into_iter().collect();
        r.prune_column_caches(&keep, 3);
        assert_eq!(r.max_column_cache_len(), 2);
        assert!(r.column_cell(P, "c", "K0000").is_some());
        assert!(r.column_cell(P, "c", "K0001").is_none());
        assert!(r.column_cell(P, "c", "K0003").is_some());

        let reg1 = r.column_reg_revision();
        call(&mut r, P, "unregister", vec![json!("column"), json!("c")]).unwrap();
        assert!(r.column_reg_revision() > reg1);

        r.clear_plugin(P);
        assert!(r.plugin_epoch(P) > epoch0);
    }
}
