# Settings reference

Open Settings with **Ctrl+,** or the **Settings...** entry in the Tools menu (the wrench button in the toolbar). Settings opens as a tab with a section list on the left and a search box that finds individual settings by name or keyword.

Most changes apply as soon as you make them; there is no Save button except where a row has its own (the citation key formula, the Unpaywall email). Defaults below are what a fresh install uses.

One row exists but is marked as not available yet: **Update feeds automatically** (Files & Storage).

Where settings are stored:

| Kind | Stored in |
| --- | --- |
| Window and interface choices (Appearance, the library layout, General, Reader, updates, the Locate address, the Experimental and Plugins switches) | `ui-state.json` in the settings folder (see [Folders](first-run.md#folders)). **System** shows the exact path. |
| Plugins' own settings and data | the plugins folder (see [Plugins](plugins.md#where-plugins-live)) |
| Reading view typography | `reading-settings.json` next to `ui-state.json` |
| Zotero port compatibility & background service | `zotero-compat.json` next to `ui-state.json` |
| Quick Copy style | `cite-settings.json` next to the library database |
| Attachment storage and the Zotero data folder | The Zinc configuration file (`*.config.json`) next to the library database |
| Better BibTeX | the library database (this computer only) |
| zotero.org API key | the operating system's secret store, never the library |

Sections are listed in the order they appear in the app.

## Appearance

Applied live, with an inline preview showing the item-pane header, a group header, and a sample card.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Language | Language for menus, buttons, dialogs and settings (library data and PDFs are never translated). Starts in English until you pick another language; choose **System language** to follow your operating system or browser's language list. Simplified Chinese and Arabic ship as machine translations not yet checked by native speakers. See [Languages](languages.md). | **English**; System language, 简体中文, العربية, and any installed language packs |
| Theme | Light, dark, or follow the system. | Light, Dark, **System** |
| Surface palette | Background and surface palette across panels, lists, cards, and modals. **Rosé Pine** switches automatically between Rosé Pine Dawn (light) and Rosé Pine Main (dark). | **Quiet Paper**, Cool Slate, Warm Sepia, Rosé Pine, True Black |
| Colour scheme | The accent used for buttons, selection and focus rings, in light and dark. Button text colour is chosen automatically for at least 4.5:1 contrast. Choose Custom to type a `#rrggbb` colour. Zinc adjusts an accent colour that would be hard to read. | **Quiet Paper**, Blue, Teal, Violet, Rose, Amber, Graphite, Custom |
| Interface font | The font for menus, lists and panels. | **Inter (default)**, Manrope, IBM Plex Sans, Source Sans 3, System font |
| Heading font | Unified heading font for card titles, group headers, item-pane titles, and reader panels. | **Manrope**, Match UI font, Source Serif 4, Inter, IBM Plex Sans |
| Text size | Base size of interface text. | 12 px, **13 px**, 14 px, 15 px, 16 px, 18 px, 20 px |
| Card surface | Resting fill and border treatment for library item cards in both light and dark modes. | **Quiet**, Outlined, Elevated |
| Group & section headers | Background treatment for collapsible group headers in Card and Classic views and accordion headers in the item pane. | **Neutral**, Tinted |
| Item pane header | Background treatment for the selected-item header banner on the right. | **Tinted**, Neutral, Plain |
| Journal highlight | Colour used for journal and venue titles in cards, the item pane, and reader panels. Choose **Custom** to enter a `#rrggbb` hex colour. | **Teal**, Accent, Muted, Custom |
| Contrast | Border, divider, and muted-text contrast strength across light and dark modes. | **Standard**, High |
| Corner style | Corner radius across panels, cards, buttons, and inputs. | **Rounded**, Subtle, Sharp |
| Custom theme JSON | Expand to copy, paste, import (`.json`), export (`.json`), or clear full custom theme overrides with separate `light` and `dark` hex colour maps. | None |
| Elastic scrolling | Rubber-band overscroll bounce on lists and panes. | **On** |
| Pointer glow | A soft glow that follows the pointer over items, sidebar rows and menus. It uses more battery while you move the mouse. | **Off** |
| Reset appearance (button: **Reset**) | Resets surface palette, colour scheme, fonts, text size, card/header surfaces, contrast, corners, and custom theme JSON to defaults (keeping Light/Dark/System mode). | |

### Sidebars

What the left sidebar shows, and in which order. See [Library basics](library.md). The changes apply at once.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Left sidebar | The groups of the left sidebar. Switches open and close Library, Collections and Tags. **Up** and **Down** move a group; you can also drag its heading in the sidebar. Tags is always the last one. | Library, Saved Searches, Collections, Group Libraries, Tags (all shown) |
| Reset sidebars (button: **Reset**) | Opens every group of the left sidebar and every section of the item pane again, in the default order, shows the hidden group libraries, and restores the default widths. | |

Group Libraries appears only when you belong to a group.

### Layout

How the library's panes and Folio Split item cards are arranged. See [Layouts](layouts.md) and [Library basics](library.md#folio-split-cards-and-thumbnails).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Default layout | How the library is arranged. Choosing one arranges the library that way now (it can be undone); Reset layout returns to it. | **Standard** (sidebar, item list and item details side by side), Stacked (item details below the list), Triage (a wide list with Tags and Collections beside it) |
| Customise layout (button: **Customise...**) | Starts edit layout mode: every pane gets a header, so you can drag panes and item pane sections to another place, stack them as tabs or hide them. Press **Done** or Escape to finish. | |
| Default top pane view | Under **Item pane**. Show the preview full width below the title by default, or docked beside the title in compact view. | **Expanded**, Compact |
| Prepare nearby previews | Under **Item pane**. Draw the previews of the 32 papers above and the 32 below the selected one in advance, so that they appear at once. Uses a little more battery. | **Off when on battery**, Always |
| Card density | Vertical spacing and padding of Folio Split cards in the item list. | **Comfortable**, Compact |
| Right-side preview | Show a lazy-loaded PDF page-1 thumbnail or frameless website icon on the right of each card (click to open the PDF or webpage). | **PDF & Site** (`PDF + Website`), PDF only, Off |
| Fetch website favicons (`card_fetch_site_icons`) | Fetch publisher/website favicons in the background for cards without a PDF thumbnail. Fetching icons sends requests to websites in your library; when saving via the Zinc Web extension, the browser tab's favicon is forwarded directly. | On |
| Show tags on cards | Display coloured tag pills on each item card. | On |
| Show star button on cards | Display the quick favourite star toggle on each item card. | On |
| Show item type icons | Display item type and PDF attachment icons in the item list. | On |
| Show selection checkboxes | Display checkboxes on the item list for quick multi-selection. The one at the top selects all items, or deselects them when any is selected. | On |
| Reset layout (button: **Reset**) | Puts every pane, card badge and panel width back where the default layout has it. | |

For finer per-card controls — including venue/publication, abstract snippet, DOI, citation key, unread dots, more fields such as volume, issue and pages, fields from plugins, and individual action button toggles (**Open / Find PDF**, **Open webpage**, **Copy Reference**, **Quick Copy**) — click the **Customise List View** icon in the item list (or choose **Tools > Customise List View**).

## General

### Window

| Setting | What it does | Default / options |
| --- | --- | --- |
| Show the sidebar | Collections and tags on the left of the library. The top bar button toggles it too. | On |
| Show the item pane | Details of the selected item on the right of the library. | On |
| Show the menu bar | Display the classic menu strip at the top of the window. | Off |
| Themed window title bar | Merge the window title bar and window controls into Zinc's top bar so they match your active light or dark palette (preserving Windows 11 Snap Layouts on Maximize hover and Aero Snap, macOS traffic lights and double-click zoom, and Wayland/X11 window controls and resize edges on Linux). Turn off to use the operating system's standard title bar (takes effect immediately on Linux, and on restart on Windows and macOS). | **On** |
| Reopen windows and tabs at the start | Open the windows, papers, notes and library tabs that were open when you last used Zinc, with each window's place, size, screen, split view, and each library tab's collection, search and selected paper (desktop app only). See [Tabs](library.md#tabs-split-view-multi-window--the-new-tab-page). | Off |

### Item list

| Setting | What it does | Default / options |
| --- | --- | --- |
| Quick search mode | What the filter box above the item list searches. | **Title, Creator, Year**; All Fields & Tags; Everything (also notes and attachment full text); Semantic & Hybrid |
| Default view | Show items as cards or as a table. This is also the view the library opens in. | **Cards**, Table |
| Group by | Show items grouped in the item list. | No grouping, **Year**, Item type, First creator, Publication, Date added |
| Show unread dots | Show a small accent dot on items you have not opened yet. | On |
| Ask before moving to the Trash | Zinc asks before it moves an item, attachment or note to the Trash. When this is off, it asks only for several items at once. `Shift+Delete` never asks. | **On** |

### Locate

| Setting | What it does | Default / options |
| --- | --- | --- |
| OpenURL resolver | Your library's OpenURL address. **Library Lookup** in an item's Locate menu opens it with the item's details. Empty disables Library Lookup. Must be an http or https address. | Empty |
| Locate engines | The search engines in an item's Locate menu, in this order. Each has a switch to enable it and buttons to move it up or down or remove it. Zotero's own list is only read, never changed. | A built-in list |
| Add a Locate engine (button: **Add engine from URL...**) | Adds an engine from the address of an OpenSearch description (an XML file a search site publishes). | |
| Import or reset engines (buttons: **Import from Zotero**, **Restore defaults**) | Import copies the engines from Zotero's data folder (`locate/engines.json`); a same-named engine is replaced. | |

See [Locate engines](locate-engines.md).

### Adding items

| Setting | What it does | Default / options |
| --- | --- | --- |
| Automatically attach associated PDFs when adding items | Find and attach available full-text PDFs when adding items by identifier or importing. | On |
| Automatically tag items with keywords and subject headings | Add tags from keywords and subject headings found in fetched metadata or imported files. | On |

### Graphics & Acceleration

| Setting | What it does | Default / options |
| --- | --- | --- |
| Graphics acceleration | Use the graphics card for PDF pages, [search by meaning](#ai) and reading scanned pages. Choose **CPU only** if your graphics driver is slow or unstable. The window itself always uses the graphics card. | **Auto**, CPU only |
| PDF page rendering | Draw PDF pages on the graphics card. Zinc uses the processor for pages the graphics card cannot draw. | **On** |
| Search by meaning (semantic search) | Run search by meaning on the graphics card (desktop app only). Applies to the next search or index update. | **On** |
| Scanned PDF text recognition (OCR) | Read scanned pages on the graphics card when Zinc uses its downloaded models (desktop app only). Windows and macOS use their own text recognition instead. | **On** |

## Reader

Defaults of the PDF reader, used when a document is opened for the first time. See [Reader](reader.md).

![The Reader section of Settings in the dark theme](../screenshots/settings-reader-dark.png)

| Setting | What it does | Default / options |
| --- | --- | --- |
| Open PDFs with | The app that **Open PDF** and a double-click use. See [Open PDFs in another app](reader.md#open-pdfs-in-another-app). | **Zinc**, Default app, Another app |
| Default zoom | Zoom for a PDF opened for the first time. | **Fit width**, Fit page, 50%, 75%, 100%, 125%, 150%, 200%, 300% |
| Page appearance | How the PDF pages are tinted. In **Dark** mode, embedded photographs and figures preserve their natural colours. | **Follow the app theme** (dark pages in dark mode), Normal, Dark (inverted pages), Sepia |
| Hardware-accelerated PDF rendering | Render PDF vector paths and text on the graphics card, automatically switching to CPU rendering for complex transparency masks or unsupported hardware. | **On** |
| Side panel on open | Outline and thumbnails. | **As I left it**, Always open, Always closed |
| Scroll mode | How the pages are laid out. Change it for one document in the reader's View menu. | **Vertical scrolling**, Horizontal scrolling, Wrapped scrolling |
| Page spreads | Show two pages side by side, like an open book. | **No spreads**, Odd spreads (1-2, 3-4...), Even spreads (1 alone, then 2-3, 4-5...) |
| Text recognition download | Reads the text of [scanned pages](reader.md#scanned-pages). Needed on Linux; Windows and macOS recognise text themselves. Reads Latin-script languages, Greek, Chinese and Japanese. Not in the web version. | **Not installed**; **Download** (about 31 MB) or **Remove** |
| Restore reader defaults (button: **Restore defaults**) | Resets the reader options above. | |

### Reading view

The reflowed article view of a PDF (the **Reading view** button in the reader's toolbar). The font, size, spacing, width and theme can also be changed from the view's own panel.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Open PDFs in the reading view by default | Open the reflowed view instead of the PDF pages. | Off |
| Font | Typeface of the reading text. | **Source Serif 4**, Literata, Georgia, Palatino Linotype, Cambria, Inter, System (the operating system's font), Verdana, or Other installed font… (type its name) |
| Text size | Size of the reading text. | 14, 16, **17**, 18, 20, 22, 24, 28 px (the view's panel allows 12 to 30) |
| Line spacing | Space between lines. | 1.30, 1.45, **1.60**, 1.80, 2.00 |
| Text width | Widest the text column gets. | 520, 600, **680**, 760, 880, 1000 px |
| Reading theme | Background of the reading view. | **Light**, Sepia, Dark (Custom colour, if you set one in the view's panel) |
| Restore reading view defaults (button: **Restore defaults**) | Resets font, size, spacing, width and theme (the open-by-default choice stays). | |

## Read Aloud

The voice and what is read — works in both **PDF view** and **Reading view**. See [Read Aloud](read-aloud.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Voice (menus: provider, language, voice; buttons: **Play sample**, **Ask for voices again**) | The voice that reads to you, using free built-in **System voices** across macOS, Linux (`spd-say` / `espeak-ng`), Windows (SAPI) and Zinc Web (`speechSynthesis`), plus every local or cloud provider set up below. Choose who provides it, then the language, then the voice. | The system voice for your language |
| Speed | How fast the voice reads. | 0.75×, **1×**, 1.25×, 1.5×, 1.75×, 2× (the reader's bar goes from 0.5× to 3×) |
| Displayed equations | Equations on a line of their own. | **Read it**, Say "Equation", Skip |
| Spell chemical formulas | H₂O as "H 2 O". | On |
| Skip citation markers | Leave out [12], (Smith et al., 2020) and superscript numbers. | On |
| Stop at the reference list | Do not read the references. | On |
| Say links as "link" | Instead of reading addresses character by character. | On |
| Pronunciations | Say a word or phrase differently. | None |
| Highlight the sentence, Underline the word, Autoscroll | What the reader shows while reading. Voices that cannot say when each word starts get the line marked instead of the word. Autoscroll keeps the line being read in view (also on the reader's Read Aloud bar). | On |
| OpenAI, Azure Speech, Speechify, Kokoro, OpenAI-compatible server | Switch a provider on, fill in its address, region, model or voices, save its key (kept in the system keychain) and **Test** it. | Off |

## Sync

How to use these is explained in [Sync](sync.md). Rows for the local Zotero source come first, then those for zotero.org.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Zotero library | State of the Zotero data folder this library is kept in step with: status, when it was last read, changes waiting to write, conflicts, and a **Sync now** button. | |
| Write changes into Zotero | Off: Zotero's changes are still read in. On: edits made here are written to Zotero's database, only while Zotero is closed. Turning it on asks you to confirm you have a backup; a backup of `zotero.sqlite` is made before each write session. | Off |
| Zotero data folder | Shows the folder in use. Change it under Files & Storage. | |
| zotero.org account | Paste a zotero.org API key and click **Connect** (or **Replace key**); **Remove key** forgets it. The key is kept in the system's secret store, never in the library. | No key |
| Send changes to zotero.org | Off: zotero.org's changes are read in, nothing is sent. On: edits made here are uploaded. | On |
| Attachment files | Whether the files of attachments follow along. Attachment metadata always syncs. | Off, **Download only**, Download and upload |
| Where attachment files are kept | zotero.org, or your own WebDAV server: address, user name, password, **Save and test**, **Create folder** when the server has no `zotero` folder yet, and **Remove server** to forget the server and its password. The password is kept in the system's secret store. Files of group libraries stay on zotero.org. | **zotero.org**, WebDAV server |
| zotero.org status | Last sync time, changes waiting to send, conflicts, any back-off or error, and a **Sync now** button. | |
| Online-only files | Attachment files that are on zotero.org but not on this computer. Buttons: **Check online-only files**, **Download missing files**. Check before removing files from zotero.org's storage. | |
| Sync automatically | Sync with zotero.org when Zinc starts, shortly after a change made here, and every few minutes. You start the first sync of a library yourself with **Sync now**. See [Syncing automatically](sync.md#syncing-automatically). | On |

## Find Full Text

Settings for the Find Full Text command. See [Find Full Text](find-full-text.md). The same settings are in a dialog from **Find Full Text Settings...** in the Tools menu, which also has **Sign in to Institution...**.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Institution | The library whose subscriptions are used to find PDFs. **Change...** opens a dialog with a search box for your institution, the OpenAthens domain, Shibboleth entityID, library proxy address, and how to sign in (Automatic, In a window here, Link for my own browser). **In a window here** is Windows only; on Linux and macOS the link opens in your own browser. | The built-in default institution |
| Use institutional access | Off: open-access sources only. | On |
| Unpaywall email | Sent to Unpaywall with each lookup, as their terms ask. Stays on your computer. Click **Save** to apply. | Empty |
| Items fetched at once | More is faster but harder on publisher sites. | 1 to 8; **4** |

## Cite

Formatting mode, Quick Copy and citation style defaults. Changes save immediately. See [Citations and bibliographies](citations.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Formatting mode | Which formatter writes your citations and reference lists, as three cards. **Recommended** (citeproc-rs, badge Default) is built into Zinc in Rust, fast, and gives the same result as Zotero for almost every style across Desktop, Word, and browser WASM. **Zotero's formatter** (citeproc-js, optional) is not bundled in Zinc's Apache-2.0 release; click **Download citeproc-js** right below the cards (or **Remove** / **Open Folder**) on Windows, macOS, or Linux to download, SHA-256 verify, and activate the standalone Static Hermes `zinc-citeproc-worker` automatically with zero restart (or supply `zinc-citeproc-worker[.exe]` in `<data_dir>/vendor/` or via `ZN_CITEPROC_WORKER`). There is no citeproc-js download for ARM64 Windows or ARM64 Linux yet. Zinc uses its built-in formatter there. **Quick preview** (Hayagriva, badge Basic) is the fastest but handles fewer style details. **How do these differ?** opens a longer description. Word, the browser connector and the MCP formatting tools use this choice too. With Quick preview, documents (Word, the browser connector and `format_document`) use Recommended, so they still match Zotero's. See [Formatting mode](citations.md#formatting-mode). | **Recommended** |
| Quick Copy style | Citation style for Copy Citation (Ctrl+Shift+A) and Copy Reference (Ctrl+Shift+C). **Browse all styles...** opens the full style picker. | **Vancouver**; other installed styles are listed |
| Language | Locale for citations. Empty uses the style's own. | **Style default**, English (US), English (UK), and others (Deutsch, Francais, Espanol, Italiano, Nederlands, Portugues (Brasil), Svenska, Polski, Russian, Chinese (Simplified), Japanese) |
| Quick Copy output | Preselected in the Create Bibliography dialog. | **Bibliography**, Citations |
| Quick Copy format | Preselected in the Create Bibliography dialog. | **HTML**, Plain text, Rich Text (RTF) |
| Include URLs of paper articles in references | Off, as in Zotero: journal, magazine and newspaper articles that have page numbers leave out their web address and access date. Turn on to print them. Applies to every formatter and to the MCP tools. See [Citations and bibliographies](citations.md). | **Off** |
| Global Citation Manager shortcut | Opens the Citation Manager over any app while Zinc runs. Says so when your desktop does not allow it. On Linux it also shows the command to bind in your desktop's own settings, which works with Zinc closed. See [Cite from any app](citations.md#cite-from-any-app). | **On**, `Ctrl+Alt+K` (`Cmd+Shift+Y` on Mac) |
| Right-edge Citation Manager tab | Keeps a small tab at the right edge of the screen that slides out the Citation Manager over any app. The sidebar closes when you click elsewhere, unless you pin it. See [Keep it at the side of the screen](citations.md#keep-it-at-the-side-of-the-screen). | **Off** |
| Default output format | Format the Citation Manager starts with when Zinc does not know the app you are citing in and you have not used it yet. | **Plain Text**, Rich Citation, Bibliography, LaTeX, Pandoc, Scannable, Citation Key |

## Better BibTeX

Citation keys, Better exports and automatic exports. See [Better BibTeX](better-bibtex.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Citation key formula | Better BibTeX formula for generating keys. Separate alternatives with `\|` or `;`. Checked as you type, with a preview; **Save formula** is enabled for a valid, changed formula; **Revert** restores the saved one. | `auth.lower + shorttitle(3,3) + year` |
| Refresh all citation keys | Regenerate every key that is not pinned from the current formula. Tells you how many keys are out of date. | |
| Transliterate keys to ASCII | Fold accented letters, so Muller gives muller. | On |
| Keys differing only in case are duplicates | Treats keys that differ only by case as the same key. | On |
| Skip words | Comma-separated words the title functions leave out. | BBT's standard list |
| Duplicate postfix | Added to a key that already exists: `%(a)s` gives a, b, c...; `%(A)s` gives A, B, C...; `%(n)s` gives 1, 2, 3.... | `%(a)s` |
| Characters removed from keys | Characters stripped from every key. | `\"#%'(),={}~` |
| Better BibTeX: ASCII output | Write non-ASCII characters as LaTeX commands. | On |
| Better BibLaTeX: ASCII output | Off keeps Unicode characters. | Off |
| Protect capitalisation in titles | Wrap capitalised words in braces so BibTeX keeps their case. | On |
| DOI and URL | Which to keep when an item has both. | **Keep both**, DOI only, URL only |
| Export child notes | Include child notes in `.bib` exports. | Off |
| Export Extra as note | Add the item's Extra text as the `note` field. | Off |
| Copy citation key format | What **Copy Citation Key** puts on the clipboard. | **LaTeX \\cite** (`\cite{key}`), Pandoc (`[@key]`), Citation key (`@key`), BibLaTeX \\autocite, \\textcite, Org-mode (`[[cite:@key]]`), Typst (`@key`) |
| LaTeX cite command | For the LaTeX format: `cite` gives `\cite{key}`. | `cite` |
| Auto-export delay (seconds) | Wait this long after the last change before an on-change export rewrites its file. | 5 |
| Auto-export idle time (seconds) | Quiet time before a when-idle export rewrites its file. | 30 |
| Automatic exports | The list of automatic exports, each with **Export now**, **Two-way sync** (for `.bib` exports) and **Remove**, and a form to add one: format, scope (Whole library or a collection), trigger (**On change** or **When idle**), **Two-way sync** toggle, file path, **Choose folder...**, **Add**. With **Two-way sync** enabled, Zinc writes changes using its loss-minimizing round-trip engine and ingests external `.bib` edits back into the linked collection. | None |

## Export

Defaults for the export dialog. See [Import and export](import-export.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Default export format | Preselected in the Export Items and Export Collection dialogs. | **BibTeX**, BibLaTeX, RIS, CSL JSON, CSV, Zotero RDF, MODS, Better BibTeX, Better BibLaTeX, Better CSL JSON, Better CSL YAML |
| Include notes | Export notes together with the items by default. | Off |

## Shortcuts

Every command of the app with its keyboard shortcut, which you can change. This is Zotero's **Settings > Advanced > Shortcuts**, except that every command can have a shortcut here, not just eight, and changes apply at once (no restart).

- **Change**: press the new keys. A shortcut needs Ctrl or Alt with a key, or a function key (F1 to F12); plain letters, digits and arrows belong to the lists and text fields. Esc cancels. If another command already has those keys, they move to this one and you are told which command lost them.
- **Remove**: the command keeps no shortcut.
- **Reset to ...**: back to the default.
- **Reset all**: every command back to its default.

Commands of plugins are listed under **Plugins**. If a plugin asks for keys that another command already has, its command has no shortcut until you choose one. The same applies when it asks for keys that the reader or your system uses.

Under **Fixed keys** the page also lists the keys of the item list and the sidebar (arrows, Delete, 1–9, F2 ...), which cannot be changed. The defaults follow Zotero; see [Keyboard shortcuts](library.md#keyboard-shortcuts) for the full list. Your choices are stored in `ui-state.json` with the other window preferences.

## Files & Storage

Where the library, Zotero's data and the attachments live. The storage rows are explained in [Attachment storage](zotmoov-storage.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Library location | The database file your library is kept in, with its size. **Show in folder** opens it; **Change...** points Zinc at another library file, taking effect after a restart (the open library is left alone). The `ZN_DB` / `ZN_LIBRARY` environment variables win over this setting. | The default library file (see [Folders](first-run.md#folders)) unless you chose another |
| Zotero data folder | The Zotero library Zinc syncs with and imports from. **Find Zotero** looks in Zotero's settings and the usual places; **Browse...**, a path box, **Validate**, **Use this folder**, **Use automatic**, **Show in folder**. | Found automatically from Zotero's settings |
| Linked attachment base directory | Store linked file paths relative to a folder so they survive a move. Offers conversion of existing linked paths to relative ones and back, with a preview; only the database changes, no file is touched. | **Zotero's setting**, Choose folder..., None |
| Attachment storage location | Where imported files are kept: **Zinc's folder** or **Choose folder...**. With your own folder: subfolder pattern, linked files switch, **Move existing attachments to this folder...** and **Apply ZotMoov defaults**. May suggest a OneDrive `Zotero Library` folder. | Zinc's own folder |
| File and folder names | The names of files, of subfolders for papers and of subfolders for AI notes. Each shows the name that it gives to a paper of your library. Choose another one from the list, or **Own format…** to put the parts together yourself. **Edit as text** shows the template, which can also come from Zotero. See [Names of files and folders](zotmoov-storage.md#names-of-files-and-folders). | Authors, year and title; no subfolder; `AGENTS`, author, year and title |
| Place new files in the storage folder automatically | Files you add, save from the browser, import or fetch go straight to the storage folder. Off: only the Attachment Files commands use it. | On (once a folder is chosen) |
| Move or copy | Move: the file lives in the storage folder. Copy: it stays in the library's storage and a copy is also placed in the storage folder. | **Move**, Copy |
| File types to handle | Only these extensions go to the storage folder. Empty means every type. | Empty (the ZotMoov setup sets pdf, epub, docx, djvu) |
| Name files from their item | Names files `Author - Year - Title.ext`. A second switch makes the attachment title follow the file name. | Off; title follows name: On |
| Tag files in the storage folder | Tags attachments placed in the storage folder. | Off; tag `zotmoov` |
| Folder and file names | Strip diacritics; the text `%U` stands for in subfolder patterns. | Off; `undefined` |
| Delete files with their items | Delete the file when a linked attachment in the storage folder is deleted permanently. A second switch removes folders that become empty. | Off; empty folders removed: On |
| Attach newest file from | The folder (for example Downloads) used by **Attach Newest File**. Switch: ask for the file name first. | None; ask: Off |
| Search index maintenance | **Rebuild** reads the text of all files again; **Index missing files** reads only the files that have no text yet. **Stop** ends it after the current file, and the text read until then stays. Zinc also reads files without text by itself, for example after an import or when the Connector saves a PDF. After **Stop** it does not, until you press one of the two buttons. After a restart it does so again, with the next import or saved PDF. Meanwhile the status bar shows **Indexing…**; click it to come here. | |
| Update feeds automatically | Not available yet. | |

## AI

[AI Chat](ai-chat.md), [tools for other AI apps](mcp.md), and search by meaning (semantic search).

| Setting | What it does | Default / options |
| --- | --- | --- |
| AI Chat | Turns the desktop [AI Chat](ai-chat.md) sidebar on or off. Uses Claude Code, Codex, Antigravity, OpenCode, Oh My Pi or another Agent Client Protocol assistant, which you can install from a list and sign in to from the chat. It can search your whole library and asks before each change made with its tools, except to its own [AI notes](mcp.md#ai-notes) in your own library. The text it reads goes to that assistant's provider. | Off |
| Let other AI apps use your library | Lets AI apps you connected, such as Claude Code, search and change your library. They can do this without Zinc asking you. Off refuses them all at once, also while Zinc is closed; AI Chat, the `zinc` command, citing in Word and your browser keep working. The [AI tools of the Word add-in](mcp.md#word-mcp) follow it too, if the add-in is new enough; the page says so if yours is not. While it is on, the page shows the local HTTP (`http://127.0.0.1:23120/mcp`) and stdio (`zinc-gpui --mcp-stdio`) connection details with one-click **Add** and **Remove** buttons for Claude Desktop, Claude Code, Cursor, Antigravity and Pi, and copyable setup for ChatGPT and Codex. Zinc only updates or removes its own `"zinc"` entry and leaves your other settings untouched. See [MCP for AI agents](mcp.md). | Off for new users. On if you used Zinc before this setting existed |
| Tools from plugins | Who may use the tools that a [plugin](plugins.md#tools-for-ai-agents) brings for assistants, for each plugin: **Offer in AI Chat** (Zinc asks before every use) and **Offer to other AI apps** (Zinc does not ask, so tools that an update adds or changes wait for your **Offer these too**). | Off |
| AI assistant skill | Adds or removes a `SKILL.md` file in `~/.claude/skills/zinc` and `~/.agents/skills/zinc` so AI assistants know how to use `zinc` (even when `zinc` is not on your `PATH`). See [Command line](command-line.md#ai-assistant-skill). | Off until you add it |
| Show AI notes in their own section | The item pane shows the [files in which assistants keep their notes](mcp.md#ai-notes) under **AI notes**. When this is off, files such as `AGENTS.md` and `AGENTS-<name>.md` are shown together with the other attachments. | On |

### Search by meaning (semantic search)

Finds papers by what they are about as well as by the words in them. Compatible with Zotero `#6012` (`bekko-embedding-v1-a8m`, 256-dim int8) — existing Zotero `embeddings.sqlite` indices are imported automatically without re-indexing.

![The AI page of Settings](../screenshots/settings-ai-dark.png)

| Setting | What it does | Default / options |
| --- | --- | --- |
| Search by meaning (semantic search) | Combine keyword matching with local vector similarity to find papers by meaning in the Library, New Tab page, and the Item Pane's **Similar** tab. Turning it off hides Semantic mode while preserving stored vectors on disk so re-enabling resumes immediately. | **On** |
| Include PDF full-text chunks | Embed titles, abstracts, tags, and notes by default (~0.3 MB per 1,000 papers); turn on to also chunk and embed PDF full text. | Off |
| Download Model (button) | Downloads `hotchpotch/bekko-embedding-v1-a8m` (about 202 MB) in the background for search by meaning, using the graphics card on Windows, macOS, and Linux when available and falling back to the processor automatically. | On demand (built-in fast local search works immediately before download) |
| Rebuild Index (button) | Re-embeds new or changed items in the background without blocking the interface. | |

## Integrations

Zotero port compatibility, background service, word processors, browser connectors and the `zinc` command. See [Existing Zotero plugins & tools](zotero-plugins.md), [Word add-in](word.md) and [Adding items](adding-items.md#the-browser-connector). The settings for AI are on the [AI](#ai) page.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Live Zotero Port Status | Shows whether Zinc is currently serving **Zotero HTTP Port (23119)** and **Word Processor Port (23116)** (*Active*, *Port busy* when Zotero holds it, *Starting…* or *Off*). | Live status |
| Use Zotero's HTTP port (23119) | Answer the official Zotero Connector, Better BibTeX tools and Zotero 10 integrations on `127.0.0.1:23119`. Automatically takes over once Zotero closes. | On |
| Enable Zotero 10 Local API (`/api/users/0`) | Serve Zotero 10's Local Web API v3 on port 23119 (and 23120) for Obsidian, `pyzotero`, Raycast and third-party tools. Programs on this computer can read your library through it. A program that wants to change it has to [ask you first](zotero-plugins.md#programs-that-want-to-change-your-library), and the ones you always allow are listed below this setting. When active, shows `http://127.0.0.1:23119/api/users/0/items` with a **Copy URL** button. | On |
| Use Zotero's Word Processor port (23116) | Let the official LibreOffice Zotero plugin and WordCraft insert and refresh citations directly from Zinc on Windows, Linux and macOS. | On |
| When Zinc closes | Choose whether closing the window stops Zinc completely, hands off to a tiny **Background daemon**, or minimizes to the **System tray**. | **Quit completely**, Background daemon, System tray |
| Start background service at login | Automatically start Zinc in the background when you sign in so Zotero plugins work before you open the window. | Off |
| Microsoft Word add-in | Windows only. A Zinc sidebar in Word: search, insert citations and a bibliography (Zotero-compatible). Buttons: **Install Microsoft Word add-in**, then **Reinstall** and **Uninstall**. Staged outside Zinc's versioned app folder (`%LOCALAPPDATA%\zinc-word-addin\`) so Zinc auto-updates succeed even while Word is open. Close Word when first installing, reinstalling, or uninstalling. Also displays live LibreOffice & WordCraft port status. See [Word add-in](word.md). | Installed if you kept the installer's Word component |
| Browser connector (Chrome / Edge / Brave / Vivaldi / Firefox) | Cross-platform native-messaging host **`zinc-host`** (`org.zinc.connector_host`) for the unified **Zinc Web** extension (saves pages with the app closed, opens items via **Open in Zinc** / **Open in Web**, and opens your library in a browser tab). **Install Browser Connector** installs the host and browser manifests; **Reinstall** / **Uninstall** manage it afterwards. From version 0.9.4, **Get Zinc Extension** sets up an unpacked copy that Zinc updates with the app (no zip needed; click **Reload** in the Zinc popup after an update). Keep **Developer mode** on. Bundled in Desktop installers and automatically kept up to date on Desktop startup (preserving custom/unpacked extension IDs). On Windows, Linux and macOS the official Zotero Connector also works over port 23119. See [Adding items](adding-items.md#the-browser-connector). | |
| Notify on startup if connectors are not installed | Shows a non-blocking startup notification when the Microsoft Word add-in or Browser connector is missing, with one-click install buttons, **Integrations Settings**, and **Never ask again**. Turn this back on here if you previously clicked **Never ask again**. | On |
| Command line | Adds or removes the `zinc` command for terminals. See [Command line](command-line.md). | Off until you add it |

## Experimental

Features that work but are not finished. Each is **off by default** and changes nothing until you turn it on; they may change or go away in a later version.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Show notes natively | A note opens at once in a native, read-only view; **Edit** opens it in the usual editor. Text colour is not shown yet. | Off |
| Edit notes natively | With Show notes natively on, **Edit** opens a native editor with a formatting toolbar (bold, italic, lists, headings, colours, links, undo) instead of the usual one. Needs a Zinc build whose GPUI toolkit has the native editor. | Off |
| Enable plugins | Runs installed plugins in a separate process. Install and manage them under [Plugins](#plugins). Takes effect the next time Zinc starts. See [Plugins](plugins.md). | Off |

## System

The core connection, saved interface state and about.

| Setting | What it does | Default / options |
| --- | --- | --- |
| Library core | The core API this window talks to, and whether it is reachable. Set `ZN_URL` (or `ZN_DB` for an in-process core) before starting the app to change it. | |
| Saved interface state | The file where panel sizes, theme and other window choices are kept, with **Show in folder**. | `ui-state.json` |
| Reset pane sizes (button: **Reset**) | Widths of the sidebar, item list and item pane. | |
| Reset the interface (button: **Reset...**) | Back to the default look and layout: panel sizes, theme, font, text size and Settings choices. Asks first. Your library is not touched. | |
| Runtime | The native Zinc build and operating system platform. | |

### Updates

Settings under **Settings > Updates**. See [Updates](updates.md). Auto-updates work on Windows, Linux (AppImage) and macOS (Zinc.app in a writable folder).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Current version | The version and build of this Zinc. | |
| Update channel | Stable receives verified releases; Beta receives early previews of new features. | **Stable**, Beta |
| Check for updates | Status of the last check, with **Check now**. When an update is available, popup toasts and the notification bell tray offer **Download**, a live download progress bar, **Restart to Update**, **Release notes**, and **Ignore for now**. Updates are signed; a download that does not match its signature, size and checksum is never run. | |
| Automatic update check | Look for a new version when Zinc starts and once daily. When off, nothing is requested from the internet unless you press **Check now**. | On |
| Automatic downloads | Download an update in the background as soon as a new version is found. It still installs only when you choose **Restart to Update**. | Off |

## Plugins

Install and manage sandboxed WebAssembly plugins (`zinc:plugin@0.1.0`), WASM web extractors, and optional Zotero site translators. See [Plugins](plugins.md).

| Setting | What it does | Default / options |
| --- | --- | --- |
| Plugin security (**Install Plugin…**, **Manage Plugins…**) | Shows Wasmtime sandbox status, installs a `.znplugin` / `.zplugin` / `.zip` package or folder, or opens the Plugin Manager modal. | Sandbox active |
| Installed plugins (*each plugin*) | Shows the plugin's name, version, verification badge, description and permissions, with an enable/disable switch and two-step **Uninstall**. | Enabled after install |
| WASM web extractors (**Install Extractor Plugin…**) | Displays the active URL capture priority order and lists every installed `.znplugin` implementing `zinc:plugin/web-extractor@0.1.0` with its priority, URL rule count and active status. | None installed |
| Optional Zotero site translators (**Download / Update Translators**, **Open Folder**, **Remove**) | Downloads or refreshes upstream `zotero/translators` (AGPL-3.0, unbundled) into `<data_dir>/translators` and hot-reloads the catalog without restarting Zinc; shows installed count, commit SHA and last sync date. | Not installed |
| Prefer installed Zotero site translators over built-in HTML extractor | When off, Zinc's built-in pure-Rust HTML extractor handles scholarly pages first and uses installed Zotero translators on sparse/bespoke sites. Turn on to let installed site translators run before built-in extraction (still behind dedicated WASM extractors, falling back to Rust if a translator declines). | Off |

A plugin with a settings pane of its own appears as its own section after Plugins.
