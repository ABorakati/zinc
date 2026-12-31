# Word add-in

The Zinc Word add-in is Windows only. It lets you cite from your library while you write in Microsoft Word. It adds a **Zinc** tab to the ribbon and a sidebar where you search your library, insert citations, and build and refresh a bibliography. Citations are stored in the document as Zotero-compatible fields, so a document written with Zotero's own Word plug-in can be opened and refreshed with this one, and the other way round.

The add-in reads your library file directly, in read-only mode, so searching your library works whether or not the Zinc app is open. Citations are formatted by Zinc's citation engine, and Zinc does not have to be open for that: when Zinc is closed, the add-in starts the engine in the background. No window opens, and the engine stops by itself after 15 minutes without use. (If the installed Zinc is older than the add-in, its engine keeps running until you open Zinc.) The Zinc app itself opens only when you click **Open in Zinc** on a cited item (see [Open in Zinc](#open-in-zinc)).

If the engine does not answer within 15 seconds, the sidebar says so and nothing in your document changes. Check that Zinc opens normally, then try again.

**Other word processors:** For **LibreOffice Writer** (via the official LibreOffice Zotero plugin) and **WordCraft**, Zinc listens on Zotero's standard word-processor port (`23116`) on Windows, Linux and macOS — see [Existing Zotero plugins & tools](zotero-plugins.md#libreoffice-writer-and-wordcraft). The dedicated Zinc sidebar add-in described on this page is for Microsoft Word on Windows.

## Installing

There are two ways to install the add-in. Both install it for your Windows user only, with no administrator rights, and neither changes any machine-wide setting.

**With the Zinc installer.** The installer has an optional component, **Word add-in**, which is ticked by default. Leave it ticked and the add-in is staged into an external versioned folder under `%LOCALAPPDATA%\zinc-word-addin\` outside Zinc's app folder and registered for your user. Because it lives outside the application directory, Zinc auto-updates apply cleanly even while Word documents are open. Untick it to skip. Close Word when first installing, reinstalling, or uninstalling the add-in itself.

**From the app.** Go to **Settings > Integrations** (see [Settings reference](settings.md#integrations)), find **Microsoft Word add-in** under Word processors and click **Install Microsoft Word add-in**. The row then shows **Installed** with **Reinstall** and **Uninstall** buttons. Close Word before installing, reinstalling, or removing the add-in; the row reminds you. When it finishes you are told to open Word and look for the **Zinc** tab.

Uninstalling the app removes the add-in too. Your library and documents are never touched.

## The ribbon tab

The **Zinc** tab has a **Citations** group with four buttons:

| Button | What it does |
| --- | --- |
| **Sidebar** | Shows or hides the Zinc sidebar (docked on the right, 400 pixels wide) |
| **Add/Edit Citation** | Opens the sidebar with the search box focused, ready to insert a citation at the cursor |
| **Bibliography** | Inserts or updates the bibliography |
| **Refresh** | Re-formats every citation and the bibliography |

## The sidebar

The top of the sidebar shows the current document and its citation style (for a new document it says "new document" and the default style). The gear button opens settings.

### Insert a citation

1. Put the cursor where the citation should go.
2. Type in the search box: title, author, year or DOI. With nothing typed it lists recently added items.
3. Click a result to cite it at the cursor straight away.

To cite several items together in one citation, tick the checkbox beside each result (or press Shift+Enter on the highlighted result). They collect in a tray under the list. Each tray entry has a **Page, prefix, suffix...** section where you can set:

- **Locator** and its **Type** (page, chapter, section, paragraph, figure, table, volume, line, note, verse);
- **Prefix** and **Suffix** text;
- **Omit author**.

Then click **Insert citation** (it counts the items, for example "Insert citation (3 items)"), or press Ctrl+Enter in the search box. **Clear** empties the tray. Use the arrow keys to move through results, Enter to cite, and Esc to clear the search.

After each insertion Zinc re-formats what the new citation changes (numbering, "ibid.", and the letters that tell apart works by the same author in the same year), and the add-in reports a summary such as "N citation(s), M updated".

### Edit a citation you have already inserted

Put the cursor inside a citation. A **Cited here** card appears in the sidebar showing each cited item, whether it is in the library, in the trash or not in the library (an embedded copy is used), its locator and prefix or suffix, and its abstract. The card offers:

- **Edit citation**: loads the citation's items into the tray; change them and click **Update citation** (or **Cancel edit**);
- **Split**: turns a multi-item citation into one citation per item (**Refresh** joins touching citations again);
- **Delete**: removes the citation. There is no prompt; Ctrl+Z in Word undoes it;
- per item, **Open in Zinc** (see below), **DOI** (opens doi.org) and **Fetch abstract** when none is on record.

### Open in Zinc

**Open in Zinc** brings Zinc's window to the front and shows the cited item:

- If the item has a PDF, Zinc opens it in its reader. If there is no PDF, it opens the EPUB, and if there is no EPUB, the web snapshot.
- If the item has no file, Zinc shows the item in the **Library** tab: selected and scrolled into view. When the item is not in the view you had open, Zinc switches to **My Library** first and clears the search box, the tag filter and full-text mode.
- If Zinc is closed, or only its background engine is running, the add-in opens Zinc on the library the add-in uses and then shows the item. If Zinc is not ready within 30 seconds, the sidebar says so.

If you typed into a citation by hand, editing it warns you first, because editing replaces your changes.

### The citation popup

![The citation popup under citation (2) in Word: the reference, Open in Zinc, DOI, Edit citation and Delete citation](../screenshots/word-citation-popup.png)

When the cursor rests inside a citation and Word is the active window, a small popup appears beside it showing the full reference, with **Open in Zinc** (for an item in your library), **DOI** (when the item has one), **Edit citation** (opens the sidebar on that citation) and **Delete citation**. Esc closes it, and it stays closed until the cursor leaves that citation. To switch the popup off, set `citationPopup` to `false` in the add-in's `settings.json` (see below).

### Bibliography

- **Insert bibliography** inserts a bibliography at the cursor if the document has none; if there is one, it updates it.
- **Edit bibliography** lets you exclude an entry, change its text (use `<i>...</i>` for italics and `<b>...</b>` for bold), or add an item the text does not cite (search for it in the box). Choose **Save**, or **Revert all** to undo the changes. This is stored in the bibliography field, as Zotero does. It needs a bibliography to exist first.
- **Hand-edited reference lists:** if you type into the reference list or delete an entry directly in Word (or a reviewer leaves a tracked insertion inside it), Zinc asks once on the next insert or refresh whether to keep your edited list or replace it with the formatted list. If you choose to keep it, Zinc leaves your list alone on later inserts until you click **Refresh all**, which asks again. Formatting-only changes inside the reference list (such as changing a font or making text italic without changing the words) are not noticed and may be overwritten when the list updates.

### Refresh

**Refresh all** re-reads every field, picks up edits you have made to the items in your library, joins adjacent citations, and rewrites what changed. If some citations were edited by hand, it asks once whether to keep your edits (they are then left alone by later refreshes) or replace them with the formatted citation. In that question, **OK** replaces your edits, and **Cancel** or **Esc** keeps them. A summary reports citations updated, items not found, citations merged and hand-edited citations left alone. Refresh also lists citations whose data is damaged, and can show you the first one.

## Document preferences

Click the gear button. The settings panel has three parts.

**Citation style**

- **Search styles**: type to find a style (for example vancouver, nature, apa) and click one to apply it to this document. Styles not yet installed download on first use. The chosen style also becomes the default for new documents.
- **Language**: the locale, or "Style default".
- **Note styles use**: Footnotes or Endnotes. This only matters for note styles; existing citations move to match.
- **Automatically update citations**: with this off, a new or edited citation is formatted on its own and shows a dashed underline, and you use **Refresh all** to update the rest. See [Delayed updates](#delayed-updates).

Switching between an in-text style and a note style moves citations between the text and footnotes. When the style or note type changes, a citation in a footnote or endnote that also holds your own text stays there, and Zinc tells you how many stayed.

**Library**

- Shows the library file being read, the item count, and that it is read-only.
- **Database path (optional override)**: point the add-in at a different library file. By default it uses the same library as the app.
- **zotero.org user id (for citation links)**: used for the links stored in citations. Leave it empty for a local library.
- **Save** applies both fields.

**Document**

- **Unlink citations...** turns every citation and the bibliography into plain text. The text stays, but it can no longer be refreshed or edited. A confirmation appears first; Ctrl+Z in Word undoes it. Do this on a copy when you are ready to send a final manuscript to someone who should not see the fields.

### Add-in settings file

The add-in keeps `settings.json` in its own settings folder under `%APPDATA%`. Besides the library path, user id and default style that the panel writes, you can set `citationPopup` (`false` turns the popup off), `citeEngine` (see [Formatting engine](#formatting-engine)), and the MCP keys described in [MCP for AI agents](mcp.md). A small log for diagnosing load problems is in the add-in’s cache folder under `%LOCALAPPDATA%` (`addin.log`).

## Using an AI agent with Word

The add-in includes an MCP server so an agent can list, insert and edit citations in the open document. It is protected by a token and follows **Settings > AI > Let other AI apps use your library** in Zinc. See [MCP for AI agents](mcp.md).

## Formatting engine

Zinc formats the citations and the bibliography in your document with the formatter chosen in **Settings > Cite > Formatting mode** in the app (see [Formatting mode](citations.md#formatting-mode)). The default is **Recommended** (citeproc-rs, a fast rewrite in Rust of Zotero's formatter). Choose **Zotero's formatter** (citeproc-js) to use the formatter Zotero itself uses. If you choose **Quick preview**, documents use Recommended instead, so that citations in your documents match Zotero's.

Fields stay Zotero's, so a document goes back and forth with Zotero's own Word plug-in. With Zotero's formatter the citations do not change when you move between the two. In real Word, with both Recommended and Zotero's formatter, all 84 citations and reference-list entries we checked, in six styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature), came out exactly as Zotero's own formatter writes them. Across all 2,867 official styles, 97.8% of 5,728 test citations and reference lists match Zotero's formatter exactly, and the rest are known mistakes in Zotero's formatter that Recommended does not copy. For exactly what Zotero prints, mistakes included, switch to Zotero's formatter in the app.

To make Word use one formatter whatever the app is set to, put `"citeEngine": "citeproc-js"` or `"citeEngine": "citeproc-rs"` in the add-in's `settings.json`. Leave it out to follow the app.

## Speed

These times are the total wall-clock time in a **visible** Microsoft Word window (version 16.0.20625) on one Windows 11 computer, using a 200-citation document with 120 items and comparing **Zotero 10.0.11's own Word plug-in** against **Zinc 0.9.3** (installed release builds, default `citeproc-rs` formatter). Insert times count from confirming the chosen paper until both the citation and bibliography finish updating. Your times will differ with your computer and document.

| Style | Action | Zotero 10.0.11 | Zinc 0.9.3 |
| --- | --- | --- | --- |
| APA | Refresh all (200 citations) | 11.4 s (9.9 to 16.3) | 1.2 s (0.75 to 1.66) |
| APA | Insert bibliography (120 references) | 10.9 s (8.7 to 11.3) | 2.0 s (1.79 to 2.25) |
| APA → Vancouver | Change style (all 200 citations) | 15.6 s | 1.6 s (1.28 to 1.97) |
| Vancouver → APA | Change style (all 200 citations) | 31.5 s | 1.6 s (1.63 to 1.64) |
| APA | Insert one citation (first after opening) | 5.6 s | 1.7 s |
| APA | Insert one citation (warm) | 2.3 s (2.20 to 2.38) | 1.3 s (1.24 to 1.35) |
| Vancouver | Insert one citation at the start (renumbers all 200) | 28.7 s (29.8 s first) | 2.9 s (2.92 to 2.98) |
| Vancouver | Insert one citation at the end (warm) | 2.8 s (5.7 s first) | 0.8 s (0.99 s first) |

With `citeproc-rs`, Zinc's own formatting is a tiny fraction of this: 0.06 seconds for a 200-citation APA refresh, against 5.9 seconds with Zotero's `citeproc-js` formatter (during both style changes above, Zotero popped up its *"Updating citations in this document is taking a long time"* prompt). Zinc reads document citations in bulk, keeps the formatter session warm per document, and updates only the changed portion of the reference list. Documents with Track Changes on and 50 tracked edits take about 2 to 3 seconds (down from 12 to 25 seconds before), falling back to the slower per-citation check only when the reference list or a citation being rewritten holds tracked changes of its own (or many citations are deleted or renumbered across tracked text). If updates still get in your way on very long documents, turn off [automatic updates](#delayed-updates) while you write. A numbered style such as Vancouver is slowest when you insert a citation near the start, because every later citation is renumbered and Word rewrites each one.

## Delayed updates

Updating a long document takes time. The sidebar setting **Automatically update citations** (in the gear panel, on by default) works as in Zotero, and applies to the document you have open:

- **On.** Zinc updates the citations and the bibliography after every change.
- **Off.** A new or edited citation is formatted on its own and shows a dashed underline. The other citations and the bibliography stay as they were until you click **Refresh all**. The first time this happens in an up-to-date document, Zinc writes a notice into the bibliography: "Bibliography is not up to date. Click Refresh in Zinc to update it." When you turn the setting off, a message says: "Automatic updates are off: new or edited citations show a dashed underline until you click Refresh all."

When an automatic update takes longer than 15 seconds, the sidebar shows a **Slow citation updates** card: "Updating citations in this document is taking a long time. Turn off automatic citation updates for this document?" Click **Yes** to turn them off for this document, **No** to keep them on, or **Don't ask again** to stop the prompt for this document. You can change the setting later in the gear panel.

## Tables and Track Changes

- **Tables.** Citations inside tables work. The add-in finds them in document order (body text, table cells, the text after the table, then the bibliography), numbers them correctly and fills the bibliography. Clicking **Refresh all** again gives the same result.
- **Track Changes on.** A citation you insert shows as one tracked insertion, and adding citations stays fast even in documents with tracked edits. A refresh does not add the hidden citation data to the tracked changes (checked for citations in footnotes and in table cells). A citation whose deletion is tracked no longer counts when Zinc numbers the others, and renumbering a citation that someone else inserted with Track Changes on keeps their tracked insertion, author and date.
- **Track Changes locked.** If you lock tracking (**Review > Track Changes > Lock Tracking**), Zinc cannot switch Track Changes off while it updates citations, and updating with tracking on would damage the citation fields. So it changes no citation, and the sidebar shows "Track Changes locked: citations can't be changed". Unlock tracking (it needs the password) or work on a copy without the lock.

## Things to know

- **Compatibility.** Fields are Zotero's (`ZOTERO_ITEM` and bibliography fields). Not implemented: storing citations as bookmarks (an existing preference is preserved as it is) and journal abbreviations.
- **Same item, different library.** A citation can carry an embedded copy of an item. If the item is no longer in your library, the card says "Not in library" and the citation still formats from the embedded copy.
- **Problems.** See [Troubleshooting](troubleshooting.md) and [Logs and reports](logs-and-reports.md). If the tab does not appear after installing, close all Word windows completely and start Word again, because Word reads add-in registrations only at startup.
