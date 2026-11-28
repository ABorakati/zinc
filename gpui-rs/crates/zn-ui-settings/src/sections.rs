#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionId {
    Appearance,
    General,
    Sidebars,
    Layout,
    Reader,
    Cite,
    Sync,
    Files,
    Plugins,
    Integrations,
    Shortcuts,
    Updates,
    Advanced,
    Experimental,
}

impl SectionId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::General => "general",
            Self::Sidebars => "sidebars",
            Self::Layout => "layout",
            Self::Reader => "reader",
            Self::Cite => "cite",
            Self::Sync => "sync",
            Self::Files => "files",
            Self::Plugins => "plugins",
            Self::Integrations => "integrations",
            Self::Shortcuts => "shortcuts",
            Self::Updates => "updates",
            Self::Advanced => "advanced",
            Self::Experimental => "experimental",
        }
    }

    pub fn from_str_or_default(s: &str) -> Self {
        match s {
            "appearance" => Self::Appearance,
            "general" => Self::General,
            "sidebars" => Self::Sidebars,
            "layout" => Self::Layout,
            "reader" => Self::Reader,
            "cite" | "citations" => Self::Cite,
            "sync" => Self::Sync,
            "files" => Self::Files,
            "plugins" => Self::Plugins,
            "integrations" => Self::Integrations,
            "shortcuts" => Self::Shortcuts,
            "updates" => Self::Updates,
            "advanced" | "maintenance" | "system" => Self::Advanced,
            "experimental" => Self::Experimental,
            _ => Self::Appearance,
        }
    }
}

pub struct SectionMeta {
    pub id: SectionId,
    pub label: &'static str,
    pub icon: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
}

pub const ALL_SECTIONS: &[SectionMeta] = &[
    SectionMeta {
        id: SectionId::Appearance,
        label: "Appearance",
        icon: "palette",
        description: "Light or dark mode, colour scheme, and the interface font.",
        keywords: &["theme", "colour", "color", "dark", "light", "font", "size", "accent"],
    },
    SectionMeta {
        id: SectionId::General,
        label: "General",
        icon: "sliders-horizontal",
        description: "How items open and what the main window shows.",
        keywords: &["preferences", "options", "window", "search", "openurl", "pdf", "tags"],
    },
    SectionMeta {
        id: SectionId::Sidebars,
        label: "Sidebars",
        icon: "panel-left",
        description: "Which sidebar sections and tag controls are visible.",
        keywords: &["sidebar", "collections", "tags", "left", "right", "sections"],
    },
    SectionMeta {
        id: SectionId::Layout,
        label: "Layout",
        icon: "layout-dashboard",
        description: "Card density, metadata badges, and pane arrangement.",
        keywords: &["layout", "cards", "density", "compact", "comfortable", "badges", "icons"],
    },
    SectionMeta {
        id: SectionId::Reader,
        label: "Reader",
        icon: "file-text",
        description: "Defaults of the PDF reader and its Reading view.",
        keywords: &["reader", "pdf", "viewer", "zoom", "sepia", "scroll", "spread", "reading view"],
    },
    SectionMeta {
        id: SectionId::Cite,
        label: "Cite",
        icon: "quote",
        description: "Citation engine, searchable CSL style catalogue, custom .csl installer, and live preview.",
        keywords: &[
            "cite", "citation", "csl", "hayagriva", "citeproc", "apa", "vancouver", "ieee",
            "chicago", "nature", "lancet", "nejm", "jama", "mla", "harvard", "oscola",
            "bibliography", "custom",
        ],
    },
    SectionMeta {
        id: SectionId::Sync,
        label: "Sync",
        icon: "refresh-cw",
        description: "Zotero OAuth account, conflict policy, WebDAV storage, and sync diagnostics.",
        keywords: &["sync", "zotero", "oauth", "cloud", "webdav", "conflict", "refresh", "backup"],
    },
    SectionMeta {
        id: SectionId::Files,
        label: "Files & Storage",
        icon: "hard-drive",
        description: "Where the library database and attachment files live.",
        keywords: &["files", "storage", "database", "sqlite", "attachments", "path", "folder"],
    },
    SectionMeta {
        id: SectionId::Plugins,
        label: "Plugins",
        icon: "puzzle",
        description: "Sandboxed WebAssembly plugins, Wasmtime 50 AOT status, and permissions.",
        keywords: &["plugins", "extensions", "wasm", "wasmtime", "aot", "cwasm", "permissions"],
    },
    SectionMeta {
        id: SectionId::Integrations,
        label: "Integrations",
        icon: "plug",
        description: "Word processors, browser connector, local services, and MCP server.",
        keywords: &["word", "libreoffice", "chrome", "edge", "browser", "connector", "mcp", "translators", "services"],
    },
    SectionMeta {
        id: SectionId::Shortcuts,
        label: "Shortcuts",
        icon: "keyboard",
        description: "Searchable keyboard shortcuts across Library, Navigation, Tags, Reader, Notes, and Window.",
        keywords: &["keyboard", "shortcuts", "keys", "hotkeys", "bindings", "ctrl", "overlay"],
    },
    SectionMeta {
        id: SectionId::Updates,
        label: "Updates",
        icon: "download",
        description: "Zinc Native version, release channel, automatic checks, and manual update verification.",
        keywords: &["updates", "version", "channel", "stable", "beta", "release", "upgrade", "about"],
    },
    SectionMeta {
        id: SectionId::Advanced,
        label: "Advanced",
        icon: "wrench",
        description: "Diagnostic reports, data directory, first-run library setup, and database verification.",
        keywords: &[
            "advanced", "maintenance", "diagnostic", "report", "data directory", "explorer",
            "first run", "setup", "verify", "database", "sqlite", "integrity", "system",
        ],
    },
    SectionMeta {
        id: SectionId::Experimental,
        label: "Experimental",
        icon: "flask-conical",
        description: "Live UI hot-patching and native Rust core engine diagnostics.",
        keywords: &["experimental", "subsecond", "hot-reload", "rust", "gpui", "engines"],
    },
];

pub struct SettingMeta {
    pub id: &'static str,
    pub section: SectionId,
    pub group: Option<&'static str>,
    pub label: &'static str,
    pub description: Option<&'static str>,
    pub keywords: &'static [&'static str],
}

pub const ALL_SETTINGS: &[SettingMeta] = &[
    // ---- Appearance
    SettingMeta {
        id: "appearance.mode",
        section: SectionId::Appearance,
        group: None,
        label: "Theme",
        description: Some("Light, dark, or follow system."),
        keywords: &["dark mode", "light mode", "system", "night", "day", "colour scheme"],
    },
    SettingMeta {
        id: "appearance.scheme",
        section: SectionId::Appearance,
        group: None,
        label: "Colour scheme",
        description: Some("The accent used for buttons, selection and focus rings, in both light and dark."),
        keywords: &[
            "accent", "colour", "color", "quiet paper", "blue", "teal", "violet", "rose", "amber",
            "graphite", "custom", "hex", "primary",
        ],
    },
    SettingMeta {
        id: "appearance.font",
        section: SectionId::Appearance,
        group: None,
        label: "Interface font",
        description: Some("The font for menus, lists and panels. Item titles keep their serif."),
        keywords: &["typeface", "inter", "manrope", "ibm plex", "source sans", "system font"],
    },
    SettingMeta {
        id: "appearance.size",
        section: SectionId::Appearance,
        group: None,
        label: "Text size",
        description: Some("Base size of interface text. The default is 13 px."),
        keywords: &["font size", "zoom", "larger", "smaller", "scale", "12px", "13px", "14px", "15px"],
    },
    SettingMeta {
        id: "appearance.reset",
        section: SectionId::Appearance,
        group: None,
        label: "Reset appearance",
        description: Some("Back to Light theme, Quiet Paper, Inter, 13 px."),
        keywords: &["default", "restore", "reset"],
    },
    // ---- General
    SettingMeta {
        id: "general.sidebar",
        section: SectionId::General,
        group: Some("Window"),
        label: "Show the sidebar",
        description: Some("Collections and tags on the left of the library. The top bar button toggles it too."),
        keywords: &["panel", "collections", "left", "layout"],
    },
    SettingMeta {
        id: "general.item_pane",
        section: SectionId::General,
        group: Some("Window"),
        label: "Show the item pane",
        description: Some("Details of the selected item on the right of the library."),
        keywords: &["panel", "details", "right", "layout", "info"],
    },
    SettingMeta {
        id: "general.menubar",
        section: SectionId::General,
        group: Some("Window"),
        label: "Show the menu bar",
        description: Some("Display the classic menu strip at the top of the window."),
        keywords: &["menu", "menubar", "file", "edit", "view", "top"],
    },
    SettingMeta {
        id: "general.quick_search",
        section: SectionId::General,
        group: Some("Item list"),
        label: "Quick search mode",
        description: Some("What the filter box above the item list searches."),
        keywords: &["search", "filter", "title creator year", "all fields", "everything", "full text"],
    },
    SettingMeta {
        id: "general.view_mode",
        section: SectionId::General,
        group: Some("Item list"),
        label: "Default view",
        description: Some("Show items as cards or as a table. This is also the view the library opens in."),
        keywords: &["table", "cards", "list", "layout", "default view"],
    },
    SettingMeta {
        id: "general.group_by",
        section: SectionId::General,
        group: Some("Item list"),
        label: "Group by",
        description: Some("Show items grouped (for example by year) in the item list."),
        keywords: &["grouping", "year", "item type", "publication", "author"],
    },
    SettingMeta {
        id: "general.unread_dots",
        section: SectionId::General,
        group: Some("Item list"),
        label: "Show unread dots",
        description: Some("Show a small accent dot on items you have not opened yet."),
        keywords: &["unread", "read", "dots", "status", "indicator"],
    },
    SettingMeta {
        id: "general.openurl",
        section: SectionId::General,
        group: Some("Locate"),
        label: "OpenURL resolver",
        description: Some("Your library's OpenURL address. \"Library Lookup\" opens it with the item's details."),
        keywords: &["locate", "library lookup", "openurl", "resolver", "sfx", "alma"],
    },
    SettingMeta {
        id: "general.auto_attach_pdfs",
        section: SectionId::General,
        group: Some("Adding items"),
        label: "Automatically attach associated PDFs",
        description: Some("Find and attach available full-text PDFs when adding items by identifier or importing."),
        keywords: &["add item", "identifier", "doi", "isbn", "import", "pdf", "full text"],
    },
    SettingMeta {
        id: "general.auto_tag",
        section: SectionId::General,
        group: Some("Adding items"),
        label: "Automatically tag items with keywords",
        description: Some("Add tags from keywords and subject headings found in fetched metadata or imported files."),
        keywords: &["import", "tags", "keywords", "subjects", "metadata"],
    },
    // ---- Sidebars
    SettingMeta {
        id: "sidebars.library",
        section: SectionId::Sidebars,
        group: Some("Left sidebar"),
        label: "Show Library section",
        description: Some("Display My Library, Unfiled, Publications, Duplicates, and Trash."),
        keywords: &["library", "unfiled", "trash", "duplicates", "sidebar"],
    },
    SettingMeta {
        id: "sidebars.collections",
        section: SectionId::Sidebars,
        group: Some("Left sidebar"),
        label: "Show Collections section",
        description: Some("Display the collections tree and saved searches in the left sidebar."),
        keywords: &["collections", "folders", "tree", "saved searches", "sidebar"],
    },
    SettingMeta {
        id: "sidebars.tags",
        section: SectionId::Sidebars,
        group: Some("Left sidebar"),
        label: "Show Tags section",
        description: Some("Display the tag selector panel at the bottom of the left sidebar."),
        keywords: &["tags", "selector", "filter", "sidebar"],
    },
    SettingMeta {
        id: "sidebars.auto_tags",
        section: SectionId::Sidebars,
        group: Some("Left sidebar"),
        label: "Show automatic tags",
        description: Some("Include automatically imported tags alongside manual tags in the sidebar."),
        keywords: &["automatic", "tags", "keywords", "filter"],
    },
    SettingMeta {
        id: "sidebars.reset",
        section: SectionId::Sidebars,
        group: Some("Reset"),
        label: "Reset sidebars",
        description: Some("Show every sidebar section again and restore default panel widths."),
        keywords: &["reset", "default", "restore", "sidebar"],
    },
    // ---- Layout
    SettingMeta {
        id: "layout.card_density",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Card density",
        description: Some("Adjust vertical spacing and padding in the card list."),
        keywords: &["density", "comfortable", "compact", "spacing", "cards"],
    },
    SettingMeta {
        id: "layout.card_tags",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Show tags on cards",
        description: Some("Display coloured tag pills at the bottom of each item card."),
        keywords: &["tags", "pills", "cards", "metadata"],
    },
    SettingMeta {
        id: "layout.card_star",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Show star button on cards",
        description: Some("Display the quick favourite star icon on each item card."),
        keywords: &["star", "favourite", "favorite", "cards"],
    },
    SettingMeta {
        id: "layout.card_icons",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Show item type icons",
        description: Some("Display item type and PDF attachment icons in the item list."),
        keywords: &["icons", "item type", "pdf", "cards"],
    },
    SettingMeta {
        id: "layout.reset",
        section: SectionId::Layout,
        group: Some("Reset"),
        label: "Reset layout",
        description: Some("Put every pane, card badge, and panel width back to the default layout."),
        keywords: &["reset", "layout", "panes", "restore", "default"],
    },
    // ---- Reader
    SettingMeta {
        id: "reader.zoom",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Default zoom",
        description: Some("Zoom for a PDF opened for the first time."),
        keywords: &["fit width", "fit page", "100%", "125%", "150%", "scale", "magnification"],
    },
    SettingMeta {
        id: "reader.appearance",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Page appearance",
        description: Some("How the PDF pages are tinted."),
        keywords: &["normal", "dark", "sepia", "night", "invert", "tint"],
    },
    SettingMeta {
        id: "reader.scroll_mode",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Scroll mode",
        description: Some("How the pages of a PDF opened for the first time are laid out."),
        keywords: &["vertical", "horizontal", "wrapped", "scrolling", "layout"],
    },
    SettingMeta {
        id: "reader.spread_mode",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Page spreads",
        description: Some("Show two pages side by side, like an open book."),
        keywords: &["spread", "none", "odd", "even", "two-page", "facing"],
    },
    SettingMeta {
        id: "reader.reading_view",
        section: SectionId::Reader,
        group: Some("Reading view"),
        label: "Open in Reading view by default",
        description: Some("Open PDFs in the reflowed article view instead of fixed PDF pages."),
        keywords: &["reflow", "article", "reading mode", "reading view", "default"],
    },
    SettingMeta {
        id: "reader.reset",
        section: SectionId::Reader,
        group: Some("Reading view"),
        label: "Restore reader defaults",
        description: Some("Reset zoom, page appearance, scroll mode, spreads, and reading view."),
        keywords: &["reset", "restore", "default", "reader"],
    },
    // ---- Cite
    SettingMeta {
        id: "cite.engine",
        section: SectionId::Cite,
        group: Some("Citation engine"),
        label: "Citation engine",
        description: Some("citeproc-js (QuickJS-NG) is the default for full Zotero CSL fidelity; Hayagriva offers an ultra-fast pure-Rust alternative."),
        keywords: &["citeproc", "citeproc-js", "quickjs", "hayagriva", "rust", "engine", "csl"],
    },
    SettingMeta {
        id: "cite.style",
        section: SectionId::Cite,
        group: Some("CSL Style Catalogue"),
        label: "Searchable CSL style picker",
        description: Some("Choose from 36+ built-in academic styles or user-installed .csl files for Quick Copy, bibliography formatting, and Word citations."),
        keywords: &[
            "apa", "vancouver", "chicago", "ieee", "harvard", "nature", "science", "lancet",
            "bmj", "nejm", "jama", "cell", "plos", "mla", "springer", "elsevier", "acs", "aip",
            "ams", "oscola", "bluebook", "mhra", "turabian", "pnas", "frontiers", "mdpi",
            "asa", "apsa", "aaa", "din", "abnt", "gb/t 7714", "ama", "csl", "style",
        ],
    },
    SettingMeta {
        id: "cite.install",
        section: SectionId::Cite,
        group: Some("CSL Style Catalogue"),
        label: "Install local .csl…",
        description: Some("Validate a local CSL 1.0.2 XML file and copy it into %APPDATA%\\zotero-next-gpui\\styles."),
        keywords: &["install", "custom", "local", "csl", "xml", "import", "style"],
    },
    SettingMeta {
        id: "cite.preview",
        section: SectionId::Cite,
        group: Some("Live Preview"),
        label: "Live citation preview",
        description: Some("In-text citation and bibliography output formatted live with your selected style and engine."),
        keywords: &["preview", "bibliography", "in-text", "format", "sample", "citeproc"],
    },
    // ---- Sync
    SettingMeta {
        id: "sync.account",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Zotero account (OAuth)",
        description: Some("Sign in with Zotero OAuth or an API key to synchronize libraries, collections, and notes."),
        keywords: &["zotero", "account", "sign in", "oauth", "login", "api key", "sync"],
    },
    SettingMeta {
        id: "sync.status",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Library sync status & conflicts",
        description: Some("Synchronise with Zotero now or inspect pending changes and conflict resolution history."),
        keywords: &["sync", "sync now", "status", "conflicts", "zotero", "refresh"],
    },
    SettingMeta {
        id: "sync.conflict_policy",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Sync conflict policy",
        description: Some("Choose how Zinc resolves an item modified both locally and remotely since the previous sync."),
        keywords: &["conflict", "policy", "ask", "local", "remote", "both", "merge", "resolution"],
    },
    SettingMeta {
        id: "sync.webdav",
        section: SectionId::Sync,
        group: Some("File Storage"),
        label: "WebDAV attachment sync",
        description: Some("Optional WebDAV server for storing synced PDF attachments outside Zotero storage."),
        keywords: &["webdav", "storage", "attachments", "pdf", "cloud", "sync", "test"],
    },
    SettingMeta {
        id: "sync.engine",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Sync engine",
        description: Some("Native incremental synchronisation powered by zn-sync."),
        keywords: &["zn-sync", "incremental", "backup", "conflict"],
    },
    // ---- Files & Storage
    SettingMeta {
        id: "files.database",
        section: SectionId::Files,
        group: Some("Library"),
        label: "Active database path",
        description: Some("The SQLite database file currently backing this Zinc library."),
        keywords: &["database", "sqlite", "library.sqlite", "path", "location"],
    },
    SettingMeta {
        id: "files.attachments",
        section: SectionId::Files,
        group: Some("Attachments"),
        label: "Attachment storage directory",
        description: Some("Where imported PDFs, EPUBs, and web snapshots are stored on disk."),
        keywords: &["attachments", "storage", "folder", "pdf", "files", "directory"],
    },
    // ---- Plugins
    SettingMeta {
        id: "plugins.runtime",
        section: SectionId::Plugins,
        group: Some("WASM Runtime"),
        label: "Wasmtime 50 AOT plugin host",
        description: Some("WebAssembly component plugins run in capability-scoped sandboxes with precompiled .cwasm caching."),
        keywords: &["wasm", "wasmtime", "aot", "cwasm", "sandbox", "plugins"],
    },
    SettingMeta {
        id: "plugins.installed",
        section: SectionId::Plugins,
        group: Some("Installed Plugins"),
        label: "Installed Zinc plugins",
        description: Some("Enable or disable installed plugins and inspect their granted permission tiers."),
        keywords: &["installed", "plugins", "extensions", "permissions", "toggle"],
    },
    // ---- Integrations
    SettingMeta {
        id: "integrations.services",
        section: SectionId::Integrations,
        group: Some("Local Services & Translators"),
        label: "Local services & translators status",
        description: Some("Live status of the Connector HTTP server, MCP server, indexed Zotero translators, citeproc-js QuickJS-NG, and Wasmtime AOT."),
        keywords: &["services", "translators", "connector", "23119", "mcp", "citeproc", "quickjs", "wasmtime", "aot"],
    },
    SettingMeta {
        id: "integrations.browser",
        section: SectionId::Integrations,
        group: Some("Browser"),
        label: "Browser connector (Edge / Chrome)",
        description: Some("Save papers and PDFs from Edge or Chrome directly into your library via zn-connector."),
        keywords: &["browser", "connector", "chrome", "edge", "extension", "save"],
    },
    SettingMeta {
        id: "integrations.word",
        section: SectionId::Integrations,
        group: Some("Word processors"),
        label: "Word & LibreOffice plugins",
        description: Some("Cite-while-you-write add-ins inserting Zotero-compatible citation fields."),
        keywords: &["word", "microsoft word", "libreoffice", "plugin", "add-in", "cite"],
    },
    SettingMeta {
        id: "integrations.mcp",
        section: SectionId::Integrations,
        group: Some("AI & Automation"),
        label: "MCP server",
        description: Some("Local Model Context Protocol server exposing search, full text, annotations, and bibliography tools."),
        keywords: &["mcp", "model context protocol", "ai", "claude", "agent", "server"],
    },
    // ---- Shortcuts
    SettingMeta {
        id: "shortcuts.reference",
        section: SectionId::Shortcuts,
        group: None,
        label: "Keyboard shortcuts reference",
        description: Some("Filter shortcuts by action or keycap across Library, Navigation, Tags 1–9, Reader, Notes, and Window/Layout."),
        keywords: &[
            "keyboard", "shortcuts", "overlay", "help", "library", "navigation", "tags", "1-9",
            "reader", "notes", "window", "layout", "ctrl+f", "ctrl+shift+k", "ctrl+shift+a",
            "ctrl+shift+c", "ctrl+n", "ctrl+a", "delete", "enter", "f6", "ctrl+,",
        ],
    },
    // ---- Updates
    SettingMeta {
        id: "updates.version",
        section: SectionId::Updates,
        group: Some("Release"),
        label: "Current version",
        description: Some("The version and native runtime architecture of this Zinc build."),
        keywords: &["version", "0.1.0", "zinc native", "gpui", "subsecond", "rust", "about"],
    },
    SettingMeta {
        id: "updates.channel",
        section: SectionId::Updates,
        group: Some("Release"),
        label: "Update channel",
        description: Some("Stable receives verified releases; Beta receives early GPUI parity updates."),
        keywords: &["channel", "stable", "beta", "release", "track"],
    },
    SettingMeta {
        id: "updates.auto_check",
        section: SectionId::Updates,
        group: Some("Checks"),
        label: "Automatic update check",
        description: Some("Check for signed Zinc Native updates on startup and once daily."),
        keywords: &["automatic", "auto", "check", "daily", "startup", "updates"],
    },
    SettingMeta {
        id: "updates.check",
        section: SectionId::Updates,
        group: Some("Checks"),
        label: "Check for updates",
        description: Some("Updates are cryptographically signed and verified before installation."),
        keywords: &["check", "update", "upgrade", "latest", "release"],
    },
    // ---- Advanced & Maintenance
    SettingMeta {
        id: "advanced.diagnostics",
        section: SectionId::Advanced,
        group: Some("Diagnostics & Setup"),
        label: "Diagnostic report",
        description: Some("Generate a structured snapshot of database health, runtime engines, translators, and active services."),
        keywords: &["diagnostic", "report", "health", "troubleshoot", "logs", "debug"],
    },
    SettingMeta {
        id: "advanced.first_run",
        section: SectionId::Advanced,
        group: Some("Diagnostics & Setup"),
        label: "First-run library setup",
        description: Some("Open the onboarding wizard to link an existing Zotero library or initialize a new library folder."),
        keywords: &["first run", "setup", "wizard", "onboarding", "zotero", "migrate"],
    },
    SettingMeta {
        id: "advanced.data_dir",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Data directory",
        description: Some("Reveal the local folder storing your SQLite library, attachments, preferences, and custom CSL styles."),
        keywords: &["data directory", "folder", "explorer", "appdata", "open", "storage", "path"],
    },
    SettingMeta {
        id: "advanced.verify_db",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Verify library database",
        description: Some("Verify SQLite file integrity, reload library indices, and confirm item, collection, and tag counts."),
        keywords: &["verify", "database", "sqlite", "integrity", "check", "maintenance", "repair"],
    },
    // ---- Experimental
    SettingMeta {
        id: "experimental.hot_reload",
        section: SectionId::Experimental,
        group: Some("Live Development"),
        label: "Live UI hot-reload (subsecond)",
        description: Some("Recompiles and hot-patches GPUI render closures in-process without losing library state."),
        keywords: &["subsecond", "hot-reload", "hotpatch", "dx", "live", "dev"],
    },
    SettingMeta {
        id: "experimental.engines",
        section: SectionId::Experimental,
        group: Some("Native Rust Core"),
        label: "In-process Rust engines",
        description: Some("Zero-copy native crates compiled directly into the GPUI desktop binary."),
        keywords: &["zn-db", "zn-search", "zn-cite", "zn-notes", "zn-pdf", "zn-pdf-annot", "rust", "native"],
    },
];

pub struct ShortcutEntry {
    pub group: &'static str,
    pub label: &'static str,
    pub keys: &'static str,
    pub keywords: &'static str,
}

pub const ALL_SHORTCUTS: &[ShortcutEntry] = &[
    // ---- Library
    ShortcutEntry {
        group: "Library",
        label: "New item",
        keys: "Ctrl+N",
        keywords: "create add item reference",
    },
    ShortcutEntry {
        group: "Library",
        label: "Add item by identifier (DOI / ISBN / PMID)",
        keys: "Ctrl+Shift+I",
        keywords: "doi isbn pmid arxiv magic wand identifier",
    },
    ShortcutEntry {
        group: "Library",
        label: "Quick Copy citation",
        keys: "Ctrl+Shift+A",
        keywords: "copy cite in-text citation",
    },
    ShortcutEntry {
        group: "Library",
        label: "Quick Copy bibliography",
        keys: "Ctrl+Shift+C",
        keywords: "copy bibliography reference",
    },
    ShortcutEntry {
        group: "Library",
        label: "Import library file (BibTeX / RIS / CSL-JSON)",
        keys: "Ctrl+Shift+M",
        keywords: "import bibtex ris csl json",
    },
    ShortcutEntry {
        group: "Library",
        label: "Export library or collection",
        keys: "Ctrl+Shift+E",
        keywords: "export bibtex ris csl",
    },
    ShortcutEntry {
        group: "Library",
        label: "Open item PDF or primary attachment",
        keys: "Enter",
        keywords: "open pdf epub attachment reader",
    },
    ShortcutEntry {
        group: "Library",
        label: "Select all items",
        keys: "Ctrl+A",
        keywords: "select all items",
    },
    ShortcutEntry {
        group: "Library",
        label: "Move selected items to Trash",
        keys: "Delete",
        keywords: "trash delete remove",
    },
    // ---- Navigation
    ShortcutEntry {
        group: "Navigation",
        label: "Focus quick search",
        keys: "Ctrl+F",
        keywords: "search find filter",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Open command palette",
        keys: "Ctrl+Shift+K",
        keywords: "command palette quick jump",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Move through items or sidebar rows",
        keys: "Up / Down",
        keywords: "arrow move next previous",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Extend item selection",
        keys: "Shift+Up / Shift+Down",
        keywords: "select range multi-select",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Collapse / expand attachments or collection",
        keys: "Left / Right",
        keywords: "tree expand collapse children",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Jump to first / last row",
        keys: "Home / End",
        keywords: "top bottom first last",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Cycle focus across panes",
        keys: "F6",
        keywords: "focus pane sidebar list inspector",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Open Settings",
        keys: "Ctrl+,",
        keywords: "settings preferences options",
    },
    // ---- Tags 1-9
    ShortcutEntry {
        group: "Tags 1–9",
        label: "Toggle coloured tag at position 1–9",
        keys: "1–9",
        keywords: "tags colour color slot quick tag",
    },
    ShortcutEntry {
        group: "Tags 1–9",
        label: "Focus tag filter box",
        keys: "Ctrl+Shift+G",
        keywords: "tag selector filter",
    },
    ShortcutEntry {
        group: "Tags 1–9",
        label: "Clear active search or tag filter",
        keys: "Esc",
        keywords: "clear reset filter escape",
    },
    // ---- Reader
    ShortcutEntry {
        group: "Reader",
        label: "Zoom PDF in / out",
        keys: "Ctrl++ / Ctrl+-",
        keywords: "zoom scale pdf magnify",
    },
    ShortcutEntry {
        group: "Reader",
        label: "Fit PDF to page width",
        keys: "Ctrl+0",
        keywords: "fit width zoom reset pdf",
    },
    ShortcutEntry {
        group: "Reader",
        label: "Previous / next PDF page",
        keys: "PageUp / PageDown",
        keywords: "page scroll navigate pdf",
    },
    ShortcutEntry {
        group: "Reader",
        label: "Toggle highlight annotation tool",
        keys: "H",
        keywords: "highlight annotate pdf",
    },
    ShortcutEntry {
        group: "Reader",
        label: "Toggle reflowed Reading view",
        keys: "Ctrl+Shift+R",
        keywords: "reading view reflow article pdf",
    },
    ShortcutEntry {
        group: "Reader",
        label: "Close active reader tab",
        keys: "Ctrl+W",
        keywords: "close tab pdf reader",
    },
    // ---- Notes
    ShortcutEntry {
        group: "Notes",
        label: "Create child note for selected item",
        keys: "Ctrl+Shift+N",
        keywords: "note markdown child add",
    },
    ShortcutEntry {
        group: "Notes",
        label: "Bold / italic in note editor",
        keys: "Ctrl+B / Ctrl+I",
        keywords: "bold italic formatting markdown",
    },
    ShortcutEntry {
        group: "Notes",
        label: "Save note edits",
        keys: "Ctrl+S",
        keywords: "save note persist",
    },
    // ---- Window / Layout
    ShortcutEntry {
        group: "Window / Layout",
        label: "Toggle left sidebar",
        keys: "Ctrl+Shift+L",
        keywords: "sidebar collections left panel",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Toggle right item pane",
        keys: "Ctrl+Shift+P",
        keywords: "item pane inspector details right",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Toggle light / dark theme",
        keys: "Ctrl+Shift+T",
        keywords: "theme light dark appearance",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Synchronise library now",
        keys: "Ctrl+Shift+Y",
        keywords: "sync zotero refresh",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Open Keyboard Shortcuts overlay",
        keys: "?",
        keywords: "shortcuts help overlay cheat sheet",
    },
];

pub fn query_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn section_meta(id: SectionId) -> &'static SectionMeta {
    ALL_SECTIONS
        .iter()
        .find(|s| s.id == id)
        .unwrap_or(&ALL_SECTIONS[0])
}

pub fn setting_matches(setting: &SettingMeta, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let sec = section_meta(setting.section);
    tokens.iter().all(|tok| {
        setting.label.to_ascii_lowercase().contains(tok)
            || setting
                .description
                .is_some_and(|d| d.to_ascii_lowercase().contains(tok))
            || setting
                .group
                .is_some_and(|g| g.to_ascii_lowercase().contains(tok))
            || setting
                .keywords
                .iter()
                .any(|k| k.to_ascii_lowercase().contains(tok))
            || sec.label.to_ascii_lowercase().contains(tok)
            || sec.description.to_ascii_lowercase().contains(tok)
            || sec
                .keywords
                .iter()
                .any(|k| k.to_ascii_lowercase().contains(tok))
    })
}

pub fn matching_settings_for_section(
    section: SectionId,
    tokens: &[String],
) -> Vec<&'static SettingMeta> {
    ALL_SETTINGS
        .iter()
        .filter(|s| s.section == section && setting_matches(s, tokens))
        .collect()
}

pub fn section_match_count(section: SectionId, tokens: &[String]) -> usize {
    ALL_SETTINGS
        .iter()
        .filter(|s| s.section == section && setting_matches(s, tokens))
        .count()
}

pub fn total_match_count(tokens: &[String]) -> usize {
    ALL_SETTINGS
        .iter()
        .filter(|s| setting_matches(s, tokens))
        .count()
}

pub fn matching_shortcuts(query: &str) -> Vec<&'static ShortcutEntry> {
    let tokens = query_tokens(query);
    if tokens.is_empty() {
        return ALL_SHORTCUTS.iter().collect();
    }
    ALL_SHORTCUTS
        .iter()
        .filter(|sc| {
            let group = sc.group.to_ascii_lowercase();
            let label = sc.label.to_ascii_lowercase();
            let keys = sc.keys.to_ascii_lowercase();
            let kw = sc.keywords.to_ascii_lowercase();
            tokens.iter().all(|tok| {
                group.contains(tok)
                    || label.contains(tok)
                    || keys.contains(tok)
                    || kw.contains(tok)
            })
        })
        .collect()
}
