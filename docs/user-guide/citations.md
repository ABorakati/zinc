# Citations and bibliographies

Zinc formats citations and bibliographies with the Citation Style Language (CSL) styles that Zotero uses. The default formatter is citeproc-rs, and you can switch to Zotero's own formatter in Settings (see [Formatting mode](#formatting-mode)). You can copy a formatted citation straight from the library (Quick Copy), build a bibliography from selected items or a whole collection, or insert live citations into a Word document with the [Word add-in](word.md).

## Citation styles

Styles are Citation Style Language (`.csl`) files. A handful are built in; the rest come from the Zotero Style Repository (around 10,000 styles) and are downloaded the first time you use them.

Built-in styles: Vancouver, APA 7th edition, Nature, The Lancet, BMJ, American Medical Association 11th edition, Cite Them Right 12th edition (Harvard) and Chicago 18th edition (author-date). The default is Vancouver.

The style picker (opened from **Browse all styles...** in [Settings > Cite](settings.md#cite), or **Choose style...** in the Create Bibliography dialog) lets you:

- search by title, short title or style id;
- filter by format (Any format, Author-date, Numeric, Note, Label, Author) and by field (Medicine, Biology, Psychology, Law and so on);
- tick an option to list installed styles only;
- see a live preview, using your selected items (up to three) or a few items from the library, before you commit to a style.

The list under **Settings > Cite > Citation style** is sorted by name. With the buttons above it you can show only one field of study, group the styles by field of study or citation type, and sort them from Z to A or by the latest update. A style for more than three fields, such as APA or Chicago, is in the group **General**. This works for the installed styles and under **Get More Styles (Online)**.

Choosing a style that is not installed downloads it. Installed styles are kept in a `styles` folder next to your library database. Offline, the picker uses the last cached index of the repository, which is refreshed at most daily. The built-in styles, the current Quick Copy style, and a parent style that other installed styles depend on cannot be removed.

The built-in styles (APA, Chicago, Vancouver, IEEE, OSCOLA, MHRA and about 30 more) are the official versions from the Citation Style Language project, the same files Zotero uses, so they work offline and give the same citations, short notes and "ibid." as Zotero. A style with the same name in your Zotero `styles` folder is used instead of the built-in copy. A style that is written for one language, such as OSCOLA (British English), always uses that language, as in Zotero.

## Formatting mode

Zinc has three formatters that turn a style and your items into citations and reference lists. Choose one in **Settings > Cite > Formatting mode**. Each choice is a card, and the change applies at once and is saved. All three read the same style files.

| Card | Formatter | Badge | What it is |
| --- | --- | --- | --- |
| **Recommended** | citeproc-rs | Default | A rewrite in Rust of citeproc-js, built into Zinc. Fast, and gives the same result as Zotero for almost every style. It works the same on desktop and in the browser. |
| **Zotero's formatter** | citeproc-js (optional) | Optional · Download | The formatter Zotero itself uses, supported as an optional standalone ahead-of-time compiled Static Hermes worker (CPAL-1.0 / AGPL-3.0; not bundled in Zinc's Apache-2.0 release). Click **Download citeproc-js** in **Settings > Cite > Formatting mode** on Windows, macOS, or Linux to download, SHA-256 verify, and activate it automatically with no restart (or place `zinc-citeproc-worker[.exe]` in `<data_dir>/vendor/` or set `ZN_CITEPROC_WORKER`). There is no citeproc-js download for ARM64 Windows or ARM64 Linux yet. Zinc uses its built-in formatter there. |
| **Quick preview** | Hayagriva | Basic | A separate formatter, written for the Typst typesetting system. It is the fastest, but it handles fewer style details. It suits very large libraries. |

Click **How do these differ?** under the cards for the longer description.

**How close to Zotero is each one?**

- **Zotero's formatter (citeproc-js)** is Zotero's own code, compiled ahead of time into a lightweight standalone Lean Static Hermes sidecar (`zinc-citeproc-worker`, `2.7–2.8 MB` on-demand download with zero embedded JavaScript runtime in Zinc, running **4.4–9.6× faster** than the previous embedded Brimstone engine at **3.9× lower peak memory** and within `1.24–1.30×` of V8), so a document goes back and forth with Zotero without its citations changing.
- **Recommended (citeproc-rs)** matched Zotero's own formatter on all 84 citations and reference-list entries we checked in real Word, in six common styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature). Across all 2,867 official styles, 97.8% of 5,728 test citations and reference lists came out exactly as Zotero's formatter makes them. The rest are known mistakes in Zotero's formatter that Recommended does not copy. For exactly what Zotero prints, mistakes included, switch to Zotero's formatter.
- **Quick preview (Hayagriva)** was written independently, so details can differ from Zotero: the letters that tell apart works by the same author in the same year (2020a, 2020b), name parts such as "van" or "de", when "et al." starts, capitals in titles, and punctuation next to quotation marks.

**Where the choice applies.** It sets how Copy Citation, Copy Reference, items dragged out of the window and the live preview in Settings are formatted. Documents in the [Word add-in](word.md), the official LibreOffice Zotero plugin and WordCraft ([Existing Zotero plugins & tools](zotero-plugins.md)), and requests from the browser connector use the same choice, and so does `format_bibliography` over the [MCP server](mcp.md) on stdio. If you pick Quick preview, documents use Recommended instead, so that citations in your documents still match Zotero's. This also applies to `format_document` in the MCP server.

A journal, magazine or newspaper article that has page numbers is cited without its web address and access date, as in Zotero's default. Styles then do not print "[Internet]" or "Available from" after such an article. To print them, turn on **Include URLs of paper articles in references** under Settings > Cite. It is off by default and applies to every formatter and to the MCP tools.

## Quick Copy

Quick Copy puts a formatted reference on the clipboard in one step. Select one or more items in the library, then:

| Action | Shortcut | Result |
| --- | --- | --- |
| Copy Citation | Ctrl+Shift+A | In-text citation(s) for the selection, such as "[1]" or "(Smith, 2023)" |
| Copy Reference | Ctrl+Shift+C | Full reference(s) for the selection, without the number that a numbered style puts before each reference of a list. **Create Bibliography from Items…** keeps the numbers. |

Both actions are also in the item right-click menu. **Copy Reference** is also a button in the item pane and on the cards of the List view. The clipboard receives rich text (HTML) and plain text together, so pasting into Word keeps italics and other formatting, while pasting into a plain-text editor gives clean text. A copied citation carries the same hidden link as a [Rich Citation](#formats), so **Refresh Clipboard** can update it later. A toast confirms what was copied, how many items, and which style was used.

If you select a child note or attachment, it resolves to its parent item. Duplicate items are dropped and the order you selected is kept.

### Quick Copy settings

Open **Settings > Cite**, or use **Citation Style Settings...** in the Tools menu (the wrench button in the toolbar). Changes in Settings > Cite are saved as soon as you make them.

| Setting | What it does |
| --- | --- |
| Quick Copy style | The citation style used by Copy Citation and Copy Reference. **Browse all styles...** opens the full picker. |
| Language | The locale used for citations, for example English (UK). "Style default" uses the style's own locale. |
| Quick Copy output | Whether the Create Bibliography dialog starts on Bibliography or Citations. |
| Quick Copy format | Whether the Create Bibliography dialog starts on HTML, Plain text or Rich Text (RTF). |

The shortcuts and the right-click commands always use the Quick Copy style and language. "Quick Copy output" and "Quick Copy format" only set the starting point of Create Bibliography. These values are stored in `cite-settings.json` next to the library database. See the [settings reference](settings.md#cite) for the full list.

## Cite from any app

The Citation Manager is a small search box that opens over the app you are writing in. It works with Zinc closed. Search, press `Enter` to choose one or more items, then press **Insert** to paste into your document or **Copy** (`Ctrl+Enter`) to put the citation on the clipboard. The box closes itself, and what you copied stays on the clipboard until you copy something else.

The search covers My Library and your group libraries, whatever the main window shows, but not the Trash. Papers of the library that is open come first, and papers of another library show its name. Every word you type must occur in the title, the authors, the year, the citation key or the journal. Accents do not matter.

If Zinc is running, press `Ctrl+Alt+K` (`Cmd+Shift+Y` on Mac), or click **Citation Manager** at the top of the Zinc window. Another click closes it. The arrow beside the button has more:

- **Open with the selected papers** puts the papers you selected in the list into the Citation Manager and copies their citation.
- **Keep at the side of the screen** turns it into a sidebar, see below.
- **Citation Manager settings** opens **Settings > Cite**.

When you open it from Zinc, **Copy** is the main button, because there is usually no document to insert into. From another app it is **Insert**.

In a narrow window the button shows only its symbol. To open it with Zinc closed on Linux, see [A shortcut that works with Zinc closed](#a-shortcut-that-works-with-zinc-closed).

![The Citation Manager with one item chosen: the format and style menus, page, prefix and suffix boxes, and the citation ready to paste](../screenshots/citation-manager-light.png)

### Suggesting the page you are reading

If a paper you add to a citation is open in Zinc's PDF reader, Zinc suggests the page on screen as a small chip beside the **Page / Locator** label in the Citation Manager window, the Citation Manager sidebar, and the Word and LibreOffice citation window. Zinc never inserts a page on its own:

- When the PDF carries printed page labels (such as `iv` or `327`), Zinc suggests that label. Otherwise it suggests the file's page number and labels it clearly as the PDF file page.
- When the same paper is open in more than one place, Zinc follows the active reader tab, the active half of a split view, and the last used window.
- Click the suggestion once, or press `Down` then `Enter` in the **Page / Locator** box, to accept it. Press `Esc` or start typing to dismiss only the suggestion.
- Editing a citation that already has a page keeps that page and shows no suggestion over it.

### Keep it at the side of the screen

Press **Dock** in the Citation Manager, or choose **Keep at the side of the screen** beside its button in Zinc. The shortcut and the button then open the sidebar instead of the window. To have only the tab, turn on **Settings > Cite > Right-edge Citation Manager tab**. A small tab then stays at the right edge of the screen, over every app. Click it to slide out the sidebar, where each item has its own **Insert** and **Copy** buttons.

![The Citation Manager sidebar: format and style menus, a search box, and a list of items with Insert and Copy buttons](../screenshots/citation-manager-sidebar-light.png)

- **It closes by itself** when you click somewhere else, press `Esc`, or insert or copy a citation. The tab stays.
- **To keep it open**, press the pin button at the top. Zinc remembers this. Press it again to unpin.
- **To change its width**, drag its left edge or press the button with two arrows.
- **To have the window again**, choose **Keep at the side of the screen** once more.
- **To remove the tab**, press the **×** at the top of the sidebar.

### Formats

| Format | What you get | Good for |
| --- | --- | --- |
| Plain Text | `(Smith, 2023)` | Anything |
| Rich Citation | The same text with its italics and a hidden link that lets Zinc update it later | Word, LibreOffice, Google Docs, email |
| Bibliography | The full reference | Reference lists |
| LaTeX | `\cite{smith2023}` | LaTeX editors |
| Pandoc | `[@smith2023]` | Obsidian and other Markdown editors |
| Scannable | `{Smith, 2023 #smith2023}` | Manuscripts you scan later |
| Citation Key | `smith2023,patel2023` | Typing your own `\cite` command |

Rich Citation and Bibliography put formatted and plain text on the clipboard together. Word processors take the formatted text, and plain-text editors take the plain text. Obsidian turns a pasted rich citation into a Markdown link such as `[(Smith, 2023)](#zn-cite:v1:smith2023)`.

On Windows, macOS and Linux with X11, Zinc starts with the format that suits the app you came from: Pandoc for Markdown editors, LaTeX for LaTeX editors, and Rich Citation for word processors, mail and browsers. If you change it, Zinc remembers your choice for that app.

On Linux with Wayland, apps cannot see which app you came from, so Zinc starts with the format you used last. Change it in the **Format** menu, with `Tab`, or with `Alt+1` to `Alt+7` (`Option+1` to `Option+7` on Mac).

### Citation style

Plain Text, Rich Citation and Bibliography follow a citation style. Choose it in the **Style** menu, or press `Alt+S` (`Option+S` on Mac), type a part of its name and press `Enter`. The menu shows the last three styles you used first, then all styles on this computer. **Get more styles…** finds the others online.

The style applies to this citation and all later ones, and to **Copy Reference** in Zinc. Word and LibreOffice documents keep their own style.

LaTeX, Pandoc, Scannable and Citation Key need no style. Citation Key has no page, prefix or suffix either.

### What it remembers

Zinc remembers the format, the style, the chosen tab, the pin, whether it is a window or a sidebar, and the size and place of the window, also after a restart. On Linux with Wayland, apps cannot choose the place of a window, so only its size comes back. The papers you chose and their pages are not kept.

### Refresh copied citations

To renumber or restyle citations in a document, select all of it, copy it, open the Citation Manager and press **Refresh Clipboard**. Then paste over the selection. This also works with Zinc closed. On GNOME, install `wl-clipboard` first; on X11, install `xclip`. Without them Zinc sees only the plain text.

### A shortcut that works with Zinc closed

Some Linux desktops, COSMIC among them, do not let apps set shortcuts that work in other apps. **Settings > Cite > Global Citation Manager shortcut** says so when that is the case. You can add the shortcut to the desktop yourself, and it then works whether or not Zinc is running:

1. In **Settings > Cite**, press **Copy command** under **Global Citation Manager shortcut**. The command is the location of Zinc followed by `--cite-picker`.
2. Add a custom shortcut in your desktop's settings and paste the command:
   - **COSMIC:** Settings > Input devices > Keyboard > Keyboard shortcuts > Custom shortcuts.
   - **GNOME:** Settings > Keyboard > View and Customize Shortcuts > Custom Shortcuts.
   - **KDE Plasma:** System Settings > Keyboard > Shortcuts > Add New > Command or Script.
   - **Sway:** add `bindsym Ctrl+Alt+k exec <command>` to `~/.config/sway/config`.

If you move the Zinc AppImage, copy the command again.

## Create a bibliography

You can build a bibliography from items or from a whole collection:

- Select items, right-click and choose **Create Bibliography from Items...**.
- Right-click a collection in the sidebar and choose **Create Bibliography from Collection...**.

The dialog shows a live preview and has these controls:

- **Choose style...** switches style for this bibliography only (it does not change your Quick Copy style).
- **Output mode**: Bibliography (full entries) or Citations (in-text citations).
- **Output format**: HTML, Plain text or Rich Text (RTF).
- **Language**: the locale, or Style default.
- **Save as .html / .txt / .rtf...** writes the result to a folder you pick (the file is named `bibliography.<ext>`, or `citations.<ext>` in Citations mode).
- **Copy to Clipboard** copies the HTML and plain-text versions.

## Citing in Word

For live citations that you can edit and refresh in Microsoft Word on Windows, use the Word add-in rather than copy and paste. It inserts citations as fields, keeps a bibliography up to date, and has its own style picker. See [Word add-in](word.md).

In **LibreOffice Writer** (via the official Zotero LibreOffice plugin) and **WordCraft** on Windows, Linux and macOS, Zinc opens a standalone floating citation picker directly over your document—see [Existing Zotero plugins & tools](zotero-plugins.md#libreoffice-writer-and-wordcraft).

![Floating Add Citation picker over WordCraft with two selected citations and locator, prefix, suffix and suppress-author options](../screenshots/citation-picker-expanded.png)

## Citing in Obsidian and other Markdown notes

Zinc can keep the citations in a folder of Markdown notes, such as an Obsidian vault, up to date inside the notes. You need no Obsidian plugin.

1. Open **Tools > Scan Document Citations (RTF / Markdown)...**, choose the citation style and click **Add Folder...** under **Note folders**. Nothing is watched until you do this. Folders inside the one you choose are included.
2. Cite as you write. Zinc understands two forms:
   - A **rich citation** pasted from Zinc's citation picker. It arrives as a link, `[(Smith, 2024)](#zn-cite:v1:...)`. Zinc keeps the visible text correct, for example when you change the style, correct the item, or add a citation before it in a numbered style. Pick the same style in the picker as the note uses.
   - A **Pandoc citation**, `[@smith2024, p. 12]`. Zinc never changes it, but lists its source.
3. Put `{{BIBLIOGRAPHY}}` on a line of its own where the reference list should go. Zinc replaces it with the list once the note has a citation.

About five seconds after you stop typing, the note is up to date. This goes on after you close the Zinc window. It stops when you quit Zinc. After a restart of the computer it goes on once Zinc is open, or right away with **Settings > Integrations > Start background service at login**.

The list stands between two comments, `<!-- ZINC_BIBLIOGRAPHY -->` and `<!-- /ZINC_BIBLIOGRAPHY ... -->`, which Obsidian does not show in reading view. Do not write between them: if you change the list by hand, Zinc leaves it alone from then on and says so under **Note folders**. To get a fresh list, delete it with both comments and type `{{BIBLIOGRAPHY}}` again. The placeholder also works inside a callout.

Zinc changes only citation text that it wrote itself. To know its own text, it adds a six-digit number to the link, `#zn-cite:123456:v1:...`. What this means for you:

- **You reword a citation:** your words stay from then on, and **Note folders** says so. The source stays in the reference list. To give the citation back to Zinc, delete it and cite again. Changing only spaces does not count as rewording.
- **You make a whole citation bold or italic:** it stays that way and is still kept up to date. Bold or italic on only a part of it counts as rewording.
- **You paste a citation in another style than the note's:** Zinc leaves it alone and says so. Cite again with the note's style, or change the style of the note.
- **You type exactly what Zinc would write:** Zinc cannot tell it from its own text and keeps it up to date. About one reworded citation in a million also passes as Zinc's by chance. The note as it was is then in the folder of originals below.

To use another style in one note, name it in the note's properties:

```yaml
---
zinc-style: vancouver
---
```

Pandoc's `csl: vancouver.csl` works too. The style must be installed in Zinc.

What Zinc leaves alone:

- Notes with no rich citation and no reference list.
- Code, math, properties, comments, `[[wikilinks]]` and `![[embeds]]`.
- Hidden folders (`.obsidian`, `.trash`, `.git`), linked folders, notes over 4 MB, and cloud files that are not on this computer.
- Citations whose item is not in your library. Their text stays, and **Note folders** names them.
- Everything after a `%%` comment, a `$$` block or a `---` property list that is never closed.
- Citations whose text holds code, tags, unescaped brackets or several lines.
- Citations in a table row that is indented by four spaces or more. Some programs read such a line as code.
- A note that changed while Zinc was working on it, or that another program keeps open for writing. Zinc tries again later.
- Notes on a drive that cannot swap two files in one step, such as some network and USB drives, and files with more than one name (hard links). **Note folders** names them.

Before Zinc changes a note, it saves the note as it was in its own data folder:

- **Windows:** `%LOCALAPPDATA%\zotero-next\note-originals`
- **macOS:** `~/Library/Application Support/zotero-next/note-originals`
- **Linux:** `~/.local/share/zotero-next/note-originals`

A note never leaves the drive it is on. When your notes are on another drive than this folder, or in an encrypted folder, Zinc keeps the copies in a hidden folder named `.zinc` at the top of the note folder, or beside a single watched file. If Zinc cannot make that folder, it does not change the note. A sync service copies the `.zinc` folder along with your notes.

Copies are removed after 30 days, or sooner when they take more than 200 MB together. This goes on after you stop watching a folder.

Some seconds after an update, Zinc reads the note back. If another program has put a different text there meanwhile, for example a sync service an older version, Zinc leaves that text alone. It keeps the text from before with the copies, with "unsaved" in its name, and says so under **Note folders**.

Text that another program saves at the very moment Zinc updates a note goes back into the note. If the note has a newer text by then, Zinc keeps the older one with the copies, with "unsaved" in its name, and says so under **Note folders**. Zinc never deletes these files: that is up to you. If they take more than 200 MB, Zinc updates no notes, documents or cited copies until you delete some. The status bar of the main window then says **Citations not updated**.

A single Markdown file can be watched too: choose it in the same window, click **Watch on Save** and switch **Safe Copy** to **In-Place**. It is then also refreshed while the Zinc window is closed. Files you watched before Zinc could do this are refreshed only while the window is open. Choose **Also While Closed** beside a file to change that.

## Dragging items out of the app

You can drag items (one or several) from the item list, in both the card view and the table view: hold the left mouse button and move the pointer a few pixels.

- **Onto a collection** in the sidebar: the items are added to that collection.
- **Out of the window**, into Word, a browser text box, an email or any app that accepts dropped text: the drop inserts a formatted reference, as in Zotero. The text comes from Quick Copy (its style or export format, language, and HTML or plain text). By default the drop is a bibliography entry; hold **Shift** as the pointer leaves the window to drop an in-text citation instead. Hold **Alt** when you start the drag to go straight to the outside drag.
- The text is prepared while you drag. For a very large selection it may not be ready in time; if you release the button first, or the system drag cannot start, the text is put on the clipboard instead and a message says so. Paste it with Ctrl+V.

Dragging out of the window is Windows only. On Linux and macOS you can still drag items onto a collection; use Quick Copy to put a reference on the clipboard. To see why a drag fell back to the clipboard, start the app with `ZN_DRAG_DEBUG=1` and look in the [log](logs-and-reports.md).

For live, editable citations, use the [Word add-in](word.md) instead of dropped text.

## Citation keys and LaTeX

If you write in LaTeX or Markdown, Better BibTeX gives each item a stable citation key and can copy `\cite{...}` commands. See [Better BibTeX](better-bibtex.md). To get references into other tools as files, see [Import and export](import-export.md).

## For developers

The same formatting is available over the local HTTP API (`/api/cite/...`) and through the [MCP server](mcp.md). See [HTTP API](../developer-guide/http-api.md) for the citation endpoints.
