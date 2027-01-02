//! The one list of keyboard shortcuts people can change.
//!
//! Every command that has a changeable shortcut is listed in [`COMMANDS`] with a stable id, a
//! plain-English label, a group and its default keys. The Settings page and the app both read this
//! list: Settings edits it, the app turns it into key bindings and answers "did this key press
//! mean that command?" through [`ShortcutRegistry::matches`].
//!
//! Chords are stored as text such as `ctrl-shift-l`. `ctrl` means "the main shortcut key": Ctrl on
//! Windows and Linux, Cmd on macOS. Only the shortcuts a person has changed are saved, so new
//! defaults reach everyone who has not customised that command, except where the person already
//! uses the chord for something else.
//!
//! No default may type a character: Windows and Linux report AltGr as Ctrl+Alt, so Ctrl+Alt
//! defaults need Shift, and a letter that AltGr+Shift types on a common layout is not usable.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

use gpui::Keystroke;

/// Returns `true` when running on macOS (compile-time on native macOS, runtime browser
/// `navigator.platform` / `navigator.userAgent` detection on `wasm32`, `false` on Windows/Linux).
pub fn is_macos_platform() -> bool {
    zn_ui_theme::tokens::is_macos_platform()
}

/// A command whose shortcut can be changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandDef {
    /// Stable id, saved with the preferences (for example `app.settings`).
    pub id: &'static str,
    /// What the command does, in plain English.
    pub label: &'static str,
    /// Heading shown on the Settings page.
    pub group: &'static str,
    /// Extra words the Settings filter matches.
    pub keywords: &'static str,
    /// Shortcuts used until the person changes them.
    pub defaults: &'static [&'static str],
}

pub const GROUP_LIBRARY: &str = "Library";
pub const GROUP_NAVIGATION: &str = "Navigation";
pub const GROUP_READER: &str = "Reader";
pub const GROUP_WINDOW: &str = "Window / Layout";
pub const GROUP_PLUGINS: &str = "Plugins";

/// How the ids of plugin commands start: `plugin:<plugin id>:<shortcut id>`.
const PLUGIN_PREFIX: &str = "plugin:";

/// The plugin and its own id of a command, when the command is one of a plugin.
pub fn plugin_command_parts(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix(PLUGIN_PREFIX)?.split_once(':')
}

/// Zotero's Ctrl+Shift+Alt+I. Only macOS gets it: AltGr+Shift+I types "Í" on the UK, Irish and
/// US-International layouts.
#[cfg(target_os = "macos")]
const IMPORT_CLIPBOARD_DEFAULTS: &[&str] = &["ctrl-alt-shift-i"];
#[cfg(not(target_os = "macos"))]
const IMPORT_CLIPBOARD_DEFAULTS: &[&str] = &[];

/// Every command with a changeable shortcut.
pub const COMMANDS: &[CommandDef] = &[
    CommandDef {
        id: "library.select_all",
        label: "Select all items",
        group: GROUP_LIBRARY,
        keywords: "select all items list",
        defaults: &["ctrl-a"],
    },
    CommandDef {
        id: "library.copy_citation",
        label: "Copy citation for the selected items",
        group: GROUP_LIBRARY,
        keywords: "quick copy cite in-text citation clipboard",
        defaults: &["ctrl-shift-a"],
    },
    CommandDef {
        id: "library.copy_bibliography",
        label: "Copy references for the selected items",
        group: GROUP_LIBRARY,
        keywords: "quick copy bibliography reference clipboard",
        defaults: &["ctrl-shift-c"],
    },
    CommandDef {
        id: "library.advanced_search",
        label: "Open the Advanced Search window",
        group: GROUP_LIBRARY,
        keywords: "advanced search saved search conditions find",
        defaults: &["ctrl-shift-f"],
    },
    CommandDef {
        id: "library.focus_search",
        label: "Go to the quick search box",
        group: GROUP_LIBRARY,
        keywords: "quick search find box focus filter list ctrl f",
        defaults: &["ctrl-shift-k"],
    },
    CommandDef {
        id: "library.new_item",
        label: "Add a new item",
        group: GROUP_LIBRARY,
        keywords: "new item create add book article",
        defaults: &["ctrl-n"],
    },
    CommandDef {
        id: "library.add_by_identifier",
        label: "Add an item by DOI, ISBN or other identifier",
        group: GROUP_LIBRARY,
        keywords: "add identifier doi isbn pmid arxiv lookup",
        defaults: &["ctrl-shift-n"],
    },
    CommandDef {
        id: "library.new_note",
        label: "New standalone note",
        group: GROUP_LIBRARY,
        keywords: "new note create standalone write",
        defaults: &["ctrl-shift-o"],
    },
    CommandDef {
        id: "library.import",
        label: "Import files",
        group: GROUP_LIBRARY,
        keywords: "import file bibtex ris zotero mendeley",
        defaults: &["ctrl-shift-i"],
    },
    CommandDef {
        id: "library.import_clipboard",
        label: "Import from the clipboard",
        group: GROUP_LIBRARY,
        keywords: "import clipboard paste bibtex ris",
        defaults: IMPORT_CLIPBOARD_DEFAULTS,
    },
    CommandDef {
        id: "tabs.next",
        label: "Go to the next tab",
        group: GROUP_NAVIGATION,
        keywords: "tab next switch document reader library",
        defaults: &["ctrl-tab", "ctrl-pagedown"],
    },
    CommandDef {
        id: "tabs.previous",
        label: "Go to the previous tab",
        group: GROUP_NAVIGATION,
        keywords: "tab previous back switch document reader library",
        defaults: &["ctrl-shift-tab", "ctrl-pageup"],
    },
    CommandDef {
        id: "tabs.new",
        label: "Open a new tab",
        group: GROUP_NAVIGATION,
        keywords: "tab new open pdf reader note editor start",
        defaults: &["ctrl-t"],
    },
    CommandDef {
        id: "tabs.close",
        label: "Close the current tab",
        group: GROUP_NAVIGATION,
        keywords: "tab close document reader settings",
        defaults: &["ctrl-w"],
    },
    CommandDef {
        id: "app.settings",
        label: "Open Settings",
        group: GROUP_NAVIGATION,
        keywords: "settings preferences options",
        defaults: &["ctrl-,"],
    },
    CommandDef {
        id: "app.shortcut_help",
        label: "Show the keyboard shortcuts list",
        group: GROUP_NAVIGATION,
        keywords: "shortcuts help overlay cheat sheet keys",
        defaults: &["f1", "ctrl-/"],
    },
    CommandDef {
        id: "nav.next_pane",
        label: "Move to the next pane",
        group: GROUP_NAVIGATION,
        keywords: "focus pane sidebar list details cycle",
        defaults: &["f6"],
    },
    CommandDef {
        id: "nav.previous_pane",
        label: "Move to the previous pane",
        group: GROUP_NAVIGATION,
        keywords: "focus pane sidebar list details cycle back",
        defaults: &["shift-f6"],
    },
    CommandDef {
        id: "app.focus_sidebar",
        label: "Go to the left sidebar",
        group: GROUP_NAVIGATION,
        keywords: "focus sidebar collections libraries tree",
        defaults: &["ctrl-shift-l"],
    },
    CommandDef {
        id: "reader.find",
        label: "Find in the open document",
        group: GROUP_READER,
        keywords: "find search pdf document text",
        defaults: &["ctrl-f"],
    },
    CommandDef {
        id: "reader.read_aloud",
        label: "Read aloud, or pause reading",
        group: GROUP_READER,
        keywords: "read aloud listen speech voice tts play pause",
        defaults: &["ctrl-shift-space"],
    },
    CommandDef {
        id: "reader.read_aloud_next",
        label: "Read aloud: next sentence",
        group: GROUP_READER,
        keywords: "read aloud skip forward sentence",
        defaults: &["alt-shift-right"],
    },
    CommandDef {
        id: "reader.read_aloud_previous",
        label: "Read aloud: previous sentence",
        group: GROUP_READER,
        keywords: "read aloud back sentence repeat",
        defaults: &["alt-shift-left"],
    },
    CommandDef {
        id: "reader.read_aloud_next_paragraph",
        label: "Read aloud: next paragraph",
        group: GROUP_READER,
        keywords: "read aloud skip paragraph",
        defaults: &["alt-shift-down"],
    },
    CommandDef {
        id: "reader.read_aloud_previous_paragraph",
        label: "Read aloud: start of the paragraph",
        group: GROUP_READER,
        keywords: "read aloud back paragraph",
        defaults: &["alt-shift-up"],
    },
    CommandDef {
        id: "app.toggle_sidebar",
        label: "Show or hide the left sidebar",
        group: GROUP_WINDOW,
        keywords: "sidebar collections left panel",
        defaults: &["ctrl-b"],
    },
    CommandDef {
        id: "app.toggle_item_pane",
        label: "Show or hide the right details pane",
        group: GROUP_WINDOW,
        keywords: "item pane details inspector right panel",
        defaults: &["ctrl-alt-r"],
    },
    CommandDef {
        id: "app.toggle_menubar",
        label: "Show or hide the menu bar",
        group: GROUP_WINDOW,
        keywords: "menu bar menubar",
        defaults: &["alt-m"],
    },
    CommandDef {
        id: "app.layout_edit",
        label: "Rearrange the panes",
        group: GROUP_WINDOW,
        keywords: "layout edit dock move panes arrange",
        defaults: &["ctrl-shift-m"],
    },
    CommandDef {
        id: "layout.undo",
        label: "Undo a pane move (while rearranging)",
        group: GROUP_WINDOW,
        keywords: "undo layout panes",
        defaults: &["ctrl-z"],
    },
    CommandDef {
        id: "app.sync_now",
        label: "Sync the library now",
        group: GROUP_WINDOW,
        keywords: "sync synchronise refresh zotero",
        defaults: &["ctrl-shift-s"],
    },
    CommandDef {
        id: "app.sync_status",
        label: "Show sync status",
        group: GROUP_WINDOW,
        keywords: "sync status conflicts",
        defaults: &["ctrl-shift-r"],
    },
    CommandDef {
        id: "app.quit",
        label: "Quit Zinc",
        group: GROUP_WINDOW,
        keywords: "quit exit close",
        defaults: &["ctrl-q"],
    },
];

/// Look one of Zinc's own commands up by id.
pub fn command(id: &str) -> Option<&'static CommandDef> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// The command a plugin registered under `id`. `default` is an `accelerator` of the plugin interface, such as
/// `mod+shift+k`. The same command is kept only once, for as long as Zinc runs.
pub fn plugin_command(plugin: &str, id: &str, label: &str, default: Option<&str>) -> &'static CommandDef {
    static KNOWN: Mutex<Vec<&'static CommandDef>> = Mutex::new(Vec::new());
    let command_id = format!("{PLUGIN_PREFIX}{plugin}:{id}");
    let default = default.and_then(plugin_default);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let same = |def: &&&'static CommandDef| {
        def.id == command_id && def.label == label && def.defaults.first().copied() == default.as_deref()
    };
    if let Some(def) = known.iter().find(same) {
        return def;
    }
    let keep = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let def: &'static CommandDef = Box::leak(Box::new(CommandDef {
        id: keep(command_id),
        label: keep(label.to_owned()),
        group: GROUP_PLUGINS,
        keywords: keep(plugin.to_owned()),
        defaults: Box::leak(default.map(keep).into_iter().collect()),
    }));
    known.push(def);
    def
}

/// The keys a plugin asks for, when it may have them without a question. They need Shift with the main shortcut key, or
/// a function key: the others belong to the text fields, the system and Zinc's fixed keys, and Ctrl+Alt is AltGr, which
/// types characters such as "@".
fn plugin_default(accelerator: &str) -> Option<String> {
    const FIXED: &[&str] = &[
        "ctrl-shift-z",
        "ctrl-shift-t",
        "ctrl-shift-g",
        "ctrl-shift-[",
        "ctrl-shift-]",
        "f2",
        "f3",
        "shift-f3",
    ];
    let chord = Chord::parse(&accelerator.replace('+', "-"))?;
    // Alt+F4 closes a window on Windows.
    let free = !chord.alt && (chord.is_function_key() || (chord.primary && chord.shift));
    let stored = chord.to_storage();
    (free && !FIXED.contains(&stored.as_str())).then_some(stored)
}

/// Localized display label for a shortcut command id.
pub fn localized_command_label(id: &str, fallback: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    let msg = match id {
        "library.select_all" => Some(MsgId::ShortcutSelectAll),
        "library.copy_citation" => Some(MsgId::ShortcutCopyCitation),
        "library.copy_bibliography" => Some(MsgId::ShortcutCopyBibliography),
        "library.advanced_search" => Some(MsgId::ShortcutAdvancedSearch),
        "library.focus_search" => Some(MsgId::ShortcutFocusSearch),
        "library.new_item" => Some(MsgId::ShortcutNewItem),
        "library.add_by_identifier" => Some(MsgId::ShortcutAddByIdentifier),
        "library.new_note" => Some(MsgId::ShortcutNewNote),
        "library.import" => Some(MsgId::ShortcutImportFiles),
        "library.import_clipboard" => Some(MsgId::ShortcutImportClipboard),
        "tabs.next" => Some(MsgId::ShortcutNextTab),
        "tabs.previous" => Some(MsgId::ShortcutPrevTab),
        "tabs.new" => Some(MsgId::ShortcutNewTab),
        "tabs.close" => Some(MsgId::ShortcutCloseTab),
        "app.settings" => Some(MsgId::ShortcutOpenSettings),
        "app.shortcut_help" => Some(MsgId::ShortcutShowHelp),
        "nav.next_pane" => Some(MsgId::ShortcutNextPane),
        "nav.previous_pane" => Some(MsgId::ShortcutPrevPane),
        "app.focus_sidebar" => Some(MsgId::ShortcutFocusSidebar),
        "reader.find" => Some(MsgId::ShortcutReaderFind),
        "reader.read_aloud" => Some(MsgId::ShortcutReadAloud),
        "reader.read_aloud_next" => Some(MsgId::ShortcutReadAloudNext),
        "reader.read_aloud_previous" => Some(MsgId::ShortcutReadAloudPrev),
        "reader.read_aloud_next_paragraph" => Some(MsgId::ShortcutReadAloudNextPara),
        "reader.read_aloud_previous_paragraph" => Some(MsgId::ShortcutReadAloudPrevPara),
        "app.toggle_sidebar" => Some(MsgId::ShortcutToggleSidebar),
        "app.toggle_item_pane" => Some(MsgId::ShortcutToggleItemPane),
        "app.toggle_menubar" => Some(MsgId::ShortcutToggleMenubar),
        "app.layout_edit" => Some(MsgId::ShortcutLayoutEdit),
        "layout.undo" => Some(MsgId::ShortcutLayoutUndo),
        "app.sync_now" => Some(MsgId::ShortcutSyncNow),
        "app.sync_status" => Some(MsgId::ShortcutSyncStatus),
        "app.quit" => Some(MsgId::ShortcutQuit),
        _ => None,
    };
    match msg {
        Some(m) => zn_ui_theme::tr(m),
        None => gpui::SharedString::from(fallback.to_owned()),
    }
}

/// Localized display label for a shortcut group header.
pub fn localized_group_label(group: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    match group {
        GROUP_LIBRARY => zn_ui_theme::tr(MsgId::ShortcutGroupLibrary),
        GROUP_NAVIGATION => zn_ui_theme::tr(MsgId::ShortcutGroupNavigation),
        GROUP_READER => zn_ui_theme::tr(MsgId::ShortcutGroupReader),
        GROUP_WINDOW => zn_ui_theme::tr(MsgId::ShortcutGroupWindow),
        GROUP_PLUGINS => zn_ui_theme::tr(MsgId::SettingsSecPlugins),
        _ => gpui::SharedString::from(group.to_owned()),
    }
}

/// Shortcuts that keep working as text editing keys, so they cannot be given to a command.
const RESERVED: &[(&str, &str)] = &[
    ("ctrl-c", "copying text"),
    ("ctrl-v", "pasting text"),
    ("ctrl-x", "cutting text"),
];

/// Key names that are modifiers, never the main key of a shortcut.
const MODIFIER_KEYS: &[&str] = &[
    "control", "ctrl", "shift", "alt", "option", "platform", "cmd", "command", "super", "win",
    "meta", "function", "fn", "primary", "mod",
];

/// One key combination: the main shortcut key (Ctrl, or Cmd on macOS), Alt, Shift and a key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chord {
    pub primary: bool,
    pub alt: bool,
    pub shift: bool,
    /// Lower-case key name as GPUI spells it: `l`, `,`, `f1`, `pageup`.
    pub key: String,
}

impl Chord {
    /// Read `ctrl-shift-l` (also `cmd-`, `primary-`, `mod-` for the main key). Case is ignored.
    pub fn parse(text: &str) -> Option<Chord> {
        let mut rest = text.trim().to_ascii_lowercase();
        let (mut primary, mut alt, mut shift) = (false, false, false);
        loop {
            let (flag, len) =
                if let Some(n) = prefix_len(&rest, &["ctrl-", "cmd-", "primary-", "mod-"]) {
                    (&mut primary, n)
                } else if let Some(n) = prefix_len(&rest, &["alt-"]) {
                    (&mut alt, n)
                } else if let Some(n) = prefix_len(&rest, &["shift-"]) {
                    (&mut shift, n)
                } else {
                    break;
                };
            *flag = true;
            rest.drain(..len);
        }
        if rest.is_empty() || MODIFIER_KEYS.contains(&rest.as_str()) {
            return None;
        }
        if rest.chars().count() > 1 && rest.contains('-') {
            return None;
        }
        Some(Chord {
            primary,
            alt,
            shift,
            key: rest,
        })
    }

    /// The chord a key press stands for. Modifier-only presses return `None`.
    pub fn from_keystroke(ks: &Keystroke) -> Option<Chord> {
        let key = ks.key.to_ascii_lowercase();
        if key.is_empty() || MODIFIER_KEYS.contains(&key.as_str()) {
            return None;
        }
        Some(Chord {
            primary: ks.modifiers.control || ks.modifiers.platform,
            alt: ks.modifiers.alt,
            shift: ks.modifiers.shift,
            key,
        })
    }

    /// Does this key press mean exactly this chord?
    pub fn matches(&self, ks: &Keystroke) -> bool {
        self.primary == (ks.modifiers.control || ks.modifiers.platform)
            && self.alt == ks.modifiers.alt
            && self.shift == ks.modifiers.shift
            && self.key.eq_ignore_ascii_case(&ks.key)
    }

    /// The saved form, for example `ctrl-shift-l`.
    pub fn to_storage(&self) -> String {
        self.build("ctrl")
    }

    /// The text GPUI key bindings use on this computer (`cmd-` on macOS, `ctrl-` elsewhere).
    pub fn to_gpui(&self) -> String {
        self.build(if is_macos_platform() { "cmd" } else { "ctrl" })
    }

    fn build(&self, primary_name: &str) -> String {
        let mut out = String::new();
        if self.primary {
            out.push_str(primary_name);
            out.push('-');
        }
        if self.alt {
            out.push_str("alt-");
        }
        if self.shift {
            out.push_str("shift-");
        }
        out.push_str(&self.key);
        out
    }

    /// Text for people, such as `Ctrl+Shift+L` (`Cmd+Shift+L` on macOS).
    pub fn display(&self) -> String {
        self.display_for(is_macos_platform())
    }

    pub fn display_for(&self, mac: bool) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.primary {
            parts.push(if mac { "Cmd" } else { "Ctrl" }.to_owned());
        }
        if self.alt {
            parts.push(if mac { "Option" } else { "Alt" }.to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        parts.push(display_key(&self.key));
        parts.join("+")
    }

    fn is_function_key(&self) -> bool {
        self.key.len() >= 2
            && self.key.starts_with('f')
            && self.key[1..].chars().all(|c| c.is_ascii_digit())
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

/// Keys written for Windows and Linux (`Ctrl+Shift+T`), as this computer spells them.
pub fn platform_keys(keys: &str) -> String {
    platform_keys_for(keys, is_macos_platform())
}

/// Like [`platform_keys`] for a chosen platform (`mac` spells Ctrl as Cmd and Alt as Option).
pub fn platform_keys_for(keys: &str, mac: bool) -> String {
    if mac {
        keys.replace("Ctrl+", "Cmd+").replace("Alt+", "Option+")
    } else {
        keys.to_owned()
    }
}

fn prefix_len(text: &str, prefixes: &[&str]) -> Option<usize> {
    prefixes
        .iter()
        .find(|p| text.len() > p.len() && text.starts_with(**p))
        .map(|p| p.len())
}

fn display_key(key: &str) -> String {
    match key {
        "escape" => "Esc".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k if k.starts_with('f') && k.len() > 1 && k[1..].chars().all(|c| c.is_ascii_digit()) => {
            k.to_uppercase()
        }
        k => {
            let mut chars = k.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// Why a shortcut could not be set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutError {
    UnknownCommand,
    /// A plain letter or other key on its own would break typing.
    NeedsModifier,
    Reserved(&'static str),
    /// Another command already uses these keys.
    InUse(&'static CommandDef),
}

impl fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use zn_i18n::{Arg, MsgId};
        match self {
            ShortcutError::UnknownCommand => f.write_str(zn_i18n::t(MsgId::ShortcutErrUnknown).as_str()),
            ShortcutError::NeedsModifier => f.write_str(zn_i18n::t(MsgId::ShortcutErrNeedsMod).as_str()),
            ShortcutError::Reserved(what) => {
                let what_tr = match *what {
                    "copying text" => zn_i18n::t(MsgId::ShortcutReservedCopy),
                    "pasting text" => zn_i18n::t(MsgId::ShortcutReservedPaste),
                    "cutting text" => zn_i18n::t(MsgId::ShortcutReservedCut),
                    other => zn_i18n::SharedText::Static(other),
                };
                f.write_str(&zn_i18n::tf(
                    MsgId::ShortcutErrReserved,
                    &[("what", Arg::Text(what_tr.as_str()))],
                ))
            }
            ShortcutError::InUse(cmd) => f.write_str(&zn_i18n::tf(
                MsgId::ShortcutErrInUse,
                &[("label", Arg::Text(cmd.label))],
            )),
        }
    }
}

impl std::error::Error for ShortcutError {}

/// The shortcuts in force: the defaults plus whatever a person has changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutRegistry {
    /// Command id to the saved chords. An empty list means "no shortcut".
    overrides: BTreeMap<String, Vec<String>>,
    /// The commands of the plugins that run now.
    plugins: Vec<&'static CommandDef>,
}

impl ShortcutRegistry {
    /// Defaults only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every command that can have a shortcut now: Zinc's own first, then those of the plugins.
    pub fn commands(&self) -> impl Iterator<Item = &'static CommandDef> + '_ {
        COMMANDS.iter().chain(self.plugins.iter().copied())
    }

    /// Look a command up by id.
    fn command(&self, id: &str) -> Option<&'static CommandDef> {
        self.commands().find(|c| c.id == id)
    }

    /// Take the commands of the plugins that run now. Returns whether something changed.
    ///
    /// While a plugin did not run, the person could give its keys to another command. The plugin loses them then.
    pub fn set_plugin_commands(&mut self, commands: Vec<&'static CommandDef>) -> bool {
        let changed = self.plugins != commands;
        let new: Vec<_> = commands.iter().filter(|new| self.command(new.id).is_none()).collect();
        for new in new {
            let Some(mut keys) = self.overrides.get(new.id).cloned() else { continue };
            let others = || COMMANDS.iter().chain(commands.iter().copied()).filter(|other| other.id != new.id);
            keys.retain(|key| !others().any(|other| self.overrides.get(other.id).is_some_and(|keys| keys.contains(key))));
            self.overrides.insert(new.id.to_owned(), keys);
        }
        self.plugins = commands;
        changed
    }

    /// Build from saved overrides. Unknown commands and unreadable chords are dropped, so an
    /// old or hand-edited preferences file never breaks start-up. Those of plugins stay: the plugins start later.
    pub fn from_overrides(saved: &BTreeMap<String, Vec<String>>) -> Self {
        let mut overrides = BTreeMap::new();
        for (id, chords) in saved {
            let def = command(id);
            if def.is_none() && plugin_command_parts(id).is_none() {
                continue;
            }
            let parsed: Vec<String> = chords
                .iter()
                .filter_map(|c| Chord::parse(c))
                .map(|c| c.to_storage())
                .collect();
            if def.is_some_and(|def| parsed == normalised(def.defaults)) {
                continue;
            }
            overrides.insert(id.clone(), parsed);
        }
        Self { overrides, plugins: Vec::new() }
    }

    /// What to save with the preferences.
    pub fn overrides(&self) -> &BTreeMap<String, Vec<String>> {
        &self.overrides
    }

    /// The chords for a command (empty when it has none). A default the person has given to
    /// another command is left to that command, and the default of a plugin command to the command that has it
    /// already.
    pub fn chords(&self, id: &str) -> Vec<Chord> {
        if let Some(saved) = self.overrides.get(id) {
            return saved.iter().filter_map(|c| Chord::parse(c)).collect();
        }
        let Some(def) = self.command(id) else {
            return Vec::new();
        };
        def.defaults
            .iter()
            .filter_map(|c| Chord::parse(c))
            .filter(|chord| !self.is_taken_by_person(chord))
            .filter(|chord| def.group != GROUP_PLUGINS || self.is_free_for_plugin(id, chord))
            .collect()
    }

    /// Whether neither a command of Zinc nor an earlier one of a plugin has these keys.
    fn is_free_for_plugin(&self, id: &str, chord: &Chord) -> bool {
        let stored = chord.to_storage();
        let mut earlier = self.plugins.iter().take_while(|c| c.id != id);
        !COMMANDS.iter().any(|c| self.chords(c.id).contains(chord))
            && !earlier.any(|c| c.defaults.contains(&stored.as_str()) && !self.overrides.contains_key(c.id))
    }

    fn is_taken_by_person(&self, chord: &Chord) -> bool {
        if self.overrides.is_empty() {
            return false;
        }
        // Overrides are kept in the storage form. Those of a plugin that does not run take nothing.
        let stored = chord.to_storage();
        self.overrides
            .iter()
            .any(|(id, chords)| chords.contains(&stored) && self.command(id).is_some())
    }

    /// GPUI key binding text for a command on this computer.
    pub fn gpui_keystrokes(&self, id: &str) -> Vec<String> {
        self.chords(id).iter().map(Chord::to_gpui).collect()
    }

    /// Does this key press mean the command?
    pub fn matches(&self, id: &str, keystroke: &Keystroke) -> bool {
        self.chords(id).iter().any(|c| c.matches(keystroke))
    }

    /// The command (if any) that this key press triggers.
    pub fn command_for(&self, keystroke: &Keystroke) -> Option<&'static CommandDef> {
        self.commands().find(|c| self.matches(c.id, keystroke))
    }

    /// Text for people: `Ctrl+B`, `F1 / Ctrl+/`, or `Not set`.
    pub fn display(&self, id: &str) -> String {
        self.display_for(id, is_macos_platform())
    }

    /// Like [`display`](Self::display) for a chosen platform (`mac` spells Ctrl as Cmd).
    pub fn display_for(&self, id: &str, mac: bool) -> String {
        let chords = self.chords(id);
        if chords.is_empty() {
            return "Not set".to_owned();
        }
        chords
            .iter()
            .map(|c| c.display_for(mac))
            .collect::<Vec<_>>()
            .join(" / ")
    }

    pub fn is_customised(&self, id: &str) -> bool {
        self.overrides.contains_key(id)
    }

    pub fn any_customised(&self) -> bool {
        !self.overrides.is_empty()
    }

    /// Is the chord allowed at all, and does another command already use it?
    pub fn check(
        &self,
        id: &str,
        chord: &Chord,
    ) -> Result<Option<&'static CommandDef>, ShortcutError> {
        if self.command(id).is_none() {
            return Err(ShortcutError::UnknownCommand);
        }
        if !(chord.primary || chord.alt || chord.is_function_key()) {
            return Err(ShortcutError::NeedsModifier);
        }
        let stored = chord.to_storage();
        if let Some((_, what)) = RESERVED.iter().find(|(k, _)| *k == stored) {
            return Err(ShortcutError::Reserved(*what));
        }
        Ok(self
            .commands()
            .find(|c| c.id != id && self.chords(c.id).contains(chord)))
    }

    /// Give a command this chord (replacing its current keys). If another command uses the
    /// chord this fails with [`ShortcutError::InUse`] unless `replace` is true, in which case the
    /// other command loses those keys. Returns the command that lost them, if any.
    pub fn assign(
        &mut self,
        id: &str,
        chord: &Chord,
        replace: bool,
    ) -> Result<Option<&'static CommandDef>, ShortcutError> {
        let clash = self.check(id, chord)?;
        if let Some(other) = clash {
            if !replace {
                return Err(ShortcutError::InUse(other));
            }
            let kept: Vec<String> = self
                .chords(other.id)
                .iter()
                .filter(|c| *c != chord)
                .map(Chord::to_storage)
                .collect();
            self.store(other, kept);
        }
        let def = self.command(id).ok_or(ShortcutError::UnknownCommand)?;
        self.store(def, vec![chord.to_storage()]);
        Ok(clash)
    }

    /// Put a command back to its default keys. Any other command that now holds one of those
    /// keys loses it; they are returned so the page can say so.
    pub fn reset(&mut self, id: &str) -> Vec<&'static CommandDef> {
        let Some(def) = self.command(id) else {
            return Vec::new();
        };
        self.overrides.remove(id);
        // The keys a plugin asks for are only a wish.
        if def.group == GROUP_PLUGINS {
            return Vec::new();
        }
        // Every default, also those another command holds now: it is about to lose them.
        let defaults: Vec<Chord> = def.defaults.iter().filter_map(|c| Chord::parse(c)).collect();
        let mut displaced = Vec::new();
        let others: Vec<_> = self.commands().filter(|c| c.id != id).collect();
        for other in others {
            let current = self.chords(other.id);
            if current.iter().any(|c| defaults.contains(c)) {
                let kept = current
                    .iter()
                    .filter(|c| !defaults.contains(c))
                    .map(Chord::to_storage)
                    .collect();
                self.store(other, kept);
                displaced.push(other);
            }
        }
        displaced
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }

    /// Saves the keys, unless they are the default ones. The keys a plugin asks for are saved too when the person
    /// chooses them: until then, the plugin gets them only if they are free.
    fn store(&mut self, def: &CommandDef, chords: Vec<String>) {
        if def.group != GROUP_PLUGINS && chords == normalised(def.defaults) {
            self.overrides.remove(def.id);
        } else {
            self.overrides.insert(def.id.to_owned(), chords);
        }
    }
}

fn normalised(defaults: &[&str]) -> Vec<String> {
    defaults
        .iter()
        .filter_map(|c| Chord::parse(c))
        .map(|c| c.to_storage())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(text: &'static str) -> Keystroke {
        Keystroke::parse(text).expect("keystroke")
    }

    fn chord(text: &str) -> Chord {
        Chord::parse(text).expect("chord")
    }

    #[test]
    fn a_plugin_command_gets_only_free_keys_and_keeps_those_the_person_chose() {
        let add = |id: &str, keys: &str| plugin_command("org@zinc.test", id, "Copy for Org", Some(keys));
        let copy = add("copy", "mod+shift+y");
        assert_eq!(copy.id, "plugin:org@zinc.test:copy");
        assert!(std::ptr::eq(copy, add("copy", "mod+shift+y")), "kept once");
        let same_keys = add("again", "mod+shift+y");
        let of_zinc = add("bib", "mod+shift+c");
        let plugins = vec![copy, same_keys, of_zinc, add("undo", "mod+z"), add("redo", "mod+shift+z"), add("letter", "alt+k"), add("f7", "f7")];

        let mut reg = ShortcutRegistry::new();
        assert!(reg.set_plugin_commands(plugins.clone()));
        assert!(!reg.set_plugin_commands(plugins.clone()));
        let shown: Vec<String> = plugins.iter().map(|c| reg.display_for(c.id, false)).collect();
        assert_eq!(shown, ["Ctrl+Shift+Y", "Not set", "Not set", "Not set", "Not set", "Not set", "F7"]);
        assert_eq!(reg.command_for(&ks("ctrl-shift-c")).map(|c| c.id), Some("library.copy_bibliography"));

        // The person may give a plugin the keys of Zinc, and Reset gives none back.
        assert_eq!(reg.assign(of_zinc.id, &chord("ctrl-shift-c"), false), Err(ShortcutError::InUse(command("library.copy_bibliography").unwrap())));
        reg.assign(of_zinc.id, &chord("ctrl-shift-c"), true).unwrap();
        assert_eq!(reg.command_for(&ks("ctrl-shift-c")).map(|c| c.id), Some(of_zinc.id));
        reg.assign(same_keys.id, &chord("ctrl-shift-y"), true).unwrap();
        assert_eq!([copy, same_keys].map(|c| reg.display_for(c.id, false)), ["Not set", "Ctrl+Shift+Y"]);
        reg.assign("app.settings", &chord("ctrl-shift-y"), true).unwrap();
        assert!(reg.reset(copy.id).is_empty());
        assert_eq!(reg.display_for(copy.id, false), "Not set");
        assert_eq!(reg.display_for("app.settings", false), "Ctrl+Shift+Y");

        // After a start the plugin runs later than Zinc. Without it, its keys are free.
        let mut later = ShortcutRegistry::from_overrides(reg.overrides());
        assert_eq!(later.command_for(&ks("ctrl-shift-c")), None);
        later.reset("library.copy_bibliography");
        assert_eq!(later.command_for(&ks("ctrl-shift-c")).map(|c| c.id), Some("library.copy_bibliography"));
        later.set_plugin_commands(plugins.clone());
        assert_eq!(later.display_for(of_zinc.id, false), "Ctrl+Shift+C");

        // The person gives the keys of a plugin that does not run to another command.
        later.set_plugin_commands(Vec::new());
        assert_eq!(later.assign("tabs.close", &chord("ctrl-shift-c"), false), Err(ShortcutError::InUse(command("library.copy_bibliography").unwrap())));
        later.assign("tabs.close", &chord("ctrl-shift-c"), true).unwrap();
        later.set_plugin_commands(plugins);
        assert_eq!(later.display_for(of_zinc.id, false), "Not set");
        assert_eq!(later.command_for(&ks("ctrl-shift-c")).map(|c| c.id), Some("tabs.close"));
    }

    #[test]
    fn a_plugin_gets_no_keys_that_are_used_elsewhere_but_those_that_are_free_again() {
        let keys = |keys: &str| plugin_command("keys@zinc.test", "copy", "Copy", Some(keys)).defaults.to_vec();
        for used in ["mod+shift+g", "mod+shift+[", "f2", "f3", "shift+f3", "alt+f4", "mod+k", "mod+alt+q", "mod+alt+shift+s"] {
            assert!(keys(used).is_empty(), "{used}");
        }
        assert_eq!(keys("shift+f8"), ["shift-f8"]);

        let [first, second] = ["first", "second"].map(|id| plugin_command("keys@zinc.test", id, "Copy", Some("mod+shift+y")));
        let mut reg = ShortcutRegistry::new();
        reg.set_plugin_commands(vec![first, second]);
        assert_eq!(reg.display_for(second.id, false), "Not set");
        reg.assign(first.id, &chord("ctrl-shift-j"), false).unwrap();
        assert_eq!(reg.display_for(second.id, false), "Ctrl+Shift+Y");
    }

    #[test]
    fn every_command_has_unique_id_and_defaults_that_do_not_clash() {
        let mut ids = std::collections::HashSet::new();
        let mut seen: Vec<(Chord, &str)> = Vec::new();
        for def in COMMANDS {
            assert!(ids.insert(def.id), "duplicate id {}", def.id);
            assert!(
                !def.defaults.is_empty() || def.id == "library.import_clipboard",
                "{} has no default",
                def.id
            );
            for d in def.defaults {
                let c =
                    Chord::parse(d).unwrap_or_else(|| panic!("{} default {d} unreadable", def.id));
                if let Some((_, other)) = seen.iter().find(|(s, _)| *s == c) {
                    panic!("{} and {other} share {d}", def.id);
                }
                seen.push((c, def.id));
            }
        }
    }

    #[test]
    fn no_default_uses_ctrl_alt_without_shift() {
        // Windows and Linux report AltGr as Ctrl+Alt, so such a chord fires while typing.
        // The one exception is a shipped, documented default: the details pane's Ctrl+Alt+R.
        for def in COMMANDS.iter().filter(|def| def.id != "app.toggle_item_pane") {
            for d in def.defaults {
                let c = chord(d);
                assert!(!(c.primary && c.alt && !c.shift), "{} default {d}", def.id);
            }
        }
    }

    #[test]
    fn a_chord_the_person_already_uses_is_not_given_to_a_new_default() {
        // Saved before Ctrl+Shift+M became the default for rearranging the panes.
        let mut saved = BTreeMap::new();
        saved.insert("app.sync_now".to_owned(), vec!["ctrl-shift-m".to_owned()]);
        let reg = ShortcutRegistry::from_overrides(&saved);
        assert_eq!(
            reg.command_for(&ks("ctrl-shift-m")).map(|c| c.id),
            Some("app.sync_now")
        );
        assert!(!reg.matches("app.layout_edit", &ks("ctrl-shift-m")));
        assert!(reg.gpui_keystrokes("app.layout_edit").is_empty());
        assert_eq!(reg.display("app.layout_edit"), "Not set");
    }

    #[test]
    fn defaults_apply_until_changed() {
        let reg = ShortcutRegistry::new();
        assert_eq!(reg.display_for("app.settings", false), "Ctrl+,");
        assert_eq!(reg.display_for("app.settings", true), "Cmd+,");
        assert_eq!(reg.display_for("app.shortcut_help", false), "F1 / Ctrl+/");
        assert!(reg.matches("app.toggle_sidebar", &ks("ctrl-b")));
        assert!(
            reg.matches("app.toggle_sidebar", &ks("cmd-b")),
            "cmd counts as the main key"
        );
        assert!(!reg.matches("app.toggle_sidebar", &ks("ctrl-shift-b")));
        assert!(reg.matches("nav.previous_pane", &ks("shift-f6")));
        assert!(!reg.matches("nav.next_pane", &ks("shift-f6")));
        assert!(!reg.any_customised());
    }

    #[test]
    fn parsing_and_formatting_chords() {
        let c = chord("Ctrl-Shift-L");
        assert_eq!(
            (c.primary, c.alt, c.shift, c.key.as_str()),
            (true, false, true, "l")
        );
        assert_eq!(c.to_storage(), "ctrl-shift-l");
        assert_eq!(c.display_for(false), "Ctrl+Shift+L");
        assert_eq!(c.display_for(true), "Cmd+Shift+L");
        assert_eq!(chord("cmd-,").to_storage(), "ctrl-,");
        assert_eq!(chord("ctrl--").key, "-");
        assert_eq!(chord("f1").display_for(false), "F1");
        assert_eq!(
            chord("ctrl-alt-pageup").display_for(false),
            "Ctrl+Alt+PageUp"
        );
        assert_eq!(
            chord("alt-ctrl-r").to_storage(),
            "ctrl-alt-r",
            "modifier order does not matter"
        );
        assert!(Chord::parse("").is_none());
        assert!(Chord::parse("ctrl-").is_none());
        assert!(Chord::parse("ctrl-shift").is_none());
        let g = chord("ctrl-alt-r").to_gpui();
        assert!(g == "ctrl-alt-r" || g == "cmd-alt-r");
        assert_eq!(
            Chord::from_keystroke(&ks("ctrl-shift-k")),
            Some(chord("ctrl-shift-k"))
        );
        assert!(Chord::from_keystroke(&Keystroke {
            key: "shift".into(),
            ..Keystroke::default()
        })
        .is_none());
    }

    #[test]
    fn override_changes_what_matches() {
        let mut reg = ShortcutRegistry::new();
        assert_eq!(
            reg.assign("app.settings", &chord("ctrl-j"), false),
            Ok(None)
        );
        assert!(reg.matches("app.settings", &ks("ctrl-j")));
        assert!(
            !reg.matches("app.settings", &ks("ctrl-,")),
            "the old keys stop working"
        );
        assert_eq!(reg.display_for("app.settings", false), "Ctrl+J");
        assert!(reg.is_customised("app.settings"));
        // Putting the default back clears the override.
        assert_eq!(
            reg.assign("app.settings", &chord("ctrl-,"), false),
            Ok(None)
        );
        assert!(!reg.is_customised("app.settings"));
    }

    #[test]
    fn clash_is_reported_and_only_replaced_when_confirmed() {
        let mut reg = ShortcutRegistry::new();
        let clash = reg.assign("app.settings", &chord("ctrl-b"), false);
        assert_eq!(
            clash,
            Err(ShortcutError::InUse(command("app.toggle_sidebar").unwrap()))
        );
        assert!(clash
            .unwrap_err()
            .to_string()
            .contains("Show or hide the left sidebar"));
        assert_eq!(
            reg.display_for("app.settings", false),
            "Ctrl+,",
            "nothing saved on a clash"
        );
        assert_eq!(
            reg.check("app.settings", &chord("ctrl-b")),
            Ok(command("app.toggle_sidebar"))
        );

        let lost = reg.assign("app.settings", &chord("ctrl-b"), true).unwrap();
        assert_eq!(lost.map(|c| c.id), Some("app.toggle_sidebar"));
        assert_eq!(reg.display("app.toggle_sidebar"), "Not set");
        assert!(reg.matches("app.settings", &ks("ctrl-b")));
        assert!(!reg.matches("app.toggle_sidebar", &ks("ctrl-b")));
    }

    #[test]
    fn replacing_one_of_two_keys_keeps_the_other() {
        let mut reg = ShortcutRegistry::new();
        reg.assign("app.settings", &chord("ctrl-/"), true).unwrap();
        assert_eq!(reg.display("app.shortcut_help"), "F1");
    }

    #[test]
    fn plain_keys_and_text_editing_keys_are_refused() {
        let reg = ShortcutRegistry::new();
        assert_eq!(
            reg.check("app.settings", &chord("j")),
            Err(ShortcutError::NeedsModifier)
        );
        assert_eq!(
            reg.check("app.settings", &chord("shift-j")),
            Err(ShortcutError::NeedsModifier)
        );
        assert!(matches!(
            reg.check("app.settings", &chord("ctrl-c")),
            Err(ShortcutError::Reserved(_))
        ));
        assert_eq!(reg.check("app.settings", &chord("f2")), Ok(None));
        assert_eq!(
            reg.check("no.such", &chord("ctrl-j")),
            Err(ShortcutError::UnknownCommand)
        );
    }

    #[test]
    fn reset_restores_defaults_and_frees_taken_keys() {
        let mut reg = ShortcutRegistry::new();
        reg.assign("app.settings", &chord("ctrl-b"), true).unwrap();
        // The sidebar command lost ctrl-b; resetting it takes the keys back from Settings.
        let displaced = reg.reset("app.toggle_sidebar");
        assert_eq!(
            displaced.iter().map(|c| c.id).collect::<Vec<_>>(),
            ["app.settings"]
        );
        assert!(reg.matches("app.toggle_sidebar", &ks("ctrl-b")));
        assert_eq!(reg.display("app.settings"), "Not set");
        reg.reset("app.settings");
        assert!(!reg.any_customised());

        reg.assign("app.quit", &chord("ctrl-alt-q"), false).unwrap();
        reg.assign("app.sync_now", &chord("ctrl-alt-s"), false)
            .unwrap();
        reg.reset_all();
        assert!(!reg.any_customised());
        assert!(reg.matches("app.quit", &ks("ctrl-q")));
    }

    #[test]
    fn saved_overrides_round_trip_and_bad_entries_are_ignored() {
        let mut reg = ShortcutRegistry::new();
        reg.assign("app.settings", &chord("ctrl-alt-j"), false)
            .unwrap();
        reg.assign("app.quit", &chord("ctrl-alt-q"), false).unwrap();
        let json = serde_json::to_string(reg.overrides()).unwrap();
        let back: BTreeMap<String, Vec<String>> = serde_json::from_str(&json).unwrap();
        assert_eq!(ShortcutRegistry::from_overrides(&back), reg);

        let mut messy = back.clone();
        messy.insert("gone.command".into(), vec!["ctrl-x".into()]);
        messy.insert(
            "app.sync_now".into(),
            vec!["not a chord-".into(), "ctrl-alt-y".into()],
        );
        messy.insert("app.toggle_sidebar".into(), vec!["ctrl-b".into()]); // same as the default
        let loaded = ShortcutRegistry::from_overrides(&messy);
        assert!(loaded.overrides().get("gone.command").is_none());
        assert!(!loaded.is_customised("app.toggle_sidebar"));
        assert_eq!(loaded.display_for("app.sync_now", false), "Ctrl+Alt+Y");
    }

    #[test]
    fn platform_chord_formatting_matches_macos_and_non_macos_conventions() {
        let reg = ShortcutRegistry::new();
        // Zotero's mapping: Shift+A copies the citation, Shift+C the bibliography.
        assert_eq!(
            reg.display_for("library.copy_citation", false),
            "Ctrl+Shift+A"
        );
        assert_eq!(
            reg.display_for("library.copy_citation", true),
            "Cmd+Shift+A"
        );
        assert_eq!(
            reg.display_for("library.copy_bibliography", false),
            "Ctrl+Shift+C"
        );
        assert_eq!(
            reg.display_for("library.copy_bibliography", true),
            "Cmd+Shift+C"
        );
        assert_eq!(
            reg.display_for("app.toggle_item_pane", false),
            "Ctrl+Alt+R"
        );
        assert_eq!(
            reg.display_for("app.toggle_item_pane", true),
            "Cmd+Option+R"
        );
        assert_eq!(reg.display_for("app.toggle_menubar", false), "Alt+M");
        assert_eq!(reg.display_for("app.toggle_menubar", true), "Option+M");

        let is_mac = is_macos_platform();
        assert_eq!(
            reg.display("app.toggle_item_pane"),
            reg.display_for("app.toggle_item_pane", is_mac)
        );
        let expected_gpui = if is_mac { "cmd-alt-r" } else { "ctrl-alt-r" };
        assert_eq!(chord("ctrl-alt-r").to_gpui(), expected_gpui);
    }
}
