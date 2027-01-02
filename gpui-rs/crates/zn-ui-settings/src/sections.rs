#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionId {
    Appearance,
    General,
    Sidebars,
    Layout,
    Reader,
    ReadAloud,
    Cite,
    Bbt,
    Sync,
    Files,
    #[cfg(not(target_arch = "wasm32"))]
    FullText,
    Plugins,
    Ai,
    Integrations,
    Shortcuts,
    Updates,
    Advanced,
    Experimental,
    About,
}

impl SectionId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::General => "general",
            Self::Sidebars => "sidebars",
            Self::Layout => "layout",
            Self::Reader => "reader",
            Self::ReadAloud => "read-aloud",
            Self::Cite => "cite",
            Self::Bbt => "bbt",
            Self::Sync => "sync",
            Self::Files => "files",
            #[cfg(not(target_arch = "wasm32"))]
            Self::FullText => "fulltext",
            Self::Plugins => "plugins",
            Self::Ai => "ai",
            Self::Integrations => "integrations",
            Self::Shortcuts => "shortcuts",
            Self::Updates => "updates",
            Self::Advanced => "advanced",
            Self::Experimental => "experimental",
            Self::About => "about",
        }
    }

    pub fn from_str_or_default(s: &str) -> Self {
        match s {
            "appearance" => Self::Appearance,
            "general" => Self::General,
            "sidebars" => Self::Sidebars,
            "layout" => Self::Layout,
            "reader" => Self::Reader,
            "read-aloud" | "read_aloud" | "tts" | "text-to-speech" => Self::ReadAloud,
            "cite" | "citations" => Self::Cite,
            "bbt" | "better-bibtex" | "betterbibtex" => Self::Bbt,
            "sync" => Self::Sync,
            "files" => Self::Files,
            #[cfg(not(target_arch = "wasm32"))]
            "fulltext" | "find-full-text" => Self::FullText,
            "plugins" => Self::Plugins,
            "ai" | "ai-chat" | "mcp" => Self::Ai,
            "integrations" => Self::Integrations,
            "shortcuts" => Self::Shortcuts,
            "updates" => Self::Updates,
            "advanced" | "maintenance" | "system" => Self::Advanced,
            "experimental" => Self::Experimental,
            "about" | "licences" | "licenses" | "credits" => Self::About,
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
        description: "Light or dark mode, surface palette, colour scheme, contrast, corners, and fonts.",
        keywords: &[
            "theme", "palette", "colour", "color", "dark", "light", "font", "size", "accent",
            "contrast", "corners", "json",
        ],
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
        keywords: &[
            "layout",
            "cards",
            "density",
            "compact",
            "comfortable",
            "badges",
            "icons",
            "item pane",
            "top pane",
            "expanded",
        ],
    },
    SectionMeta {
        id: SectionId::Reader,
        label: "Reader",
        icon: "file-text",
        description: "Defaults of the PDF reader and its Reading view.",
        keywords: &["reader", "pdf", "viewer", "zoom", "sepia", "scroll", "spread", "reading view", "gpu", "hardware"],
    },
    SectionMeta {
        id: SectionId::ReadAloud,
        label: "Read Aloud",
        icon: "speech",
        description: "Have papers read to you: the voice, how mathematics and chemistry are read, and online or local voices.",
        keywords: &[
            "read aloud", "tts", "text to speech", "speech", "voice", "listen", "audio",
            "openai", "azure", "speechify", "kokoro", "local model", "pronunciation",
        ],
    },
    SectionMeta {
        id: SectionId::Cite,
        label: "Cite",
        icon: "quote",
        description: "Citation formatting style, online Zotero style search, custom style files, and live preview.",
        keywords: &[
            "cite", "citation", "csl", "apa", "vancouver", "ieee", "chicago", "nature", "lancet",
            "nejm", "jama", "mla", "harvard", "oscola", "bibliography", "custom", "zotero",
            "online", "repository",
        ],
    },
    SectionMeta {
        id: SectionId::Bbt,
        label: "Better BibTeX",
        icon: "key-round",
        description: "How citation keys are made, what Copy Citation Key copies, and files that update on their own.",
        keywords: &[
            "better bibtex", "bibtex", "biblatex", "citation key", "citekey", "formula", "pin",
            "latex", "pandoc", "quick copy", "automatic export", "auto-export", "bib", "csl json",
            "yaml",
        ],
    },
    SectionMeta {
        id: SectionId::Sync,
        label: "Sync",
        icon: "refresh-cw",
        description: "Zotero account, conflict handling, WebDAV file storage, and sync status.",
        keywords: &["sync", "zotero", "account", "cloud", "webdav", "conflict", "refresh", "backup"],
    },
    SectionMeta {
        id: SectionId::Files,
        label: "Files & Storage",
        icon: "hard-drive",
        description: "Where your library file, attachment folders, and watched import folders are stored.",
        keywords: &[
            "files", "storage", "library", "attachments", "path", "folder", "watched",
            "auto-import", "downloads",
        ],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SectionMeta {
        id: SectionId::FullText,
        label: "Find Full Text",
        icon: "search",
        description: "Set up university or library sign-in (OpenAthens, Shibboleth, or EZproxy) and choose which open-access PDF sources Zinc tries first.",
        keywords: &[
            "find pdf", "open access", "resolver", "attachment", "full text",
            "institution", "university", "library", "sso", "sign in",
            "openathens", "shibboleth", "saml", "ezproxy", "proxy", "proxies",
        ],
    },
    SectionMeta {
        id: SectionId::Plugins,
        label: "Plugins",
        icon: "puzzle",
        description: "Install and manage sandboxed WASM plugins, web extractors, and optional Zotero site translators.",
        keywords: &[
            "plugins", "extensions", "install", "uninstall", "remove", "sandbox", "security",
            "permissions", "wasm", "extractors", "translators", "zotero", "sync", "capture",
        ],
    },
    SectionMeta {
        id: SectionId::Ai,
        label: "AI",
        icon: "sparkles",
        description: "AI Chat, tools for other AI apps, and search by meaning (semantic search).",
        keywords: &["assistant", "artificial intelligence"],
    },
    SectionMeta {
        id: SectionId::Integrations,
        label: "Integrations",
        icon: "plug",
        description: "Connect your web browser, Word processor, and other programs.",
        keywords: &["word", "libreoffice", "chrome", "edge", "browser", "connector", "importers"],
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
        description: "Zinc version, release channel, automatic checks, and manual update checks.",
        keywords: &["updates", "version", "channel", "stable", "beta", "release", "upgrade", "about"],
    },
    SectionMeta {
        id: SectionId::Advanced,
        label: "Diagnostics & Maintenance",
        icon: "wrench",
        description: "Diagnostic reports, library data folder, first-run setup, and library health checks.",
        keywords: &[
            "advanced", "maintenance", "diagnostic", "report", "data directory", "folder",
            "first run", "setup", "verify", "library", "health", "integrity", "system",
        ],
    },
    SectionMeta {
        id: SectionId::Experimental,
        label: "Experimental",
        icon: "flask-conical",
        description: "Early previews of new features, plus developer diagnostics and a built-in capabilities overview.",
        keywords: &["developer", "experimental", "diagnostics", "capabilities", "preview", "notes", "editor"],
    },
    SectionMeta {
        id: SectionId::About,
        label: "About",
        icon: "info",
        description: "Version, licence, bundled components, and open-source libraries.",
        keywords: &["about", "licence", "license", "libraries", "credits", "open source", "version"],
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
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.institution",
        section: SectionId::FullText,
        group: Some("Institutional Access"),
        label: "Institution & Library SSO",
        description: Some("Pick your university or library to enable OpenAthens, Shibboleth, or EZproxy access, then sign in with your library account."),
        keywords: &[
            "institution", "university", "library", "sso", "sign in",
            "openathens", "shibboleth", "saml", "ezproxy", "proxy",
        ],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.openathens_domain",
        section: SectionId::FullText,
        group: Some("Institutional Access"),
        label: "OpenAthens domain",
        description: Some("Your institution's OpenAthens domain (for example, university.edu). Used to route article pages through OpenAthens."),
        keywords: &["openathens", "domain", "sso", "library"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.shibboleth_entity_id",
        section: SectionId::FullText,
        group: Some("Institutional Access"),
        label: "Shibboleth / SAML entity ID",
        description: Some("Your institution's Shibboleth Identity Provider URL for federated library sign-in."),
        keywords: &["shibboleth", "saml", "idp", "entityid", "sso", "federation"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.proxy_prefix",
        section: SectionId::FullText,
        group: Some("Institutional Access"),
        label: "Library proxy (EZproxy) address",
        description: Some("EZproxy login URL (for example, https://login.ezproxy.example.edu/login?url=) or Zotero proxy pattern (%h.ezproxy.example.edu/%p)."),
        keywords: &["ezproxy", "proxy", "prefix", "library proxy"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.sources",
        section: SectionId::FullText,
        group: Some("Open-Access Sources"),
        label: "Sources",
        description: Some("Enabled sources are tried from top to bottom."),
        keywords: &["OpenAlex", "Europe PMC", "bioRxiv", "medRxiv", "PubMed Central", "arXiv", "Unpaywall", "Semantic Scholar", "CORE", "item page", "order"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.email",
        section: SectionId::FullText,
        group: Some("Open-Access Sources"),
        label: "Unpaywall email",
        description: Some("Sent with Unpaywall lookups. Leave blank to skip Unpaywall."),
        keywords: &["Unpaywall", "email"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.semantic_scholar_key",
        section: SectionId::FullText,
        group: Some("Open-Access Sources"),
        label: "Semantic Scholar API key",
        description: Some("Optional. A key can help avoid rate limits."),
        keywords: &["Semantic Scholar", "API key"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "fulltext.core_key",
        section: SectionId::FullText,
        group: Some("Open-Access Sources"),
        label: "CORE API key",
        description: Some("Used to search CORE when its public access is limited."),
        keywords: &["CORE", "API key"],
    },
    // ---- Appearance
    SettingMeta {
        id: "appearance.language",
        section: SectionId::Appearance,
        group: None,
        label: "Language",
        description: Some("Language for menus, buttons, and settings. Library data is not translated."),
        keywords: &[
            "language", "locale", "translation", "i18n", "chinese", "arabic", "rtl", "english",
            "中文", "العربية",
        ],
    },
    SettingMeta {
        id: "appearance.mode",
        section: SectionId::Appearance,
        group: None,
        label: "Theme",
        description: Some("Light, dark, or follow system."),
        keywords: &["dark mode", "light mode", "system", "night", "day", "colour scheme"],
    },
    SettingMeta {
        id: "appearance.palette",
        section: SectionId::Appearance,
        group: None,
        label: "Surface palette",
        description: Some("Background and surface tone for panels, lists, and cards."),
        keywords: &[
            "palette",
            "theme",
            "paper",
            "slate",
            "sepia",
            "rose pine",
            "oled",
            "black",
            "background",
            "canvas",
        ],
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
        description: Some("The font for menus, lists and panels."),
        keywords: &["typeface", "inter", "manrope", "ibm plex", "source sans", "system font"],
    },
    SettingMeta {
        id: "appearance.title_font",
        section: SectionId::Appearance,
        group: None,
        label: "Heading font",
        description: Some("The font for item titles, card headings, and panel titles."),
        keywords: &[
            "heading",
            "title font",
            "typeface",
            "manrope",
            "match ui",
            "source serif",
            "serif",
            "inter",
            "ibm plex",
            "card title",
        ],
    },
    SettingMeta {
        id: "appearance.size",
        section: SectionId::Appearance,
        group: None,
        label: "Text size",
        description: Some("Base size of interface text. The default is 13 px."),
        keywords: &[
            "font size", "zoom", "larger", "smaller", "scale", "12px", "13px", "14px", "15px",
            "16px", "18px", "20px",
        ],
    },
    SettingMeta {
        id: "appearance.card_surface",
        section: SectionId::Appearance,
        group: None,
        label: "Card surface",
        description: Some("Resting fill and border treatment for library item cards."),
        keywords: &[
            "cards",
            "surface",
            "quiet",
            "outlined",
            "elevated",
            "border",
            "elevation",
        ],
    },
    SettingMeta {
        id: "appearance.section_header",
        section: SectionId::Appearance,
        group: None,
        label: "Group & section headers",
        description: Some(
            "Background and border tint for library group bands and item-pane section headers.",
        ),
        keywords: &[
            "group header",
            "section header",
            "accordion",
            "neutral",
            "tinted",
            "band",
        ],
    },
    SettingMeta {
        id: "appearance.item_header",
        section: SectionId::Appearance,
        group: None,
        label: "Item pane header",
        description: Some("Background treatment for the title banner at the top of the item pane."),
        keywords: &["item pane", "header", "tint", "banner"],
    },
    SettingMeta {
        id: "appearance.journal_color",
        section: SectionId::Appearance,
        group: None,
        label: "Journal highlight",
        description: Some(
            "Colour used for journal and publication names in cards and item details.",
        ),
        keywords: &["journal", "venue", "teal", "green", "colour", "color"],
    },
    SettingMeta {
        id: "appearance.contrast",
        section: SectionId::Appearance,
        group: None,
        label: "Contrast",
        description: Some("Strengthen borders and text contrast for clearer visual separation."),
        keywords: &["contrast", "accessibility", "high contrast", "borders"],
    },
    SettingMeta {
        id: "appearance.corners",
        section: SectionId::Appearance,
        group: None,
        label: "Corner style",
        description: Some("Roundness of cards, buttons, pills, and panels."),
        keywords: &["corners", "radius", "rounded", "sharp", "square"],
    },
    SettingMeta {
        id: "appearance.custom_theme",
        section: SectionId::Appearance,
        group: None,
        label: "Custom theme JSON",
        description: Some("Copy, paste, import, or export a JSON theme override."),
        keywords: &[
            "json", "theme", "import", "export", "custom", "palette", "override",
        ],
    },
    SettingMeta {
        id: "appearance.elastic_scrolling",
        section: SectionId::Appearance,
        group: None,
        label: "Elastic scrolling",
        description: Some("Lists and panels stretch a little when you scroll past the top or bottom, then spring back. Turn off for plain scrolling."),
        keywords: &["rubber band", "bounce", "overscroll", "spring", "animation", "reduce motion", "motion"],
    },
    SettingMeta {
        id: "appearance.pointer_glow",
        section: SectionId::Appearance,
        group: None,
        label: "Pointer glow",
        description: Some("A soft glow follows the pointer over items, sidebar rows and menus. Uses more battery while you move the mouse."),
        keywords: &["glow", "spotlight", "hover", "mouse", "animation", "battery", "performance", "motion"],
    },
    #[cfg(target_os = "linux")]
    SettingMeta {
        id: "appearance.touchpad_scroll_scale",
        section: SectionId::Appearance,
        group: None,
        label: "Touchpad scrolling speed",
        description: Some("How far pages and lists move when you scroll with a touchpad. 4 is the same as Firefox. Works on Wayland only."),
        keywords: &["scroll", "speed", "touchpad", "trackpad", "factor", "faster", "slower", "wayland"],
    },
    SettingMeta {
        id: "appearance.reset",
        section: SectionId::Appearance,
        group: None,
        label: "Reset appearance",
        description: Some(
            "Back to Light theme, Quiet Paper palette, Inter, Manrope headings, Quiet cards, Neutral headers, Standard contrast, Rounded corners, 13 px.",
        ),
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
        id: "general.custom_titlebar",
        section: SectionId::General,
        group: Some("Window"),
        label: "Themed window title bar",
        description: Some("Merge the window title bar and window controls into Zinc's top bar so they match your active theme."),
        keywords: &[
            "title bar",
            "titlebar",
            "window frame",
            "chrome",
            "decorations",
            "minimize",
            "maximize",
            "close",
            "traffic lights",
            "snap",
        ],
    },
    // The browser version starts with the library: it keeps no tabs.
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.reopen_tabs",
        section: SectionId::General,
        group: Some("Window"),
        label: "Reopen windows and tabs at the start",
        description: Some("Open the windows, papers, notes and library tabs that were open when you last used Zinc."),
        keywords: &["windows", "tabs", "restore", "session", "start", "startup", "last", "previous", "reopen"],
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
        id: "general.ask_before_trash",
        section: SectionId::General,
        group: Some("Item list"),
        label: "Ask before moving to the Trash",
        description: Some("Zinc asks before it moves an item, attachment or note to the Trash. When this is off, it asks only for several items at once. Shift+Delete never asks."),
        keywords: &["trash", "delete", "remove", "confirm", "question", "ask", "bin"],
    },
    SettingMeta {
        id: "general.item_menu",
        section: SectionId::General,
        group: Some("Item menu"),
        label: "Item menu",
        description: Some("Choose which actions the right-click menu of an item shows, and in what order. The rest are in \"More\" at the end of the menu."),
        keywords: &["item menu", "right-click", "context menu", "more", "customise", "customize", "actions", "reorder", "restore default"],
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
        id: "general.locate_engines",
        section: SectionId::General,
        group: Some("Locate"),
        label: "Locate engines",
        description: Some("The search engines in an item's Locate menu, in this order. Zotero's own list is only read, never changed."),
        keywords: &["locate", "engines", "search engine", "opensearch", "google scholar", "worldcat", "lookup", "import", "zotero", "restore defaults"],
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
    SettingMeta {
        id: "general.graphics_mode",
        section: SectionId::General,
        group: Some("Graphics & Acceleration"),
        label: "Graphics acceleration",
        description: Some("Use the graphics card for PDF pages, search by meaning and reading scanned pages. Choose CPU only if your graphics driver is slow or unstable. The window itself always uses the graphics card."),
        keywords: &["graphics", "gpu", "hardware", "acceleration", "cpu", "older", "slow", "crash", "driver"],
    },
    SettingMeta {
        id: "general.graphics_pdf_gpu",
        section: SectionId::General,
        group: Some("Graphics & Acceleration"),
        label: "PDF page rendering",
        description: Some("Draw PDF pages on the graphics card. Zinc uses the processor for pages the graphics card cannot draw."),
        keywords: &["graphics", "pdf", "reader", "gpu", "hardware", "acceleration", "vello", "cpu", "render"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.graphics_embeddings_gpu",
        section: SectionId::General,
        group: Some("Graphics & Acceleration"),
        label: "Search by meaning (semantic search)",
        description: Some("Run search by meaning on the graphics card. Applies to the next search or index update."),
        keywords: &["graphics", "local ai search", "embeddings", "bekko", "gpu", "cpu"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.graphics_onnx_gpu",
        section: SectionId::General,
        group: Some("Graphics & Acceleration"),
        label: "Scanned PDF text recognition (OCR)",
        description: Some("Read scanned pages on the graphics card when Zinc uses its downloaded models. Windows and macOS use their own text recognition instead."),
        keywords: &["graphics", "ocr", "scan", "scanned", "gpu", "cpu", "text recognition"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.proxies_enabled",
        section: SectionId::General,
        group: Some("Proxies"),
        label: "Use library proxies",
        description: Some("Open paywalled articles and PDFs through your library's sign-in page."),
        keywords: &["proxy", "proxies", "ezproxy", "library", "sign in", "paywall", "institution", "pdf"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.proxies_auto_detect",
        section: SectionId::General,
        group: Some("Proxies"),
        label: "Detect proxies automatically from the browser connector",
        description: Some("Learn your library's proxy address when you save an item through it."),
        keywords: &["proxy", "proxies", "detect", "automatic", "browser connector", "ezproxy"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "general.proxies_list",
        section: SectionId::General,
        group: Some("Proxies"),
        label: "Proxy addresses",
        description: Some("Each address says how your library rewrites a site's web address."),
        keywords: &["proxy", "proxies", "scheme", "ezproxy", "add", "remove", "hosts", "%h", "%p"],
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
        label: "Display automatic tags",
        description: Some("Include automatically imported tags alongside manual tags in the sidebar."),
        keywords: &["automatic", "tags", "keywords", "filter"],
    },
    SettingMeta {
        id: "sidebars.order",
        section: SectionId::Sidebars,
        group: Some("Left sidebar"),
        label: "Order of the sections",
        description: Some("You can also drag a section's heading in the sidebar. Tags stays at the bottom."),
        keywords: &["order", "move", "reorder", "drag", "group libraries", "saved searches", "sidebar"],
    },
    SettingMeta {
        id: "sidebars.reset",
        section: SectionId::Sidebars,
        group: Some("Reset"),
        label: "Reset sidebars",
        description: Some("Show every sidebar section again, in the default order, and restore default panel widths."),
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
        id: "layout.card_tile_mode",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Right-side preview",
        description: Some("Show a PDF preview or website icon on the right of each card."),
        keywords: &["preview", "tile", "pdf", "website", "cards"],
    },
    SettingMeta {
        id: "layout.card_fetch_site_icons",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Fetch website favicons",
        description: Some("Fetching icons sends requests to websites in your library."),
        keywords: &["favicon", "website", "icons", "privacy", "cards"],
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
        id: "layout.list_checkboxes",
        section: SectionId::Layout,
        group: Some("Item cards"),
        label: "Show selection checkboxes",
        description: Some("Display checkboxes and a Select All toggle on the item list for quick multi-selection."),
        keywords: &["checkbox", "checkboxes", "select all", "multi-select", "cards", "table"],
    },
    SettingMeta {
        id: "layout.itempane_header",
        section: SectionId::Layout,
        group: Some("Item pane"),
        label: "Default top pane view",
        description: Some("Show the preview full width below the title by default, or docked beside the title in compact view."),
        keywords: &["item pane", "top pane", "header", "expanded", "compact", "preview", "default", "pdf"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "layout.prepare_previews",
        section: SectionId::Layout,
        group: Some("Item pane"),
        label: "Prepare nearby previews",
        description: Some("Draw the previews of the papers above and below the selected one in advance, so that they appear at once. Uses a little more battery."),
        keywords: &["preview", "pdf", "fast", "speed", "cache", "battery", "power", "plugged in", "item pane"],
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
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "reader.open_with",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Open PDFs with",
        description: Some("The app that Open PDF and a double-click use. The right-click menu always offers the other ones."),
        keywords: &["app", "application", "default", "system", "external", "viewer", "acrobat", "preview", "sumatra", "okular"],
    },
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
        id: "reader.gpu_rendering",
        section: SectionId::Reader,
        group: Some("PDF viewer"),
        label: "Hardware-accelerated PDF rendering",
        description: Some("Render PDF vector paths and text on the graphics card, automatically switching to CPU rendering for complex transparency masks or unsupported hardware."),
        keywords: &["gpu", "hardware", "acceleration", "vello", "cpu", "fallback", "performance", "render"],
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
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "reader.text_recognition",
        section: SectionId::Reader,
        group: Some("Scanned pages"),
        label: "Text recognition download",
        description: Some("Reads the text of scanned PDF pages. Windows and macOS do this themselves; the download is for computers that cannot, such as Linux. It reads Latin-script languages, Greek, Chinese and Japanese."),
        keywords: &["ocr", "scan", "scanned", "recognise", "recognize", "text recognition", "model", "linux"],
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
        description: Some("Reset the app for PDFs, zoom, page appearance, scroll mode, spreads, and reading view."),
        keywords: &["reset", "restore", "default", "reader"],
    },
    // ---- Read Aloud
    SettingMeta {
        id: "read_aloud.voice",
        section: SectionId::ReadAloud,
        group: Some("Voice"),
        label: "Voice",
        description: Some("The voice that reads to you. Choose who provides it (this computer, or an online or server voice you set up below), then the language, then the voice."),
        keywords: &["voice", "speaker", "system voice", "language", "accent"],
    },
    SettingMeta {
        id: "read_aloud.speed",
        section: SectionId::ReadAloud,
        group: Some("Voice"),
        label: "Speed",
        description: Some("How fast the voice reads. You can also change it while listening."),
        keywords: &["speed", "rate", "faster", "slower"],
    },
    SettingMeta {
        id: "read_aloud.math",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Displayed equations",
        description: Some("Equations set on a line of their own. \u{201c}Read it\u{201d} says each symbol: E = mc\u{b2} is read as \u{201c}E equals m c squared\u{201d}."),
        keywords: &["math", "mathematics", "equation", "formula", "symbols", "latex"],
    },
    SettingMeta {
        id: "read_aloud.chemistry",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Spell chemical formulas",
        description: Some("Read H\u{2082}O as \u{201c}H 2 O\u{201d} and SO\u{2084}\u{b2}\u{207b} as \u{201c}S O 4 2 minus\u{201d}."),
        keywords: &["chemistry", "chemical", "formula", "element", "ion", "molecule"],
    },
    SettingMeta {
        id: "read_aloud.citations",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Skip citation markers",
        description: Some("Leave out [12], (Smith et al., 2020) and superscript reference numbers."),
        keywords: &["citations", "references", "brackets", "numbers"],
    },
    SettingMeta {
        id: "read_aloud.references",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Stop at the reference list",
        description: Some("Do not read the references at the end of a paper."),
        keywords: &["references", "bibliography", "end"],
    },
    SettingMeta {
        id: "read_aloud.links",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Say links as \u{201c}link\u{201d}",
        description: Some("Instead of reading web and DOI addresses character by character."),
        keywords: &["links", "url", "doi", "web address"],
    },
    SettingMeta {
        id: "read_aloud.replacements",
        section: SectionId::ReadAloud,
        group: Some("What is read"),
        label: "Pronunciations",
        description: Some("Have the voice say a word or phrase differently, such as \u{201c}et al.\u{201d} as \u{201c}and colleagues\u{201d}, or an abbreviation in full."),
        keywords: &["pronunciation", "replace", "abbreviation", "acronym", "say as", "dictionary"],
    },
    SettingMeta {
        id: "read_aloud.highlight_sentence",
        section: SectionId::ReadAloud,
        group: Some("While reading"),
        label: "Highlight the sentence",
        description: Some("Shade the sentence being read."),
        keywords: &["highlight", "sentence", "follow along"],
    },
    SettingMeta {
        id: "read_aloud.highlight_word",
        section: SectionId::ReadAloud,
        group: Some("While reading"),
        label: "Underline the word",
        description: Some("Mark each word as it is read. This computer's voices and Speechify say when each word starts; with other voices Zinc can only guess, so it marks the line being read instead."),
        keywords: &["highlight", "word", "karaoke", "follow along"],
    },
    SettingMeta {
        id: "read_aloud.follow",
        section: SectionId::ReadAloud,
        group: Some("While reading"),
        label: "Autoscroll",
        description: Some("Scroll the pages so the line being read stays in view. You can also switch this on the Read Aloud bar."),
        keywords: &["scroll", "follow", "auto scroll", "autoscroll", "keep in view"],
    },
    SettingMeta {
        id: "read_aloud.provider.openai",
        section: SectionId::ReadAloud,
        group: Some("Online and server voices"),
        label: "OpenAI",
        description: Some("OpenAI's voices. Needs an API key from platform.openai.com. The text you listen to is sent to OpenAI."),
        keywords: &["openai", "gpt", "tts-1", "api key", "online"],
    },
    SettingMeta {
        id: "read_aloud.provider.azure",
        section: SectionId::ReadAloud,
        group: Some("Online and server voices"),
        label: "Azure Speech",
        description: Some("Microsoft's neural voices in many languages. Needs the key and region of an Azure Speech resource. The text you listen to is sent to Microsoft."),
        keywords: &["azure", "microsoft", "neural", "api key", "region", "online"],
    },
    SettingMeta {
        id: "read_aloud.provider.speechify",
        section: SectionId::ReadAloud,
        group: Some("Online and server voices"),
        label: "Speechify",
        description: Some("Speechify's voices, which say exactly when each word starts. Needs an API key from Speechify. The text you listen to is sent to Speechify."),
        keywords: &["speechify", "api key", "online"],
    },
    SettingMeta {
        id: "read_aloud.provider.kokoro",
        section: SectionId::ReadAloud,
        group: Some("Online and server voices"),
        label: "Kokoro",
        description: Some("A free voice model that runs on your own computer with Kokoro-FastAPI, so the text stays with you. Start the server, then switch this on."),
        keywords: &["kokoro", "local", "offline", "free", "model", "fastapi"],
    },
    SettingMeta {
        id: "read_aloud.provider.compatible",
        section: SectionId::ReadAloud,
        group: Some("Online and server voices"),
        label: "OpenAI-compatible server",
        description: Some("Any server that offers OpenAI's speech API: a local model (LM Studio, Chatterbox, Orpheus, Piper behind a bridge and others) or a proxy. Add a key only if the server asks for one."),
        keywords: &["local", "model", "server", "self-hosted", "lm studio", "chatterbox", "orpheus", "piper", "compatible"],
    },
    // ---- Cite
    SettingMeta {
        id: "cite.engine",
        section: SectionId::Cite,
        group: Some("Citation formatting"),
        label: "Formatting mode",
        description: Some("How Zinc writes out your citations and reference lists. All three follow the same citation styles."),
        keywords: &[
            "recommended",
            "zotero",
            "quick",
            "preview",
            "standard",
            "fast",
            "citation",
            "formatting",
            "csl",
            "mode",
            "citeproc-rs",
            "citeproc-js",
            "download",
            "install",
            "remove",
            "formatter",
        ],
    },
    SettingMeta {
        id: "cite.paper_urls",
        section: SectionId::Cite,
        group: Some("Citation formatting"),
        label: "Include URLs of paper articles in references",
        description: Some("Off by default, as in Zotero: articles with page numbers leave out their web address. Turn on to print it."),
        keywords: &["url", "link", "web address", "available from", "journal", "article", "pages", "paper", "references", "bibliography"],
    },
    SettingMeta {
        id: "cite.style",
        section: SectionId::Cite,
        group: Some("Citation Style"),
        label: "Citation style",
        description: Some("Choose from installed styles or search over 10,000 styles online from the Zotero Style Repository. The live preview beside the list shows how citations and reference entries look; click an online style to preview it before you install it."),
        keywords: &[
            "apa", "vancouver", "chicago", "ieee", "harvard", "nature", "science", "lancet",
            "bmj", "nejm", "jama", "cell", "plos", "mla", "springer", "elsevier", "acs", "aip",
            "ams", "oscola", "bluebook", "mhra", "turabian", "pnas", "frontiers", "mdpi",
            "asa", "apsa", "aaa", "din", "abnt", "gb/t 7714", "ama", "csl", "style", "zotero",
            "online", "repository", "preview", "live preview", "bibliography", "in-text",
            "format", "sample",
        ],
    },
    SettingMeta {
        id: "cite.install",
        section: SectionId::Cite,
        group: Some("Citation Style"),
        label: "Install style from file…",
        description: Some("Import a local .csl citation style file into your personal styles folder."),
        keywords: &["install", "custom", "local", "csl", "import", "style", "browse"],
    },
    SettingMeta {
        id: "cite.universal.hotkey_enabled",
        section: SectionId::Cite,
        group: Some("Citation Manager"),
        label: "Global Citation Manager shortcut",
        description: Some("Open Zinc Citation Manager's floating search box from any writing app (Word, LibreOffice, Google Docs, Word for the Web, Overleaf, Notion, or Notepad) without lifting the main library window."),
        keywords: &[
            "universal", "anywhere", "smartcite", "floating", "picker", "hotkey", "shortcut",
            "global", "clipboard", "quick cite", "citation manager", "google docs", "overleaf",
            "notion", "obsidian",
        ],
    },
    SettingMeta {
        id: "cite.universal.hotkey",
        section: SectionId::Cite,
        group: Some("Citation Manager"),
        label: "Shortcut key",
        description: Some("Keyboard shortcut that summons Zinc Citation Manager globally (default Ctrl+Alt+K on Windows/Linux, Cmd+Shift+Y on macOS)."),
        keywords: &[
            "hotkey", "shortcut", "keybinding", "ctrl+shift+c", "cmd+shift+c", "universal",
            "global", "picker", "anywhere", "citation manager",
        ],
    },
    SettingMeta {
        id: "cite.edge_sidebar",
        section: SectionId::Cite,
        group: Some("Citation Manager"),
        label: "Right-edge Citation Manager tab",
        description: Some(
            "Keep a slim always-on tab docked to the right edge of your screen to slide out the Zinc Citation Manager sidebar over any app. The sidebar closes when you click elsewhere, unless you pin it.",
        ),
        keywords: &[
            "edge", "sidebar", "tab", "dock", "pin", "floating", "citation", "citation manager",
            "bar", "samsung", "download",
        ],
    },
    SettingMeta {
        id: "cite.universal.default_format",
        section: SectionId::Cite,
        group: Some("Citation Manager"),
        label: "Default output format",
        description: Some("Format copied when pressing Enter in Zinc Citation Manager, when Zinc cannot tell which app you are citing in or does not know it. Alt+1–6 (Option+1–6 on Mac) or Tab switches formats on the fly."),
        keywords: &[
            "formatted", "bibliography", "latex", "pandoc", "markdown", "scannable", "rtf",
            "html", "rich text", "clipboard", "universal", "citation manager", "output", "format",
        ],
    },
    SettingMeta {
        id: "cite.universal.latex_command",
        section: SectionId::Cite,
        group: Some("Citation Manager"),
        label: "LaTeX cite command",
        description: Some("Command used when copying LaTeX citations (e.g. \\cite, \\parencite, \\textcite, or \\autocite)."),
        keywords: &[
            "latex", "biblatex", "overleaf", "cite", "parencite", "textcite", "autocite",
            "command", "tex", "universal", "citation manager",
        ],
    },
    // ---- Sync
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "sync.local.enable",
        section: SectionId::Sync,
        group: Some("Zotero on this computer"),
        label: "Sync with Zotero on this computer",
        description: Some("Keep this library in step with the Zotero app installed here. Changes made in Zotero appear in Zinc, even while Zotero is open."),
        keywords: &["zotero", "local", "desktop", "app", "this computer", "sync", "live", "read", "zotero.sqlite"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "sync.local.folder",
        section: SectionId::Sync,
        group: Some("Zotero on this computer"),
        label: "Zotero data folder",
        description: Some("The folder with Zotero's library (zotero.sqlite) and its storage folder. Find Zotero looks in Zotero's own settings and the usual places."),
        keywords: &["folder", "directory", "path", "location", "zotero.sqlite", "storage", "find zotero", "browse", "validate", "detect", "automatic"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "sync.local.write",
        section: SectionId::Sync,
        group: Some("Zotero on this computer"),
        label: "Write changes into Zotero",
        description: Some("Off: Zotero's changes are still read in. On: edits made here are written into Zotero's database, only while Zotero is closed, after a backup."),
        keywords: &["push", "write back", "zotero.sqlite", "database", "backup", "opt in", "enable", "closed"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "sync.local.status",
        section: SectionId::Sync,
        group: Some("Zotero on this computer"),
        label: "Zotero library status",
        description: Some("When Zotero was last read, how many changes wait to be written, and conflicts where both sides changed the same item."),
        keywords: &["status", "sync now", "refresh", "pending", "conflicts", "last sync", "dismiss", "error", "zotero"],
    },
    SettingMeta {
        id: "sync.account",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Zotero account",
        description: Some("Sign in with your Zotero account to synchronize libraries, collections, and notes."),
        keywords: &["zotero", "account", "sign in", "login", "sync"],
    },
    SettingMeta {
        id: "sync.account.files",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Attachment files",
        description: Some("Choose whether the PDF attachments of synced items follow your library. Download only keeps uploads off this computer."),
        keywords: &["files", "attachments", "pdf", "download", "upload", "storage", "sync", "zotero"],
    },
    SettingMeta {
        id: "sync.account.push",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Send changes to zotero.org",
        description: Some("Off keeps this library read-only: changes made here stay on this computer and are never sent."),
        keywords: &["push", "send", "upload", "read only", "write", "changes", "zotero"],
    },
    SettingMeta {
        id: "sync.account.auto",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Sync automatically",
        description: Some("Sync when Zinc starts, when you come back to it, shortly after a change here or on zotero.org, and every few minutes. You start the first sync of a library yourself, with Sync now."),
        keywords: &["automatic", "background", "interval", "start", "sync", "zotero"],
    },
    SettingMeta {
        id: "sync.account.fulltext",
        section: SectionId::Sync,
        group: Some("Zotero Account"),
        label: "Sync full text",
        description: Some("Index the words inside PDFs and sync that index, so search finds them on every computer."),
        keywords: &["full text", "fulltext", "index", "pdf", "search", "sync", "zotero"],
    },
    SettingMeta {
        id: "sync.status",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Library sync status & conflicts",
        description: Some("Synchronise with Zotero now or inspect pending changes and conflict history."),
        keywords: &["sync", "sync now", "status", "conflicts", "zotero", "refresh"],
    },
    SettingMeta {
        id: "sync.conflict_policy",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Sync conflict handling",
        description: Some("Choose how Zinc resolves an item modified both on this computer and online since your last sync."),
        keywords: &["conflict", "policy", "ask", "local", "remote", "both", "merge", "resolution"],
    },
    SettingMeta {
        id: "sync.webdav",
        section: SectionId::Sync,
        group: Some("File Storage"),
        label: "Where attachment files are kept",
        description: Some("The files of My Library can be kept on your own WebDAV server, such as Nextcloud, in the same way as in Zotero. Everything else still syncs with zotero.org, and so do the files of group libraries."),
        keywords: &["webdav", "nextcloud", "owncloud", "storage", "attachments", "pdf", "cloud", "sync", "test"],
    },
    SettingMeta {
        id: "sync.engine",
        section: SectionId::Sync,
        group: Some("Synchronisation"),
        label: "Sync mode",
        description: Some("Automatic incremental sync updates only the items that changed."),
        keywords: &["incremental", "backup", "conflict", "sync"],
    },
    // ---- Files & Storage
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.index_pdf_pages",
        section: SectionId::Files,
        group: Some("Search Index"),
        label: "PDF pages per file",
        description: Some("Press Enter to save. Set to zero to skip PDF text."),
        keywords: &["index", "full text", "search", "pdf", "limit"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.index_characters",
        section: SectionId::Files,
        group: Some("Search Index"),
        label: "Characters per file",
        description: Some("Press Enter to save. Set to zero to skip attachment text."),
        keywords: &["index", "full text", "search", "characters", "limit"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.index_maintenance",
        section: SectionId::Files,
        group: Some("Search Index"),
        label: "Search index maintenance",
        description: Some("Rebuild to apply changed limits to previously indexed files."),
        keywords: &["index", "full text", "search", "rebuild", "missing files"],
    },
    SettingMeta {
        id: "files.database",
        section: SectionId::Files,
        group: Some("Library"),
        label: "Library file",
        description: Some("The local library file storing your references and collections."),
        keywords: &["library", "file", "path", "location", "storage"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.backups",
        section: SectionId::Files,
        group: Some("Library"),
        label: "Library backups",
        description: Some("Zinc backs up your library before its first sync with zotero.org or Zotero, then once a day before it syncs, and before an upgrade. It keeps the last 2 from syncing. PDFs and other files are not in a backup."),
        keywords: &["backup", "restore", "undo", "go back", "sync", "copy", "recover", "library"],
    },
    SettingMeta {
        id: "files.attachments",
        section: SectionId::Files,
        group: Some("Attachments"),
        label: "Attachments folder",
        description: Some("Where imported PDFs, e-books, and web snapshots are stored on your computer."),
        keywords: &["attachments", "storage", "folder", "pdf", "files", "directory"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.linked_folder",
        section: SectionId::Files,
        group: Some("Attachments"),
        label: "Linked files folder",
        description: Some("The folder new linked files go to, and the one Move Files to Folder… offers first."),
        keywords: &["linked", "folder", "zotmoov", "custom", "move", "copy", "storage", "directory"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.patterns",
        section: SectionId::Files,
        group: Some("File Names"),
        label: "File and folder names",
        description: Some("Zinc makes these names from the authors, year, title and other details of a paper."),
        keywords: &["rename", "pattern", "subfolder", "folder", "file name", "author", "year", "title", "zotmoov", "ai notes", "agents", "template", "citation key"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.auto",
        section: SectionId::Files,
        group: Some("File Names"),
        label: "Organize new files automatically",
        description: Some("Rename new attachments, and move them into the linked files folder as they are added."),
        keywords: &["automatic", "auto", "rename", "move", "linked", "zotmoov", "new files"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.base_dir",
        section: SectionId::Files,
        group: Some("Linked Files"),
        label: "Linked attachment base directory",
        description: Some("The folder relative linked paths resolve against; Zotero's own folder by default."),
        keywords: &["base", "directory", "relative", "linked", "zotero", "path"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.watched_enabled",
        section: SectionId::Files,
        group: Some("Watched Folders"),
        label: "Watch folders for new PDFs and EPUBs",
        description: Some("Automatically import newly downloaded PDFs and EPUBs from chosen folders and look up their bibliographic metadata."),
        keywords: &[
            "watched", "watch", "folder", "folders", "auto-import", "auto import",
            "auto-match", "downloads", "mendeley", "readcube", "pdf", "epub", "metadata",
        ],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "files.watched_folders",
        section: SectionId::Files,
        group: Some("Watched Folders"),
        label: "Watched folders",
        description: Some("Choose folders to monitor, where imported items should be filed, and what happens to original files after import."),
        keywords: &[
            "watched", "watch", "folder", "add folder", "scan now", "recursive", "subfolders",
            "imported", "collection", "move", "keep", "trash", "pdf", "epub", "auto-import",
        ],
    },
    // ---- Plugins
    SettingMeta {
        id: "plugins.runtime",
        section: SectionId::Plugins,
        group: Some("Plugin Security"),
        label: "Plugin security",
        description: Some("Plugins run in an isolated sandbox with explicit permissions."),
        keywords: &["plugins", "security", "sandbox", "permissions"],
    },
    SettingMeta {
        id: "plugins.installed",
        section: SectionId::Plugins,
        group: Some("Installed Plugins"),
        label: "Installed plugins",
        description: Some("Install new plugins, turn them on or off, review permissions, or remove them."),
        keywords: &["installed", "plugins", "extensions", "install", "uninstall", "remove", "permissions", "toggle"],
    },
    SettingMeta {
        id: "plugins.web_extractors",
        section: SectionId::Plugins,
        group: Some("Web Extractors & Site Translators"),
        label: "WASM web extractors",
        description: Some("Sandboxed, data-only .znplugin extractors (zinc:plugin/web-extractor) that parse specific websites before built-in extraction."),
        keywords: &[
            "web", "extractor", "extractors", "wasm", "znplugin", "youtube", "site", "capture",
            "metadata", "scraper", "priority", "plugins",
        ],
    },
    SettingMeta {
        id: "plugins.zotero_translators",
        section: SectionId::Plugins,
        group: Some("Web Extractors & Site Translators"),
        label: "Optional Zotero site translators",
        description: Some("Download or update Zotero's community site translators (AGPL-3.0, unbundled) into your local data folder for bespoke websites."),
        keywords: &[
            "zotero", "translators", "sync", "download", "update", "agpl", "site", "extractors",
            "web", "capture", "prefer", "parity", "quickjs",
        ],
    },
    // ---- AI. The ids of rows that were on the Integrations page before stay as they were.
    SettingMeta {
        id: "integrations.ai_chat",
        section: SectionId::Ai,
        group: Some("AI Chat"),
        label: "AI Chat",
        description: Some("Off by default. Lets you chat about your library with an assistant such as Claude Code. It runs with your own permissions and sends the text of the papers and notes it reads to its provider."),
        keywords: &[
            "ai", "chat", "research", "assistant", "claude", "codex", "antigravity",
            "custom", "sidebar", "optional",
        ],
    },
    SettingMeta {
        id: "integrations.mcp",
        section: SectionId::Ai,
        group: Some("Other AI apps"),
        label: "Let other AI apps use your library",
        description: Some("AI apps you connected, such as Claude Code, can search and change your library. They can do this without Zinc asking you."),
        keywords: &[
            "mcp", "model context protocol", "ai tools", "mcp server", "assistant", "agent", "claude",
            "claude desktop", "claude code", "cursor", "chatgpt", "codex", "antigravity", "pi",
            "stdio", "http", "server", "integration",
        ],
    },
    SettingMeta {
        id: "integrations.ai_skill",
        section: SectionId::Ai,
        group: Some("Other AI apps"),
        label: "AI assistant skill",
        description: Some("Teaches Claude Code, Codex, and other assistants how to use the zinc command with your library. Saves a skill file in ~/.claude/skills/zinc and ~/.agents/skills/zinc."),
        keywords: &[
            "skill", "skills", "skill.md", "ai", "assistant", "agent", "claude",
            "claude code", "codex", "cursor", "antigravity", "pi", "zinc command", "cli",
        ],
    },
    SettingMeta {
        id: "ai.plugin_tools",
        section: SectionId::Ai,
        group: Some("Tools from plugins"),
        label: "Tools from plugins",
        description: Some("Some plugins bring tools for assistants. Choose who may use them. A chat or app that is already open may need a new start to see a change."),
        keywords: &[
            "plugin", "plugins", "tools", "mcp", "ai chat", "assistant", "agent", "claude", "offer",
            "allow",
        ],
    },
    SettingMeta {
        id: "integrations.agent_files_section",
        section: SectionId::Ai,
        group: Some("AI notes"),
        label: "Show AI notes in their own section",
        description: Some("The item pane shows the files in which assistants keep their notes under \"AI notes\". When this is off, files such as AGENTS.md and AGENTS-<name>.md are shown together with the other attachments."),
        keywords: &["ai", "agent", "agents", "files", "notes", "assistant", "attachments", "section", "item pane"],
    },
    SettingMeta {
        id: "ai.search_by_meaning",
        section: SectionId::Ai,
        group: Some("Search by meaning (semantic search)"),
        label: "Search by meaning (semantic search)",
        description: Some("Find papers by what they are about as well as by the words in them, and see similar papers in the item pane."),
        keywords: &[
            "local ai search", "semantic & hybrid search", "embeddings", "bekko", "vector", "6012",
            "similar", "model", "download", "index", "rebuild", "pdf", "chunks",
        ],
    },
    // ---- Integrations
    SettingMeta {
        id: "integrations.services",
        section: SectionId::Integrations,
        group: Some("Connected Features"),
        label: "Integration status",
        description: Some("Live status of your browser connector, citation formatter, site importers, and AI assistant integration."),
        keywords: &["services", "importers", "connector", "ai", "mcp", "citations", "plugins"],
    },
    SettingMeta {
        id: "integrations.zotero_port",
        section: SectionId::Integrations,
        group: Some("Zotero Compatibility"),
        label: "Zotero port & background service",
        description: Some("Let existing Zotero 10 plugins, LibreOffice, WordCraft, Obsidian, and browser connectors talk directly to Zinc — even when Zinc is closed."),
        keywords: &[
            "zotero", "port", "23119", "23116", "local api", "plugins",
            "libreoffice", "wordcraft", "obsidian", "background", "daemon",
            "tray", "login", "autostart", "closed", "citation engine", "on demand",
            "programs", "permission", "allow", "api key",
        ],
    },
    SettingMeta {
        id: "integrations.connectors",
        section: SectionId::Integrations,
        group: Some("Browser & Word Integrations"),
        label: "Browser & Word Integrations",
        description: Some("Manage Zinc's own Word add-in and Zinc Browser Connector separately from the official Zotero Connector."),
        keywords: &[
            "word", "microsoft word", "browser", "connector", "chrome", "edge", "firefox",
            "extensions", "add-in", "install", "reinstall", "uninstall", "startup",
            "notification", "notify", "remind", "never ask", "url", "zinc", "zotero",
        ],
    },
    SettingMeta {
        id: "integrations.browser",
        section: SectionId::Integrations,
        group: Some("Web Browser"),
        label: "Local Browser Connector Port",
        description: Some("Local HTTP endpoint (127.0.0.1:23119) shared by the official Zotero Connector and Zinc's browser extension."),
        keywords: &["browser", "connector", "chrome", "edge", "firefox", "extension", "save", "zotero", "23119"],
    },
    SettingMeta {
        id: "integrations.word",
        section: SectionId::Integrations,
        group: Some("Word Processors"),
        label: "Word Processor Add-in",
        description: Some("Cite-while-you-write integrations inserting Zotero-compatible citations into Microsoft Word, LibreOffice, and WordCraft."),
        keywords: &["word", "microsoft word", "libreoffice", "wordcraft", "plugin", "add-in", "cite", "23116"],
    },
    SettingMeta {
        id: "integrations.terminal_command",
        section: SectionId::Integrations,
        group: Some("Command line"),
        label: "Command line",
        description: Some("The same tools as a zinc command, for you and for AI assistants that run commands. Works with Zinc open or closed."),
        keywords: &["terminal", "cli", "zinc command", "path", "script", "shell", "powershell"],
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
        description: Some("The version of Zinc installed on this computer."),
        keywords: &["version", "update", "zinc", "about"],
    },
    SettingMeta {
        id: "updates.channel",
        section: SectionId::Updates,
        group: Some("Release"),
        label: "Update channel",
        description: Some("Stable receives verified releases; Beta receives early previews of new features."),
        keywords: &["channel", "stable", "beta", "release", "track"],
    },
    SettingMeta {
        id: "updates.auto_check",
        section: SectionId::Updates,
        group: Some("Checks"),
        label: "Automatic update check",
        description: Some("Check automatically for Zinc updates on startup and once daily."),
        keywords: &["automatic", "auto", "check", "daily", "startup", "updates"],
    },
    SettingMeta {
        id: "updates.auto_download",
        section: SectionId::Updates,
        group: Some("Checks"),
        label: "Automatic downloads",
        description: Some("Download an update as soon as a check finds one. It still installs only when you restart Zinc."),
        keywords: &["automatic", "auto", "download", "update", "upgrade", "restart"],
    },
    SettingMeta {
        id: "updates.check",
        section: SectionId::Updates,
        group: Some("Checks"),
        label: "Check for updates",
        description: Some("Updates are verified before installation."),
        keywords: &["check", "update", "upgrade", "latest", "release"],
    },
    // ---- Diagnostics & Maintenance
    SettingMeta {
        id: "advanced.diagnostics",
        section: SectionId::Advanced,
        group: Some("Diagnostics & Setup"),
        label: "Diagnostic report",
        description: Some("Create a summary of library health, citation tools, and connected features for troubleshooting."),
        keywords: &["diagnostic", "report", "health", "troubleshoot", "logs", "debug"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "advanced.save_log_zip",
        section: SectionId::Advanced,
        group: Some("Diagnostics & Setup"),
        label: "Save log as zip",
        description: Some("Save a report of recent errors and the daily log files in one zip file to attach to a bug report. Passwords, keys and your user folder are removed."),
        keywords: &["log", "logs", "zip", "report", "bug", "error", "save", "export", "support"],
    },
    SettingMeta {
        id: "advanced.first_run",
        section: SectionId::Advanced,
        group: Some("Diagnostics & Setup"),
        label: "First-run library setup",
        description: Some("Open the setup wizard to link an existing Zotero library or start a new library folder."),
        keywords: &["first run", "setup", "wizard", "onboarding", "zotero", "migrate"],
    },
    SettingMeta {
        id: "advanced.data_dir",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Library data folder",
        description: Some("Open the local folder storing your library, attachments, preferences, and custom citation styles."),
        keywords: &[
            "data directory", "folder", "explorer", "finder", "files", "appdata", "open",
            "storage", "path",
        ],
    },
    SettingMeta {
        id: "advanced.verify_db",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Verify library",
        description: Some("Check library file integrity and refresh item, collection, and tag counts."),
        keywords: &["verify", "library", "integrity", "check", "maintenance", "repair"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "advanced.relink_files",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Relink moved files",
        description: Some("Look in a folder for PDF and EPUB files that moved, and reconnect the attachments that lost theirs. Names that match more than one file are skipped."),
        keywords: &["relink", "missing", "moved", "files", "attachments", "broken", "links", "find", "repair"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "advanced.import_tag_colors",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Import tag colours from Zotero",
        description: Some("Copy the coloured tags from your Zotero library. Colours you already set here are kept."),
        keywords: &["import", "tag", "tags", "colors", "colours", "zotero", "coloured"],
    },
    #[cfg(not(target_arch = "wasm32"))]
    SettingMeta {
        id: "advanced.import_saved_searches",
        section: SectionId::Advanced,
        group: Some("Data & Maintenance"),
        label: "Import saved searches from Zotero",
        description: Some("Copy the saved searches from your Zotero library. A search with a name you already use here is skipped."),
        keywords: &["import", "saved", "searches", "search", "zotero", "smart"],
    },
    // ---- Notes
    SettingMeta {
        id: "general.native_note_editor",
        section: SectionId::General,
        group: Some("Notes"),
        label: "Edit notes natively",
        description: Some("Choose the rich editor with formatting tools or the Markdown text editor. Notes stay compatible with Zotero."),
        keywords: &["notes", "editor", "rich text", "formatting", "toolbar", "wysiwyg", "markdown"],
    },
    // ---- Developer Tools
    SettingMeta {
        id: "experimental.hot_reload",
        section: SectionId::Experimental,
        group: Some("Developer Tools"),
        label: "Live interface reload",
        description: Some("Refreshes interface changes during development without losing your place."),
        keywords: &["reload", "developer", "live", "dev"],
    },
    SettingMeta {
        id: "experimental.engines",
        section: SectionId::Experimental,
        group: Some("Built-in Capabilities"),
        label: "Built-in library capabilities",
        description: Some("Core library, search, citation, note, and PDF features built directly into Zinc."),
        keywords: &["capabilities", "search", "citations", "notes", "pdf", "annotations"],
    },
    // ---- Better BibTeX
    SettingMeta {
        id: "bbt.formula",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Citation key formula",
        description: Some("Set how new keys use the author, title and year."),
        keywords: &["formula", "key", "author", "title", "year"],
    },
    SettingMeta {
        id: "bbt.refresh_all",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Refresh all citation keys",
        description: Some("Rebuild generated keys. Pinned keys stay unchanged."),
        keywords: &["refresh", "update", "rebuild", "stale"],
    },
    SettingMeta {
        id: "bbt.auto_pin",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Keep citation keys fixed once made",
        description: Some("Pins each new citation key once the item has not changed for 10 minutes, so later edits to the title or authors do not change it."),
        keywords: &["pin", "auto", "fixed", "stable"],
    },
    SettingMeta {
        id: "bbt.fold",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Fold accents in keys",
        description: Some("Convert accented letters to plain letters."),
        keywords: &["accent", "ascii", "transliterate"],
    },
    SettingMeta {
        id: "bbt.case",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Ignore letter case in duplicate keys",
        description: Some("Treat Smith2024 and smith2024 as duplicates."),
        keywords: &["duplicate", "case", "uppercase", "lowercase"],
    },
    SettingMeta {
        id: "bbt.skip_words",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Words to skip",
        description: Some("Words omitted from title-based keys."),
        keywords: &["skip", "stop words", "title"],
    },
    SettingMeta {
        id: "bbt.postfix",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Duplicate key suffix",
        description: Some("Choose how keys change when they would otherwise match."),
        keywords: &["postfix", "suffix", "duplicates"],
    },
    SettingMeta {
        id: "bbt.unsafe_chars",
        section: SectionId::Bbt,
        group: Some("Citation keys"),
        label: "Characters to remove",
        description: Some("Characters removed from generated keys."),
        keywords: &["unsafe", "characters", "punctuation"],
    },
    SettingMeta {
        id: "bbt.ascii_bibtex",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Use plain letters in BibTeX",
        description: Some("Write non-English letters as LaTeX commands."),
        keywords: &["ascii", "unicode", "bibtex"],
    },
    SettingMeta {
        id: "bbt.ascii_biblatex",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Use plain letters in BibLaTeX",
        description: Some("Write non-English letters as LaTeX commands."),
        keywords: &["ascii", "unicode", "biblatex"],
    },
    SettingMeta {
        id: "bbt.brace",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Protect capital letters in titles",
        description: Some("Keep title capitalization when exporting."),
        keywords: &["braces", "capitalization", "title"],
    },
    SettingMeta {
        id: "bbt.doi_url",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "DOI and URL",
        description: Some("Choose which links to keep when an item has both."),
        keywords: &["doi", "url", "links"],
    },
    SettingMeta {
        id: "bbt.notes",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Include notes",
        description: Some("Add child notes to bibliography exports."),
        keywords: &["notes", "children"],
    },
    SettingMeta {
        id: "bbt.extra_note",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Export Extra as a note",
        description: Some("Put the Extra field in the exported note field."),
        keywords: &["extra", "note"],
    },
    SettingMeta {
        id: "bbt.postscript",
        section: SectionId::Bbt,
        group: Some("Export"),
        label: "Postscript",
        description: Some("Off. Export scripts do not run."),
        keywords: &["postscript", "script", "disabled"],
    },
    SettingMeta {
        id: "bbt.quick_copy",
        section: SectionId::Bbt,
        group: Some("Copy"),
        label: "Copy Citation Key format",
        description: Some("Choose the text copied for citation keys."),
        keywords: &["quick copy", "latex", "pandoc", "typst", "cite"],
    },
    SettingMeta {
        id: "bbt.cite_command",
        section: SectionId::Bbt,
        group: Some("Copy"),
        label: "LaTeX citation command",
        description: Some("Command used by the LaTeX copy format."),
        keywords: &["cite", "citep", "autocite", "latex"],
    },
    SettingMeta {
        id: "bbt.delay",
        section: SectionId::Bbt,
        group: Some("Automatic exports"),
        label: "Update after a change",
        description: Some("Wait this many seconds after an edit before exporting."),
        keywords: &["delay", "debounce", "change"],
    },
    SettingMeta {
        id: "bbt.idle",
        section: SectionId::Bbt,
        group: Some("Automatic exports"),
        label: "Update after idle time",
        description: Some("Wait this many quiet seconds before exporting."),
        keywords: &["idle", "quiet", "delay"],
    },
    SettingMeta {
        id: "bbt.autoexports",
        section: SectionId::Bbt,
        group: Some("Automatic exports"),
        label: "Automatic exports",
        description: Some("Add, update or remove files kept in sync with your library."),
        keywords: &["auto export", "file", "bib", "path", "keep updated"],
    },
    // ---- About
    SettingMeta {
        id: "about.zinc",
        section: SectionId::About,
        group: Some("Zinc"),
        label: "Zinc",
        description: Some("A Zotero-compatible reference manager. Licensed under Apache-2.0. Not affiliated with the Zotero project."),
        keywords: &["about", "licence", "license", "libraries", "credits", "open source", "version", "apache", "github"],
    },
    SettingMeta {
        id: "about.bundled",
        section: SectionId::About,
        group: Some("Bundled with Zinc"),
        label: "Bundled software, styles, fonts, and icons",
        description: Some("Open-source components, CSL citation styles, fonts, and icons included with Zinc. Optional user-supplied extensions such as citeproc-js (CPAL-1.0 / AGPL-3.0) and Zotero translators (AGPL-3.0) are not bundled."),
        keywords: &[
            "about", "licence", "license", "libraries", "credits", "open source", "version",
            "csl", "styles", "citeproc", "sqlite", "gpui", "fonts", "icons", "lucide",
            "academicons", "ofl", "mpl", "zotero", "translators",
        ],
    },
    SettingMeta {
        id: "about.crates",
        section: SectionId::About,
        group: Some("Rust libraries"),
        label: "Open-source Rust libraries",
        description: Some("Rust packages compiled into Zinc. Click any row to open its repository."),
        keywords: &["about", "licence", "license", "libraries", "credits", "open source", "version", "rust", "crates"],
    },
];

/// A shortcut shown for reference only. Shortcuts that can be changed live in
/// `zn_ui_state::COMMANDS` and are listed above these on the Shortcuts page.
pub struct ShortcutEntry {
    pub group: &'static str,
    pub label: &'static str,
    pub keys: &'static str,
    pub keywords: &'static str,
}

/// Fixed shortcuts (not changeable). Every row has a handler, and none repeats the keys of a
/// changeable command.
pub const ALL_SHORTCUTS: &[ShortcutEntry] = &[
    // ---- Library
    ShortcutEntry {
        group: "Library",
        label: "Open item PDF or primary attachment",
        keys: "Enter",
        keywords: "open pdf epub attachment reader",
    },
    ShortcutEntry {
        group: "Library",
        label: "Move selected items to Trash",
        keys: "Delete",
        keywords: "trash delete remove",
    },
    ShortcutEntry {
        group: "Library",
        label: "Mark selected items read or unread",
        keys: "Space / M",
        keywords: "read unread dot mark",
    },
    // ---- Navigation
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
        label: "Open / close all attachments or collections",
        keys: "+ / -",
        keywords: "tree expand collapse all children",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Jump to first / last row",
        keys: "Home / End",
        keywords: "top bottom first last",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Rename the selected collection or saved search",
        keys: "F2",
        keywords: "rename sidebar collection saved search",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Go to tab 1–9 (9 is the last tab)",
        keys: "Ctrl+1–9",
        keywords: "tab switch number",
    },
    ShortcutEntry {
        group: "Navigation",
        label: "Search open and recently closed tabs",
        keys: "Ctrl+;",
        keywords: "tabs switcher list",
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
        label: "Scroll the document by most of a screen",
        keys: "PageUp / PageDown",
        keywords: "page scroll navigate pdf",
    },
    // ---- Notes
    ShortcutEntry {
        group: "Notes",
        label: "Bold / italic in note editor",
        keys: "Ctrl+B / Ctrl+I",
        keywords: "bold italic formatting markdown",
    },
    // ---- Window / Layout
    ShortcutEntry {
        group: "Window / Layout",
        label: "Undo / redo",
        keys: "Ctrl+Z / Ctrl+Y",
        keywords: "undo redo revert",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Reopen the last closed tab",
        keys: "Ctrl+Shift+T",
        keywords: "tab reopen restore closed",
    },
    ShortcutEntry {
        group: "Window / Layout",
        label: "Open a new window",
        keys: "Ctrl+Alt+N",
        keywords: "window new second",
    },
    #[cfg(target_os = "macos")]
    ShortcutEntry {
        group: "Window / Layout",
        label: "Hide Zinc / hide the other apps",
        keys: "Cmd+H / Cmd+Option+H",
        keywords: "hide app others mac",
    },
    #[cfg(target_os = "macos")]
    ShortcutEntry {
        group: "Window / Layout",
        label: "Minimize the window",
        keys: "Cmd+M",
        keywords: "minimize dock window mac",
    },
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    ShortcutEntry {
        group: "Window / Layout",
        label: "Hide Zinc",
        keys: "Ctrl+H",
        keywords: "hide minimize tray window",
    },
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    ShortcutEntry {
        group: "Window / Layout",
        label: "Minimize the window",
        keys: "Ctrl+M",
        keywords: "minimize taskbar window",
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

/// Locale-aware label for a Settings sidebar section.
pub fn localized_section_label(id: SectionId) -> gpui::SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match id {
        SectionId::Appearance => tr(MsgId::SettingsSecAppearance),
        SectionId::General => tr(MsgId::SettingsSecGeneral),
        SectionId::Sidebars => tr(MsgId::SettingsSecSidebars),
        SectionId::Layout => tr(MsgId::SettingsSecLayout),
        SectionId::Reader => tr(MsgId::SettingsSecReader),
        SectionId::ReadAloud => tr(MsgId::SettingsSecReadAloud),
        SectionId::Cite => tr(MsgId::SettingsSecCite),
        SectionId::Bbt => tr(MsgId::SettingsSecBbt),
        SectionId::Sync => tr(MsgId::SettingsSecSync),
        SectionId::Files => tr(MsgId::SettingsSecFiles),
        #[cfg(not(target_arch = "wasm32"))]
        SectionId::FullText => tr(MsgId::SettingsSecFullText),
        SectionId::Plugins => tr(MsgId::SettingsSecPlugins),
        SectionId::Ai => tr(MsgId::SettingsSecAi),
        SectionId::Integrations => tr(MsgId::SettingsSecIntegrations),
        SectionId::Shortcuts => tr(MsgId::SettingsSecShortcuts),
        SectionId::Updates => tr(MsgId::SettingsSecUpdates),
        SectionId::Advanced => tr(MsgId::SettingsSecAdvanced),
        SectionId::Experimental => tr(MsgId::SettingsSecExperimental),
        SectionId::About => tr(MsgId::SettingsSecAbout),
    }
}

/// Locale-aware description for a Settings section header.
pub fn localized_section_description(id: SectionId) -> gpui::SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match id {
        SectionId::Appearance => tr(MsgId::SettingsSecAppearanceDesc),
        SectionId::General => tr(MsgId::SettingsSecGeneralDesc),
        SectionId::Sidebars => tr(MsgId::SettingsSecSidebarsDesc),
        SectionId::Layout => tr(MsgId::SettingsSecLayoutDesc),
        SectionId::Reader => tr(MsgId::SettingsSecReaderDesc),
        SectionId::ReadAloud => tr(MsgId::SettingsSecReadAloudDesc),
        SectionId::Cite => tr(MsgId::SettingsSecCiteDesc),
        SectionId::Bbt => tr(MsgId::SettingsSecBbtDesc),
        SectionId::Sync => tr(MsgId::SettingsSecSyncDesc),
        SectionId::Files => tr(MsgId::SettingsSecFilesDesc),
        #[cfg(not(target_arch = "wasm32"))]
        SectionId::FullText => tr(MsgId::SettingsSecFullTextDesc),
        SectionId::Plugins => tr(MsgId::SettingsSecPluginsDesc),
        SectionId::Ai => tr(MsgId::SettingsSecAiDesc),
        SectionId::Integrations => tr(MsgId::SettingsSecIntegrationsDesc),
        SectionId::Shortcuts => tr(MsgId::SettingsSecShortcutsDesc),
        SectionId::Updates => tr(MsgId::SettingsSecUpdatesDesc),
        SectionId::Advanced => tr(MsgId::SettingsSecAdvancedDesc),
        SectionId::Experimental => tr(MsgId::SettingsSecExperimentalDesc),
        SectionId::About => tr(MsgId::SettingsSecAboutDesc),
    }
}

/// Locale-aware label for a Settings group header.
pub fn localized_group_label(group: &'static str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match group {
        "AI Chat" => tr(MsgId::SettingsGrpAiChat),
        "AI notes" => tr(MsgId::ItemPaneSecAiNotes),
        "Other AI apps" => tr(MsgId::SettingsGrpOtherAiApps),
        "Command line" => tr(MsgId::SettingsGrpCommandLine),
        "Tools from plugins" => tr(MsgId::SetRowAiPluginToolsLbl),
        "Search by meaning (semantic search)" => tr(MsgId::SetRowGeneralGraphicsEmbeddingsGpuLbl),
        "Adding items" => tr(MsgId::SettingsGrpAddingItems),
        "Attachments" => tr(MsgId::ColAttachments),
        "Automatic exports" => tr(MsgId::SettingsGrpAutomaticExports),
        "Browser & Word Integrations" => tr(MsgId::SettingsGrpBrowserWord),
        "Built-in Capabilities" => tr(MsgId::SettingsGrpBuiltInCapabilities),
        "Bundled with Zinc" => tr(MsgId::SettingsGrpBundledWithZinc),
        "Checks" => tr(MsgId::SettingsGrpChecks),
        "Citation Manager" => tr(MsgId::ChromeCiteManager),
        "Citation Style" => tr(MsgId::ChromeCiteStyleTitle),
        "Citation formatting" => tr(MsgId::SettingsGrpCitationFormatting),
        "Citation keys" => tr(MsgId::SettingsGrpCitationKeys),
        "Connected Features" => tr(MsgId::SettingsGrpConnectedFeatures),
        "Copy" => tr(MsgId::CommonCopy),
        "Data & Maintenance" => tr(MsgId::SettingsGrpDataMaintenance),
        "Developer Tools" => tr(MsgId::SettingsGrpDeveloperTools),
        "Diagnostics & Setup" => tr(MsgId::SettingsGrpDiagnosticsSetup),
        "Export" => tr(MsgId::SettingsGrpExport),
        "File Names" => tr(MsgId::SettingsGrpFileNames),
        "File Storage" => tr(MsgId::SettingsGrpFileStorage),
        "Graphics & Acceleration" => tr(MsgId::SettingsGrpGraphics),
        "Installed Plugins" => tr(MsgId::SettingsGrpInstalledPlugins),
        "Institutional Access" => tr(MsgId::SettingsGrpInstitutionalAccess),
        "Item cards" => tr(MsgId::SettingsGrpItemCards),
        "Item list" => tr(MsgId::SettingsGrpItemList),
        "Item menu" => tr(MsgId::SettingsGrpItemMenu),
        "Item pane" => tr(MsgId::SettingsGrpItemPane),
        "Left sidebar" => tr(MsgId::SettingsGrpLeftSidebar),
        "Library" => tr(MsgId::SidebarLibrary),
        "Linked Files" => tr(MsgId::SettingsGrpLinkedFiles),
        "Locate" => tr(MsgId::ItemMenuLocate),
        "Notes" => tr(MsgId::ColNotes),
        "Online and server voices" => tr(MsgId::SettingsGrpOnlineVoices),
        "Open-Access Sources" => tr(MsgId::SettingsGrpOpenAccessSources),
        "PDF viewer" => tr(MsgId::SettingsGrpPdfViewer),
        "Plugin Security" => tr(MsgId::SettingsGrpPluginSecurity),
        "Proxies" => tr(MsgId::SettingsGrpProxies),
        "Reading view" => tr(MsgId::SettingsGrpReadingView),
        "Release" => tr(MsgId::SettingsGrpRelease),
        "Reset" => tr(MsgId::CommonReset),
        "Rust libraries" => tr(MsgId::SettingsGrpRustLibraries),
        "Scanned pages" => tr(MsgId::SettingsGrpScannedPages),
        "Search Index" => tr(MsgId::SettingsGrpSearchIndex),
        "Synchronisation" => tr(MsgId::SettingsGrpSynchronisation),
        "Voice" => tr(MsgId::SettingsGrpVoice),
        "Watched Folders" => tr(MsgId::SettingsGrpWatchedFolders),
        "Web Browser" => tr(MsgId::SettingsGrpWebBrowser),
        "Web Extractors & Site Translators" => tr(MsgId::SettingsGrpWebExtractors),
        "What is read" => tr(MsgId::SettingsGrpWhatIsRead),
        "While reading" => tr(MsgId::SettingsGrpWhileReading),
        "Window" => tr(MsgId::SettingsGrpWindow),
        "Word Processors" => tr(MsgId::SettingsGrpWordProcessors),
        "Zotero Account" => tr(MsgId::SettingsGrpZoteroAccount),
        "Zotero Compatibility" => tr(MsgId::SettingsGrpZoteroCompat),
        "Zotero on this computer" => tr(MsgId::SettingsGrpZoteroLocal),
        other => gpui::SharedString::new_static(other),
    }
}

/// Locale-aware label for a setting row.
pub fn localized_setting_label(meta: &SettingMeta) -> gpui::SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match meta.id {
        "appearance.language" => tr(MsgId::SettingsLanguageLabel),
        "appearance.mode" => tr(MsgId::SettingsThemeLabel),
        "appearance.palette" => tr(MsgId::SettingsPaletteLabel),
        "appearance.scheme" => tr(MsgId::SettingsSchemeLabel),
        "appearance.font" => tr(MsgId::SettingsFontLabel),
        "appearance.title_font" => tr(MsgId::SettingsTitleFontLabel),
        "appearance.size" => tr(MsgId::SettingsTextSizeLabel),
        "appearance.contrast" => tr(MsgId::SettingsContrastLabel),
        "appearance.corners" => tr(MsgId::SettingsCornersLabel),
        "fulltext.institution" => tr(MsgId::SetRowFulltextInstitutionLbl),
        "fulltext.openathens_domain" => tr(MsgId::SetRowFulltextOpenathensDomainLbl),
        "fulltext.shibboleth_entity_id" => tr(MsgId::SetRowFulltextShibbolethEntityIdLbl),
        "fulltext.proxy_prefix" => tr(MsgId::SetRowFulltextProxyPrefixLbl),
        "fulltext.sources" => tr(MsgId::SetRowFulltextSourcesLbl),
        "fulltext.email" => tr(MsgId::SetRowFulltextEmailLbl),
        "fulltext.semantic_scholar_key" => tr(MsgId::SetRowFulltextSemanticScholarKeyLbl),
        "fulltext.core_key" => tr(MsgId::SetRowFulltextCoreKeyLbl),
        "appearance.card_surface" => tr(MsgId::SetRowAppearanceCardSurfaceLbl),
        "appearance.section_header" => tr(MsgId::SetRowAppearanceSectionHeaderLbl),
        "appearance.item_header" => tr(MsgId::SetRowAppearanceItemHeaderLbl),
        "appearance.journal_color" => tr(MsgId::SetRowAppearanceJournalColorLbl),
        "appearance.custom_theme" => tr(MsgId::SetRowAppearanceCustomThemeLbl),
        "appearance.elastic_scrolling" => tr(MsgId::SetRowAppearanceElasticScrollingLbl),
        "appearance.pointer_glow" => tr(MsgId::SetRowAppearancePointerGlowLbl),
        "appearance.touchpad_scroll_scale" => tr(MsgId::SetRowAppearanceTouchpadScrollScaleLbl),
        "appearance.reset" => tr(MsgId::SetRowAppearanceResetLbl),
        "general.sidebar" => tr(MsgId::SetRowGeneralSidebarLbl),
        "general.item_pane" => tr(MsgId::SetRowGeneralItemPaneLbl),
        "general.menubar" => tr(MsgId::SetRowGeneralMenubarLbl),
        "general.reopen_tabs" => tr(MsgId::SetRowGeneralReopenTabsLbl),
        "general.ask_before_trash" => tr(MsgId::SetRowGeneralAskBeforeTrashLbl),
        "general.custom_titlebar" => tr(MsgId::SetRowGeneralCustomTitlebarLbl),
        "general.quick_search" => tr(MsgId::SetRowGeneralQuickSearchLbl),
        "general.view_mode" => tr(MsgId::SetRowGeneralViewModeLbl),
        "general.group_by" => tr(MsgId::SetRowGeneralGroupByLbl),
        "general.unread_dots" => tr(MsgId::SetRowGeneralUnreadDotsLbl),
        "general.item_menu" => tr(MsgId::SetRowGeneralItemMenuLbl),
        "general.openurl" => tr(MsgId::SetRowGeneralOpenurlLbl),
        "general.locate_engines" => tr(MsgId::SetRowGeneralLocateEnginesLbl),
        "general.auto_attach_pdfs" => tr(MsgId::SetRowGeneralAutoAttachPdfsLbl),
        "general.auto_tag" => tr(MsgId::SetRowGeneralAutoTagLbl),
        "general.graphics_mode" => tr(MsgId::SetRowGeneralGraphicsModeLbl),
        "general.graphics_pdf_gpu" => tr(MsgId::SetRowGeneralGraphicsPdfGpuLbl),
        "general.graphics_embeddings_gpu" => tr(MsgId::SetRowGeneralGraphicsEmbeddingsGpuLbl),
        "general.graphics_onnx_gpu" => tr(MsgId::SetRowGeneralGraphicsOnnxGpuLbl),
        "general.proxies_enabled" => tr(MsgId::SetRowGeneralProxiesEnabledLbl),
        "general.proxies_auto_detect" => tr(MsgId::SetRowGeneralProxiesAutoDetectLbl),
        "general.proxies_list" => tr(MsgId::SetRowGeneralProxiesListLbl),
        "sidebars.library" => tr(MsgId::SetRowSidebarsLibraryLbl),
        "sidebars.collections" => tr(MsgId::SetRowSidebarsCollectionsLbl),
        "sidebars.tags" => tr(MsgId::SetRowSidebarsTagsLbl),
        "sidebars.auto_tags" => tr(MsgId::SetRowSidebarsAutoTagsLbl),
        "sidebars.order" => tr(MsgId::SetRowSidebarsOrderLbl),
        "sidebars.reset" => tr(MsgId::SetRowSidebarsResetLbl),
        "layout.card_density" => tr(MsgId::SetRowLayoutCardDensityLbl),
        "layout.card_tile_mode" => tr(MsgId::SetRowLayoutCardTileModeLbl),
        "layout.card_fetch_site_icons" => tr(MsgId::SetRowLayoutCardFetchSiteIconsLbl),
        "layout.card_tags" => tr(MsgId::SetRowLayoutCardTagsLbl),
        "layout.card_star" => tr(MsgId::SetRowLayoutCardStarLbl),
        "layout.card_icons" => tr(MsgId::SetRowLayoutCardIconsLbl),
        "layout.list_checkboxes" => tr(MsgId::SetRowLayoutListCheckboxesLbl),
        "layout.itempane_header" => tr(MsgId::SetRowLayoutItempaneHeaderLbl),
        "layout.prepare_previews" => tr(MsgId::SetRowLayoutPreparePreviewsLbl),
        "layout.reset" => tr(MsgId::SetRowLayoutResetLbl),
        "reader.open_with" => tr(MsgId::SetRowReaderOpenWithLbl),
        "reader.zoom" => tr(MsgId::SetRowReaderZoomLbl),
        "reader.appearance" => tr(MsgId::SetRowReaderAppearanceLbl),
        "reader.gpu_rendering" => tr(MsgId::SetRowReaderGpuRenderingLbl),
        "reader.scroll_mode" => tr(MsgId::SetRowReaderScrollModeLbl),
        "reader.spread_mode" => tr(MsgId::SetRowReaderSpreadModeLbl),
        "reader.text_recognition" => tr(MsgId::SetRowReaderTextRecognitionLbl),
        "reader.reading_view" => tr(MsgId::SetRowReaderReadingViewLbl),
        "reader.reset" => tr(MsgId::SetRowReaderResetLbl),
        "read_aloud.voice" => tr(MsgId::SetRowReadAloudVoiceLbl),
        "read_aloud.speed" => tr(MsgId::SetRowReadAloudSpeedLbl),
        "read_aloud.math" => tr(MsgId::SetRowReadAloudMathLbl),
        "read_aloud.chemistry" => tr(MsgId::SetRowReadAloudChemistryLbl),
        "read_aloud.citations" => tr(MsgId::SetRowReadAloudCitationsLbl),
        "read_aloud.references" => tr(MsgId::SetRowReadAloudReferencesLbl),
        "read_aloud.links" => tr(MsgId::SetRowReadAloudLinksLbl),
        "read_aloud.replacements" => tr(MsgId::SetRowReadAloudReplacementsLbl),
        "read_aloud.highlight_sentence" => tr(MsgId::SetRowReadAloudHighlightSentenceLbl),
        "read_aloud.highlight_word" => tr(MsgId::SetRowReadAloudHighlightWordLbl),
        "read_aloud.follow" => tr(MsgId::SetRowReadAloudFollowLbl),
        "read_aloud.provider.openai" => tr(MsgId::SetRowReadAloudProviderOpenaiLbl),
        "read_aloud.provider.azure" => tr(MsgId::SetRowReadAloudProviderAzureLbl),
        "read_aloud.provider.speechify" => tr(MsgId::SetRowReadAloudProviderSpeechifyLbl),
        "read_aloud.provider.kokoro" => tr(MsgId::SetRowReadAloudProviderKokoroLbl),
        "read_aloud.provider.compatible" => tr(MsgId::SetRowReadAloudProviderCompatibleLbl),
        "cite.engine" => tr(MsgId::SetRowCiteEngineLbl),
        "cite.paper_urls" => tr(MsgId::SetRowCitePaperUrlsLbl),
        "cite.style" => tr(MsgId::SetRowCiteStyleLbl),
        "cite.install" => tr(MsgId::SetRowCiteInstallLbl),
        "cite.universal.hotkey_enabled" => tr(MsgId::SetRowCiteUniversalHotkeyEnabledLbl),
        "cite.universal.hotkey" => tr(MsgId::SetRowCiteUniversalHotkeyLbl),
        "cite.edge_sidebar" => tr(MsgId::SetRowCiteEdgeSidebarLbl),
        "cite.universal.default_format" => tr(MsgId::SetRowCiteUniversalDefaultFormatLbl),
        "cite.universal.latex_command" => tr(MsgId::SetRowCiteUniversalLatexCommandLbl),
        "sync.local.enable" => tr(MsgId::SetRowSyncLocalEnableLbl),
        "sync.local.folder" => tr(MsgId::SetRowSyncLocalFolderLbl),
        "sync.local.write" => tr(MsgId::SetRowSyncLocalWriteLbl),
        "sync.local.status" => tr(MsgId::SetRowSyncLocalStatusLbl),
        "sync.account" => tr(MsgId::SetRowSyncAccountLbl),
        "sync.account.files" => tr(MsgId::SetRowSyncAccountFilesLbl),
        "sync.account.push" => tr(MsgId::SetRowSyncAccountPushLbl),
        "sync.account.auto" => tr(MsgId::SetRowSyncAccountAutoLbl),
        "sync.account.fulltext" => tr(MsgId::SetRowSyncAccountFulltextLbl),
        "sync.status" => tr(MsgId::SetRowSyncStatusLbl),
        "sync.conflict_policy" => tr(MsgId::SetRowSyncConflictPolicyLbl),
        "sync.webdav" => tr(MsgId::SetRowSyncWebdavLbl),
        "sync.engine" => tr(MsgId::SetRowSyncEngineLbl),
        "files.index_pdf_pages" => tr(MsgId::SetRowFilesIndexPdfPagesLbl),
        "files.index_characters" => tr(MsgId::SetRowFilesIndexCharactersLbl),
        "files.index_maintenance" => tr(MsgId::SetRowFilesIndexMaintenanceLbl),
        "files.database" => tr(MsgId::SetRowFilesDatabaseLbl),
        "files.backups" => tr(MsgId::SetRowFilesBackupsLbl),
        "files.attachments" => tr(MsgId::SetRowFilesAttachmentsLbl),
        "files.linked_folder" => tr(MsgId::SetRowFilesLinkedFolderLbl),
        "files.patterns" => tr(MsgId::SetRowFilesPatternsLbl),
        "files.auto" => tr(MsgId::SetRowFilesAutoLbl),
        "files.base_dir" => tr(MsgId::SetRowFilesBaseDirLbl),
        "files.watched_enabled" => tr(MsgId::SetRowFilesWatchedEnabledLbl),
        "files.watched_folders" => tr(MsgId::SetRowFilesWatchedFoldersLbl),
        "plugins.runtime" => tr(MsgId::SetRowPluginsRuntimeLbl),
        "plugins.installed" => tr(MsgId::SetRowPluginsInstalledLbl),
        "plugins.web_extractors" => tr(MsgId::SetRowPluginsWebExtractorsLbl),
        "plugins.zotero_translators" => tr(MsgId::SetRowPluginsZoteroTranslatorsLbl),
        "integrations.ai_chat" => tr(MsgId::SetRowIntegrationsAiChatLbl),
        "integrations.services" => tr(MsgId::SetRowIntegrationsServicesLbl),
        "integrations.zotero_port" => tr(MsgId::SetRowIntegrationsZoteroPortLbl),
        "integrations.connectors" => tr(MsgId::SetRowIntegrationsConnectorsLbl),
        "integrations.browser" => tr(MsgId::SetRowIntegrationsBrowserLbl),
        "integrations.word" => tr(MsgId::SetRowIntegrationsWordLbl),
        "integrations.mcp" => tr(MsgId::SetRowIntegrationsMcpLbl),
        "integrations.terminal_command" => tr(MsgId::SetRowIntegrationsTerminalCommandLbl),
        "integrations.ai_skill" => tr(MsgId::SetRowIntegrationsAiSkillLbl),
        "ai.plugin_tools" => tr(MsgId::SetRowAiPluginToolsLbl),
        "integrations.agent_files_section" => tr(MsgId::SetRowAgentFilesSectionLbl),
        "ai.search_by_meaning" => tr(MsgId::SetRowGeneralGraphicsEmbeddingsGpuLbl),
        "shortcuts.reference" => tr(MsgId::SetRowShortcutsReferenceLbl),
        "updates.version" => tr(MsgId::SetRowUpdatesVersionLbl),
        "updates.channel" => tr(MsgId::SetRowUpdatesChannelLbl),
        "updates.auto_check" => tr(MsgId::SetRowUpdatesAutoCheckLbl),
        "updates.auto_download" => tr(MsgId::SetRowUpdatesAutoDownloadLbl),
        "updates.check" => tr(MsgId::SetRowUpdatesCheckLbl),
        "advanced.diagnostics" => tr(MsgId::SetRowAdvancedDiagnosticsLbl),
        "advanced.save_log_zip" => tr(MsgId::SetRowAdvancedSaveLogZipLbl),
        "advanced.first_run" => tr(MsgId::SetRowAdvancedFirstRunLbl),
        "advanced.data_dir" => tr(MsgId::SetRowAdvancedDataDirLbl),
        "advanced.verify_db" => tr(MsgId::SetRowAdvancedVerifyDbLbl),
        "advanced.relink_files" => tr(MsgId::SetRowAdvancedRelinkFilesLbl),
        "advanced.import_tag_colors" => tr(MsgId::SetRowAdvancedImportTagColorsLbl),
        "advanced.import_saved_searches" => tr(MsgId::SetRowAdvancedImportSavedSearchesLbl),
        "general.native_note_editor" => tr(MsgId::SetRowGeneralNativeNoteEditorLbl),
        "experimental.hot_reload" => tr(MsgId::SetRowExperimentalHotReloadLbl),
        "experimental.engines" => tr(MsgId::SetRowExperimentalEnginesLbl),
        "bbt.formula" => tr(MsgId::SetRowBbtFormulaLbl),
        "bbt.refresh_all" => tr(MsgId::SetRowBbtRefreshAllLbl),
        "bbt.auto_pin" => tr(MsgId::SetRowBbtAutoPinLbl),
        "bbt.fold" => tr(MsgId::SetRowBbtFoldLbl),
        "bbt.case" => tr(MsgId::SetRowBbtCaseLbl),
        "bbt.skip_words" => tr(MsgId::SetRowBbtSkipWordsLbl),
        "bbt.postfix" => tr(MsgId::SetRowBbtPostfixLbl),
        "bbt.unsafe_chars" => tr(MsgId::SetRowBbtUnsafeCharsLbl),
        "bbt.ascii_bibtex" => tr(MsgId::SetRowBbtAsciiBibtexLbl),
        "bbt.ascii_biblatex" => tr(MsgId::SetRowBbtAsciiBiblatexLbl),
        "bbt.brace" => tr(MsgId::SetRowBbtBraceLbl),
        "bbt.doi_url" => tr(MsgId::SetRowBbtDoiUrlLbl),
        "bbt.notes" => tr(MsgId::SetRowBbtNotesLbl),
        "bbt.extra_note" => tr(MsgId::SetRowBbtExtraNoteLbl),
        "bbt.postscript" => tr(MsgId::SetRowBbtPostscriptLbl),
        "bbt.quick_copy" => tr(MsgId::SetRowBbtQuickCopyLbl),
        "bbt.cite_command" => tr(MsgId::SetRowBbtCiteCommandLbl),
        "bbt.delay" => tr(MsgId::SetRowBbtDelayLbl),
        "bbt.idle" => tr(MsgId::SetRowBbtIdleLbl),
        "bbt.autoexports" => tr(MsgId::SetRowBbtAutoexportsLbl),
        "about.zinc" => tr(MsgId::SetRowAboutZincLbl),
        "about.bundled" => tr(MsgId::SetRowAboutBundledLbl),
        "about.crates" => tr(MsgId::SetRowAboutCratesLbl),
        _ => gpui::SharedString::new_static(meta.label),
    }
}

/// Locale-aware description for a setting row.
pub fn localized_setting_description(meta: &SettingMeta) -> Option<gpui::SharedString> {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match meta.id {
        "appearance.language" => Some(tr(MsgId::SettingsLanguageDesc)),
        "appearance.mode" => Some(tr(MsgId::SettingsThemeDesc)),
        "appearance.palette" => Some(tr(MsgId::SettingsPaletteDesc)),
        "appearance.scheme" => Some(tr(MsgId::SettingsSchemeDesc)),
        "appearance.font" => Some(tr(MsgId::SettingsFontDesc)),
        "appearance.title_font" => Some(tr(MsgId::SettingsTitleFontDesc)),
        "appearance.size" => Some(tr(MsgId::SettingsTextSizeDesc)),
        "appearance.contrast" => Some(tr(MsgId::SettingsContrastDesc)),
        "appearance.corners" => Some(tr(MsgId::SettingsCornersDesc)),
        "fulltext.institution" => Some(tr(MsgId::SetRowFulltextInstitutionDesc)),
        "fulltext.openathens_domain" => Some(tr(MsgId::SetRowFulltextOpenathensDomainDesc)),
        "fulltext.shibboleth_entity_id" => Some(tr(MsgId::SetRowFulltextShibbolethEntityIdDesc)),
        "fulltext.proxy_prefix" => Some(tr(MsgId::SetRowFulltextProxyPrefixDesc)),
        "fulltext.sources" => Some(tr(MsgId::SetRowFulltextSourcesDesc)),
        "fulltext.email" => Some(tr(MsgId::SetRowFulltextEmailDesc)),
        "fulltext.semantic_scholar_key" => Some(tr(MsgId::SetRowFulltextSemanticScholarKeyDesc)),
        "fulltext.core_key" => Some(tr(MsgId::SetRowFulltextCoreKeyDesc)),
        "appearance.card_surface" => Some(tr(MsgId::SetRowAppearanceCardSurfaceDesc)),
        "appearance.section_header" => Some(tr(MsgId::SetRowAppearanceSectionHeaderDesc)),
        "appearance.item_header" => Some(tr(MsgId::SetRowAppearanceItemHeaderDesc)),
        "appearance.journal_color" => Some(tr(MsgId::SetRowAppearanceJournalColorDesc)),
        "appearance.custom_theme" => Some(tr(MsgId::SetRowAppearanceCustomThemeDesc)),
        "appearance.elastic_scrolling" => Some(tr(MsgId::SetRowAppearanceElasticScrollingDesc)),
        "appearance.pointer_glow" => Some(tr(MsgId::SetRowAppearancePointerGlowDesc)),
        "appearance.touchpad_scroll_scale" => Some(tr(MsgId::SetRowAppearanceTouchpadScrollScaleDesc)),
        "appearance.reset" => Some(tr(MsgId::SetRowAppearanceResetDesc)),
        "general.sidebar" => Some(tr(MsgId::SetRowGeneralSidebarDesc)),
        "general.item_pane" => Some(tr(MsgId::SetRowGeneralItemPaneDesc)),
        "general.menubar" => Some(tr(MsgId::SetRowGeneralMenubarDesc)),
        "general.reopen_tabs" => Some(tr(MsgId::SetRowGeneralReopenTabsDesc)),
        "general.ask_before_trash" => Some(tr(MsgId::SetRowGeneralAskBeforeTrashDesc)),
        "general.custom_titlebar" => Some(tr(MsgId::SetRowGeneralCustomTitlebarDesc)),
        "general.quick_search" => Some(tr(MsgId::SetRowGeneralQuickSearchDesc)),
        "general.view_mode" => Some(tr(MsgId::SetRowGeneralViewModeDesc)),
        "general.group_by" => Some(tr(MsgId::SetRowGeneralGroupByDesc)),
        "general.unread_dots" => Some(tr(MsgId::SetRowGeneralUnreadDotsDesc)),
        "general.item_menu" => Some(tr(MsgId::SetRowGeneralItemMenuDesc)),
        "general.openurl" => Some(tr(MsgId::SetRowGeneralOpenurlDesc)),
        "general.locate_engines" => Some(tr(MsgId::SetRowGeneralLocateEnginesDesc)),
        "general.auto_attach_pdfs" => Some(tr(MsgId::SetRowGeneralAutoAttachPdfsDesc)),
        "general.auto_tag" => Some(tr(MsgId::SetRowGeneralAutoTagDesc)),
        "general.graphics_mode" => Some(tr(MsgId::SetRowGeneralGraphicsModeDesc)),
        "general.graphics_pdf_gpu" => Some(tr(MsgId::SetRowGeneralGraphicsPdfGpuDesc)),
        "general.graphics_embeddings_gpu" => Some(tr(MsgId::SetRowGeneralGraphicsEmbeddingsGpuDesc)),
        "general.graphics_onnx_gpu" => Some(tr(MsgId::SetRowGeneralGraphicsOnnxGpuDesc)),
        "general.proxies_enabled" => Some(tr(MsgId::SetRowGeneralProxiesEnabledDesc)),
        "general.proxies_auto_detect" => Some(tr(MsgId::SetRowGeneralProxiesAutoDetectDesc)),
        "general.proxies_list" => Some(tr(MsgId::SetRowGeneralProxiesListDesc)),
        "sidebars.library" => Some(tr(MsgId::SetRowSidebarsLibraryDesc)),
        "sidebars.collections" => Some(tr(MsgId::SetRowSidebarsCollectionsDesc)),
        "sidebars.tags" => Some(tr(MsgId::SetRowSidebarsTagsDesc)),
        "sidebars.auto_tags" => Some(tr(MsgId::SetRowSidebarsAutoTagsDesc)),
        "sidebars.order" => Some(tr(MsgId::SetRowSidebarsOrderDesc)),
        "sidebars.reset" => Some(tr(MsgId::SetRowSidebarsResetDesc)),
        "layout.card_density" => Some(tr(MsgId::SetRowLayoutCardDensityDesc)),
        "layout.card_tile_mode" => Some(tr(MsgId::SetRowLayoutCardTileModeDesc)),
        "layout.card_fetch_site_icons" => Some(tr(MsgId::SetRowLayoutCardFetchSiteIconsDesc)),
        "layout.card_tags" => Some(tr(MsgId::SetRowLayoutCardTagsDesc)),
        "layout.card_star" => Some(tr(MsgId::SetRowLayoutCardStarDesc)),
        "layout.card_icons" => Some(tr(MsgId::SetRowLayoutCardIconsDesc)),
        "layout.list_checkboxes" => Some(tr(MsgId::SetRowLayoutListCheckboxesDesc)),
        "layout.itempane_header" => Some(tr(MsgId::SetRowLayoutItempaneHeaderDesc)),
        "layout.prepare_previews" => Some(tr(MsgId::SetRowLayoutPreparePreviewsDesc)),
        "layout.reset" => Some(tr(MsgId::SetRowLayoutResetDesc)),
        "reader.open_with" => Some(tr(MsgId::SetRowReaderOpenWithDesc)),
        "reader.zoom" => Some(tr(MsgId::SetRowReaderZoomDesc)),
        "reader.appearance" => Some(tr(MsgId::SetRowReaderAppearanceDesc)),
        "reader.gpu_rendering" => Some(tr(MsgId::SetRowReaderGpuRenderingDesc)),
        "reader.scroll_mode" => Some(tr(MsgId::SetRowReaderScrollModeDesc)),
        "reader.spread_mode" => Some(tr(MsgId::SetRowReaderSpreadModeDesc)),
        "reader.text_recognition" => Some(tr(MsgId::SetRowReaderTextRecognitionDesc)),
        "reader.reading_view" => Some(tr(MsgId::SetRowReaderReadingViewDesc)),
        "reader.reset" => Some(tr(MsgId::SetRowReaderResetDesc)),
        "read_aloud.voice" => Some(tr(MsgId::SetRowReadAloudVoiceDesc)),
        "read_aloud.speed" => Some(tr(MsgId::SetRowReadAloudSpeedDesc)),
        "read_aloud.math" => Some(tr(MsgId::SetRowReadAloudMathDesc)),
        "read_aloud.chemistry" => Some(tr(MsgId::SetRowReadAloudChemistryDesc)),
        "read_aloud.citations" => Some(tr(MsgId::SetRowReadAloudCitationsDesc)),
        "read_aloud.references" => Some(tr(MsgId::SetRowReadAloudReferencesDesc)),
        "read_aloud.links" => Some(tr(MsgId::SetRowReadAloudLinksDesc)),
        "read_aloud.replacements" => Some(tr(MsgId::SetRowReadAloudReplacementsDesc)),
        "read_aloud.highlight_sentence" => Some(tr(MsgId::SetRowReadAloudHighlightSentenceDesc)),
        "read_aloud.highlight_word" => Some(tr(MsgId::SetRowReadAloudHighlightWordDesc)),
        "read_aloud.follow" => Some(tr(MsgId::SetRowReadAloudFollowDesc)),
        "read_aloud.provider.openai" => Some(tr(MsgId::SetRowReadAloudProviderOpenaiDesc)),
        "read_aloud.provider.azure" => Some(tr(MsgId::SetRowReadAloudProviderAzureDesc)),
        "read_aloud.provider.speechify" => Some(tr(MsgId::SetRowReadAloudProviderSpeechifyDesc)),
        "read_aloud.provider.kokoro" => Some(tr(MsgId::SetRowReadAloudProviderKokoroDesc)),
        "read_aloud.provider.compatible" => Some(tr(MsgId::SetRowReadAloudProviderCompatibleDesc)),
        "cite.engine" => Some(tr(MsgId::SetRowCiteEngineDesc)),
        "cite.paper_urls" => Some(tr(MsgId::SetRowCitePaperUrlsDesc)),
        "cite.style" => Some(tr(MsgId::SetRowCiteStyleDesc)),
        "cite.install" => Some(tr(MsgId::SetRowCiteInstallDesc)),
        "cite.universal.hotkey_enabled" => Some(tr(MsgId::SetRowCiteUniversalHotkeyEnabledDesc)),
        "cite.universal.hotkey" => Some(tr(MsgId::SetRowCiteUniversalHotkeyDesc)),
        "cite.edge_sidebar" => Some(tr(MsgId::SetRowCiteEdgeSidebarDesc)),
        "cite.universal.default_format" => Some(tr(MsgId::SetRowCiteUniversalDefaultFormatDesc)),
        "cite.universal.latex_command" => Some(tr(MsgId::SetRowCiteUniversalLatexCommandDesc)),
        "sync.local.enable" => Some(tr(MsgId::SetRowSyncLocalEnableDesc)),
        "sync.local.folder" => Some(tr(MsgId::SetRowSyncLocalFolderDesc)),
        "sync.local.write" => Some(tr(MsgId::SetRowSyncLocalWriteDesc)),
        "sync.local.status" => Some(tr(MsgId::SetRowSyncLocalStatusDesc)),
        "sync.account" => Some(tr(MsgId::SetRowSyncAccountDesc)),
        "sync.account.files" => Some(tr(MsgId::SetRowSyncAccountFilesDesc)),
        "sync.account.push" => Some(tr(MsgId::SetRowSyncAccountPushDesc)),
        "sync.account.auto" => Some(tr(MsgId::SetRowSyncAccountAutoDesc)),
        "sync.account.fulltext" => Some(tr(MsgId::SetRowSyncAccountFulltextDesc)),
        "sync.status" => Some(tr(MsgId::SetRowSyncStatusDesc)),
        "sync.conflict_policy" => Some(tr(MsgId::SetRowSyncConflictPolicyDesc)),
        "sync.webdav" => Some(tr(MsgId::SetRowSyncWebdavDesc)),
        "sync.engine" => Some(tr(MsgId::SetRowSyncEngineDesc)),
        "files.index_pdf_pages" => Some(tr(MsgId::SetRowFilesIndexPdfPagesDesc)),
        "files.index_characters" => Some(tr(MsgId::SetRowFilesIndexCharactersDesc)),
        "files.index_maintenance" => Some(tr(MsgId::SetRowFilesIndexMaintenanceDesc)),
        "files.database" => Some(tr(MsgId::SetRowFilesDatabaseDesc)),
        "files.backups" => Some(tr(MsgId::SetRowFilesBackupsDesc)),
        "files.attachments" => Some(tr(MsgId::SetRowFilesAttachmentsDesc)),
        "files.linked_folder" => Some(tr(MsgId::SetRowFilesLinkedFolderDesc)),
        "files.patterns" => Some(tr(MsgId::SetRowFilesPatternsDesc)),
        "files.auto" => Some(tr(MsgId::SetRowFilesAutoDesc)),
        "files.base_dir" => Some(tr(MsgId::SetRowFilesBaseDirDesc)),
        "files.watched_enabled" => Some(tr(MsgId::SetRowFilesWatchedEnabledDesc)),
        "files.watched_folders" => Some(tr(MsgId::SetRowFilesWatchedFoldersDesc)),
        "plugins.runtime" => Some(tr(MsgId::SetRowPluginsRuntimeDesc)),
        "plugins.installed" => Some(tr(MsgId::SetRowPluginsInstalledDesc)),
        "plugins.web_extractors" => Some(tr(MsgId::SetRowPluginsWebExtractorsDesc)),
        "plugins.zotero_translators" => Some(tr(MsgId::SetRowPluginsZoteroTranslatorsDesc)),
        "integrations.ai_chat" => Some(tr(MsgId::SetRowIntegrationsAiChatDesc)),
        "integrations.services" => Some(tr(MsgId::SetRowIntegrationsServicesDesc)),
        "integrations.zotero_port" => Some(tr(MsgId::SetRowIntegrationsZoteroPortDesc)),
        "integrations.connectors" => Some(tr(MsgId::SetRowIntegrationsConnectorsDesc)),
        "integrations.browser" => Some(tr(MsgId::SetRowIntegrationsBrowserDesc)),
        "integrations.word" => Some(tr(MsgId::SetRowIntegrationsWordDesc)),
        "integrations.mcp" => Some(tr(MsgId::SetRowIntegrationsMcpDesc)),
        "integrations.terminal_command" => Some(tr(MsgId::SetRowIntegrationsTerminalCommandDesc)),
        "integrations.ai_skill" => Some(tr(MsgId::SetRowIntegrationsAiSkillDesc)),
        "ai.plugin_tools" => Some(tr(MsgId::SetRowAiPluginToolsDesc)),
        "integrations.agent_files_section" => Some(tr(MsgId::SetRowAgentFilesSectionDesc)),
        "ai.search_by_meaning" => Some(tr(MsgId::SetRowAiSearchByMeaningDesc)),
        "shortcuts.reference" => Some(tr(MsgId::SetRowShortcutsReferenceDesc)),
        "updates.version" => Some(tr(MsgId::SetRowUpdatesVersionDesc)),
        "updates.channel" => Some(tr(MsgId::SetRowUpdatesChannelDesc)),
        "updates.auto_check" => Some(tr(MsgId::SetRowUpdatesAutoCheckDesc)),
        "updates.auto_download" => Some(tr(MsgId::SetRowUpdatesAutoDownloadDesc)),
        "updates.check" => Some(tr(MsgId::SetRowUpdatesCheckDesc)),
        "advanced.diagnostics" => Some(tr(MsgId::SetRowAdvancedDiagnosticsDesc)),
        "advanced.save_log_zip" => Some(tr(MsgId::SetRowAdvancedSaveLogZipDesc)),
        "advanced.first_run" => Some(tr(MsgId::SetRowAdvancedFirstRunDesc)),
        "advanced.data_dir" => Some(tr(MsgId::SetRowAdvancedDataDirDesc)),
        "advanced.verify_db" => Some(tr(MsgId::SetRowAdvancedVerifyDbDesc)),
        "advanced.relink_files" => Some(tr(MsgId::SetRowAdvancedRelinkFilesDesc)),
        "advanced.import_tag_colors" => Some(tr(MsgId::SetRowAdvancedImportTagColorsDesc)),
        "advanced.import_saved_searches" => Some(tr(MsgId::SetRowAdvancedImportSavedSearchesDesc)),
        "general.native_note_editor" => Some(tr(MsgId::SetRowGeneralNativeNoteEditorDesc)),
        "experimental.hot_reload" => Some(tr(MsgId::SetRowExperimentalHotReloadDesc)),
        "experimental.engines" => Some(tr(MsgId::SetRowExperimentalEnginesDesc)),
        "bbt.formula" => Some(tr(MsgId::SetRowBbtFormulaDesc)),
        "bbt.refresh_all" => Some(tr(MsgId::SetRowBbtRefreshAllDesc)),
        "bbt.auto_pin" => Some(tr(MsgId::SetRowBbtAutoPinDesc)),
        "bbt.fold" => Some(tr(MsgId::SetRowBbtFoldDesc)),
        "bbt.case" => Some(tr(MsgId::SetRowBbtCaseDesc)),
        "bbt.skip_words" => Some(tr(MsgId::SetRowBbtSkipWordsDesc)),
        "bbt.postfix" => Some(tr(MsgId::SetRowBbtPostfixDesc)),
        "bbt.unsafe_chars" => Some(tr(MsgId::SetRowBbtUnsafeCharsDesc)),
        "bbt.ascii_bibtex" => Some(tr(MsgId::SetRowBbtAsciiBibtexDesc)),
        "bbt.ascii_biblatex" => Some(tr(MsgId::SetRowBbtAsciiBiblatexDesc)),
        "bbt.brace" => Some(tr(MsgId::SetRowBbtBraceDesc)),
        "bbt.doi_url" => Some(tr(MsgId::SetRowBbtDoiUrlDesc)),
        "bbt.notes" => Some(tr(MsgId::SetRowBbtNotesDesc)),
        "bbt.extra_note" => Some(tr(MsgId::SetRowBbtExtraNoteDesc)),
        "bbt.postscript" => Some(tr(MsgId::SetRowBbtPostscriptDesc)),
        "bbt.quick_copy" => Some(tr(MsgId::SetRowBbtQuickCopyDesc)),
        "bbt.cite_command" => Some(tr(MsgId::SetRowBbtCiteCommandDesc)),
        "bbt.delay" => Some(tr(MsgId::SetRowBbtDelayDesc)),
        "bbt.idle" => Some(tr(MsgId::SetRowBbtIdleDesc)),
        "bbt.autoexports" => Some(tr(MsgId::SetRowBbtAutoexportsDesc)),
        "about.zinc" => Some(tr(MsgId::SetRowAboutZincDesc)),
        "about.bundled" => Some(tr(MsgId::SetRowAboutBundledDesc)),
        "about.crates" => Some(tr(MsgId::SetRowAboutCratesDesc)),
        _ => meta.description.map(gpui::SharedString::new_static),
    }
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

/// Changeable commands that match a filter on the Shortcuts page (label, group, keywords or the
/// keys they currently use).
pub fn matching_commands(
    query: &str,
    registry: &zn_ui_state::ShortcutRegistry,
) -> Vec<&'static zn_ui_state::CommandDef> {
    let tokens = query_tokens(query);
    registry
        .commands()
        .filter(|cmd| {
            if tokens.is_empty() {
                return true;
            }
            let group = cmd.group.to_ascii_lowercase();
            let label = cmd.label.to_ascii_lowercase();
            let kw = cmd.keywords.to_ascii_lowercase();
            let keys = registry.display(cmd.id).to_ascii_lowercase();
            tokens.iter().all(|tok| {
                group.contains(tok) || label.contains(tok) || kw.contains(tok) || keys.contains(tok)
            })
        })
        .collect()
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
                group.contains(tok) || label.contains(tok) || keys.contains(tok) || kw.contains(tok)
            })
        })
        .collect()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn watched_folders_settings_are_searchable_under_files() {
        for query in ["watched", "auto-import", "scan now", "mendeley", "downloads"] {
            let tokens = query_tokens(query);
            let matches = matching_settings_for_section(SectionId::Files, &tokens);
            assert!(
                matches
                    .iter()
                    .any(|m| m.id == "files.watched_enabled" || m.id == "files.watched_folders"),
                "expected query '{query}' to match watched folders settings under Files & Storage"
            );
        }
    }

    #[test]
    fn commands_of_plugins_are_listed_and_found() {
        let mut registry = zn_ui_state::ShortcutRegistry::new();
        let copy = zn_ui_state::shortcuts::plugin_command("org@zinc.test", "copy", "Copy for Org", None);
        registry.set_plugin_commands(vec![copy]);
        assert_eq!(matching_commands("", &registry).last(), Some(&copy));
        assert_eq!(matching_commands("copy for org", &registry), [copy]);
        assert_eq!(matching_commands("plugins", &registry), [copy]);
    }

    #[test]
    fn fixed_shortcuts_never_repeat_a_changeable_command() {
        let registry = zn_ui_state::ShortcutRegistry::new();
        // "Undo a pane move" applies only while rearranging; Ctrl+Z is plain undo otherwise.
        let taken: Vec<String> = zn_ui_state::COMMANDS
            .iter()
            .filter(|cmd| cmd.id != "layout.undo")
            .flat_map(|cmd| registry.chords(cmd.id))
            .map(|chord| chord.display_for(false))
            .collect();
        // The note editor has its own meaning for Ctrl+B while it has the keyboard.
        for entry in ALL_SHORTCUTS.iter().filter(|e| e.group != "Notes") {
            for keys in entry.keys.split(" / ") {
                assert!(
                    !taken.iter().any(|t| t == keys),
                    "\"{}\" repeats {keys}",
                    entry.label
                );
            }
        }
    }

    #[test]
    fn appearance_customization_settings_are_searchable_under_appearance() {
        for (query, expected_id) in [
            ("surface palette", "appearance.palette"),
            ("rose pine", "appearance.palette"),
            ("oled", "appearance.palette"),
            ("heading font", "appearance.title_font"),
            ("source serif", "appearance.title_font"),
            ("card surface", "appearance.card_surface"),
            ("elevated", "appearance.card_surface"),
            ("section header", "appearance.section_header"),
            ("tinted", "appearance.section_header"),
            ("item pane header", "appearance.item_header"),
            ("banner", "appearance.item_header"),
            ("journal", "appearance.journal_color"),
            ("venue", "appearance.journal_color"),
            ("high contrast", "appearance.contrast"),
            ("accessibility", "appearance.contrast"),
            ("corner style", "appearance.corners"),
            ("sharp", "appearance.corners"),
            ("custom theme json", "appearance.custom_theme"),
            ("override", "appearance.custom_theme"),
        ] {
            let tokens = query_tokens(query);
            let matches = matching_settings_for_section(SectionId::Appearance, &tokens);
            assert!(
                matches.iter().any(|m| m.id == expected_id),
                "expected query '{query}' to match '{expected_id}' under Appearance"
            );
        }
    }

    #[test]
    fn searches_and_old_page_names_for_ai_lead_to_the_ai_page() {
        for name in ["ai", "ai-chat", "mcp"] {
            assert_eq!(SectionId::from_str_or_default(name), SectionId::Ai, "{name}");
        }
        assert_eq!(SectionId::from_str_or_default("integrations"), SectionId::Integrations);

        let ids = |section, query: &str| -> Vec<&str> {
            matching_settings_for_section(section, &query_tokens(query))
                .iter()
                .map(|m| m.id)
                .collect()
        };
        assert_eq!(
            ids(SectionId::Ai, ""),
            [
                "integrations.ai_chat",
                "integrations.mcp",
                "integrations.ai_skill",
                "ai.plugin_tools",
                "integrations.agent_files_section",
                "ai.search_by_meaning",
            ]
        );
        for query in ["semantic", "meaning", "AI search", "semantic & hybrid search", "bekko"] {
            let found = ids(SectionId::Ai, query);
            assert!(found.contains(&"ai.search_by_meaning"), "{query}: {found:?}");
        }
        for (query, id) in [
            ("ai chat", "integrations.ai_chat"),
            ("mcp", "integrations.mcp"),
            ("claude", "integrations.mcp"),
            ("skill", "integrations.ai_skill"),
            ("plugin", "ai.plugin_tools"),
        ] {
            let found = ids(SectionId::Ai, query);
            assert!(found.contains(&id), "{query}: {found:?}");
        }
    }
}
