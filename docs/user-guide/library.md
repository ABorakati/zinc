# Library basics

The main window has three panes: the sidebar on the left (library views, saved searches, collections and tags), the item list in the middle, and the item pane on the right. The two side panes can be hidden from the top bar or from **Settings > General** ("Show the sidebar", "Show the item pane"). Under **Settings > Appearance > [Sidebars](settings.md#sidebars)** you can also choose the order of the sidebar's groups.

![The library in the List view: sidebar, item list grouped by year, and the item pane](../screenshots/library-cards-light.png)

## The item list

The toolbar above the list has a search box, a view switch (**List** and **Classic**), a tools menu (the wrench icon) and the **Add** button. When the list is narrow, the **List** and **Classic** buttons show only their icons, and when it is narrower still, **Add** does too. The search box keeps a minimum width.

### List and Classic views

| View | What it shows |
|---|---|
| **List** | One **Folio Split** card per item with variable per-item height (no blank rows when abstracts, DOIs or tags are absent): title, coloured tag badges, creators, venue/publication, aligned tabular publication year, an optional PDF page-1 thumbnail or website icon, and always-visible action buttons (**Open PDF** or **Find PDF**, **Open webpage**, **Copy Reference**, **Quick Copy**, note count, and paperclip count). The paperclip count is the number of attachments beyond the one the open button uses; click it to list them. |
| **Classic** | A table, one row per item, with sortable columns. |

Choose the view the library opens in under **Settings > General > Default view** (the setting calls the two views "Cards" and "Table").

![The Classic table view](../screenshots/classic-table-dark.png)

### Folio Split cards and thumbnails

In the **List** (Cards) view, every card uses the **Folio Split** layout:

- **Variable per-item heights**: each card measures only the rows it actually renders, so items without abstracts, DOIs or tags never leave empty gaps.
- **Responsive 4-tier reflow**: cards adapt cleanly to the width of the item list pane (before UI scaling):
  - **Narrow** (<540 px): title and metadata sit beside the preview tile; the publication year, status chips and action buttons move into a clean footer row below the card body.
  - **Medium** (540–719 px): the mark row (chips, star, tabular year) and icon-only action buttons sit in a variable-width right action rail.
  - **Wide** (720–879 px): right rail with the primary action (**Open PDF** / **Find PDF**) labelled.
  - **Spacious** (≥880 px): right rail with every enabled action button labelled.
- **Always-visible controls & tabular years**: enabled buttons and marks stay visible at rest (no hover-only surprises), and publication years use aligned tabular figures so columns of dates line up cleanly down the list.
- **Card thumbnails & frameless website icons**: on the right of each card, Zinc shows a lazy-loaded **PDF page-1 thumbnail** when the item has a PDF (double-click it, or the card, to open the PDF), or a **frameless website/publisher favicon** when the item has a web URL (double-click it to open the webpage). Thumbnails and favicons are pre-warmed in the background when items are added — including browser tab favicons forwarded automatically when you save a page with the Zinc Web extension.

**Customising cards.** In the List view, click the **Customise List View** icon at the right of the sort bar (or choose **Tools > Customise List View**). A small panel opens beside the list, never on it, and stays open, so you can try several options and watch the list change. Click outside or press Esc to close it. The same options are in **Settings > Layout**. You can choose:

- **Card density**: **Comfortable** or **Compact**.
- **Right-side preview** (tile mode): **PDF & Site** (`PDF + Website`), **PDF only**, or **Off**.
- **Files and notes of a paper**: **By date** (the default, the oldest one first) or **By title**. This is the order in the List and Classic views and in the item pane, for the attachments and for the notes. In the list, the attachments always come before the notes.
- **Fetch website favicons** (`card_fetch_site_icons`): on by default; turn off if you do not want Zinc to fetch favicons from websites in your library.
- **Fields**: toggle the star button, tag badges, venue/publication, abstract snippet, DOI, citation key, item type & attachment icons, unread dots, and selection checkboxes. When any item is selected, clicking the box at the top of the list deselects everything first.
- **More fields**: volume, issue, pages, series, place, ISBN, call number and more. What you choose appears in a line of its own on the card, for example "Volume 12 · Pages 3-9". Fields that plugins add are listed too, under **From plugins**.
- **Action buttons**: choose which ones a card has (**Open / Find PDF**, **Open webpage**, **Copy Reference**, **Quick Copy**).

**Reset Defaults** restores the defaults.

**Customising columns.** In the Classic view, click the **Customise Classic View** icon at the right of the sort bar (or choose **Tools > Customise Classic View**, or right-click a column header). The panel stays open beside the list while you choose. There you can also show or hide the selection checkboxes. You can choose Creator, Year, Publication, Item Type, Citation Key, DOI, Tags, Publisher, Language, Extra, Date Added, Date Modified, Attachments and Notes, and under **More fields** also Date, Journal Abbreviation, Volume, Issue, Pages, Number, Edition, Series, Section, Place, Short Title, ISBN, ISSN, PMID, PMCID, URL, Accessed, Library Catalog, Call Number, Archive, Archive Location and Rights. The title is always there. The Attachments column shows an icon with the number of attachments. The default columns are Title, Creator, Year, Publication, Date Added and Attachments.

### A check box for a status tag

Many people use tags for the status of a paper, for example `/unread` or `/important`. Zinc can show such a tag as a column with a check box. A check mark means that the paper has the tag. For Zinc, a status tag is a normal tag: you decide which tags you use in this way.

1. Click the **Customise Classic View** icon, or right-click a column header, and choose **Add a Column for a Status Tag…**.
2. Type a title for the column. If you leave it empty, Zinc makes one from the tag: for `/to-be-read` it is "To be read".
3. Choose one of the existing tags, or type a new one. The list shows the tags that contain what you type.

A click on the check box adds the tag to the paper or removes it. If several papers are selected, a click on one of them changes all of them. `Ctrl+Z` takes the change back. A click on the header sorts the list: the papers with the tag come first.

You can add several of these columns. To change or remove one, right-click its header and choose the entry **Edit** with its title, or click the pencil beside it in the panel. If you remove the column, the papers keep the tag.

In the **List** view, the same check boxes can be on the cards: choose **Add a Check Box for a Status Tag…** in **Customise List View**. The check boxes come first in the line of the extra fields. A tag that you added in one view is offered in the other one too.

The columns are part of the settings of this computer. The tags themselves are normal tags: they sync, and Zotero shows them too. If you rename a tag, its column follows, unless papers of another library still have the old name.

### Columns of plugins

Plugins can add columns of their own, for example with a rating or a number of citations. The panel lists them under **From plugins**, and the menu of the column headers under **Plugin Columns**. They are hidden until you choose them, and you can move and resize them like the other columns. A click on the header sorts the list if the plugin allows it. When the list is grouped by first author or by whether an item has a PDF, these columns do not sort inside the groups.

### Grouping and sorting

The bar under the toolbar controls both:

- **Group**: None, Year, Item type, Publication, First author, Date added, Date modified, Has PDF, Language or Publisher. The default is Year. Each group gets a collapsible header with a count.
- **Sort**: up to four levels. Click a level chip to pick its field, click the arrow or "A-Z" part to reverse it, and use **Add level** for a tie-breaker. When the list is grouped, the first level is the grouping field and cannot be removed. You can also sort by every other field that you have chosen to see, also by those of plugins.

The status bar at the bottom of the window shows the item count and how many items are selected.

When the list is narrow, the **Group**, **Sort** and **Add level** labels give way to their icons. A sort level chip with a long field name ends in "…" instead of running past the edge of the bar.

### Attachments and notes under an item

An item that has attachments or notes shows a twisty, a small chevron. In the **List** view it sits under the item type icon. In the **Classic** view it sits at the left of the Title cell. Items with no attachments or notes have no twisty.

Click the twisty to open or close the item. An open item shows one child row for each attachment, and then one for each note, by the date they were added. To change the order, click the **Customise** icon at the right of the sort bar, in either view. If a paper has several files, the label **Main** marks the one that **Open PDF** opens, here and in the item pane. Clicking the twisty does not select the item. Open items stay open when you switch between **List** and **Classic** or move to another list. They close when you close the app.

A child row shows an icon and a title. The icon tells the kind: PDF, EPUB, snapshot, web link or note. An attachment with no title gets a name from its kind: "PDF", "EPUB", "Snapshot", "Web link" or "Attachment". A note with no title shows "Note". In the **List** view, an attachment that has annotations also shows a highlighter icon and the number of annotations.

On a child row:

- Click it to select it. The item pane shows that attachment or note.
- Double-click it, or press `Enter`, to open it. A PDF, EPUB or snapshot opens in a reader tab. Any other file opens in its default app. A web link opens in your browser. If the file is not on this computer, Zinc says "File not found". On a note, it selects the note's parent item.
- Right-click it, or select it and press `Shift+F10` or the Menu key, for its own menu:
  - **Open** opens it as a double-click does.
  - **Open in Default App** opens the file in the app that your computer uses for it. The menu of the paper has it too, for its main file. If you [open PDFs in another app](reader.md#open-pdfs-in-another-app), there is also **Open in Zinc**.
  - **Show in Finder** shows the file in its folder. On Windows the entry is **Show in Explorer**, on Linux **Show in Files**.
  - **Copy Link** copies a [link](#links-to-papers) that opens this file. The link of a web link or a note shows it in the item pane.
  - **Edit Title…** changes the title that Zinc shows for the attachment. The file keeps its name. If you clear the title, the attachment gets the name of its file.
  - **Rename File…** shows the name of the file, so that you can change it. If the title was only the name of the file, it changes too.
  - **Rename File from Metadata** names the file after its item. The menu of the paper has **Rename Main File…** and **Rename Main File from Metadata** for its main file.
  - **Move into Zinc** is there for a linked file, and moves it into Zinc's own storage.
  - **Move to Trash** removes only this attachment or note. The item stays.

  A web link has only **Open**, **Copy Link**, **Edit Title…** and **Move to Trash**, and a note only **Copy Link** and **Move to Trash**.

  When the file of an attachment is not on this computer, the entries that need it are grey. **Open** still works for a saved web page: it opens its web address. In a read-only library, the entries that rename, change the title, move or delete are grey.

  In the Trash, the last entry is **Delete Permanently…**, and the entries that change the title, or rename or move a file, are not there. The browser version cannot rename or move files, or open them in another app, so it does not have these entries.

With the list focused, these keys work on the tree:

| Keys | Action |
|---|---|
| `Right` | Open the item. If it is already open, move to its first child. |
| `Left` | Close the item. On a child row, move to its parent item. |
| `+` | Open every item in view that has attachments or notes. |
| `-` | Close every item. |
| `Up` and `Down` | Step through the child rows of open items one row at a time. |

If you close an item while one of its child rows is selected, the item becomes the selection.

### Searching

The search box filters the current view with accent- and typographic-insensitive matching (diacritics, curly quotes, and ligatures match plain ASCII). The mode button on its left sets what it searches (also under **Settings > General > Quick search mode**):

| Mode | Matches |
|---|---|
| Title, Creator, Year | Words in the title, creators or year |
| All Fields & Tags | Any field, creator or tag |
| Everything | Also notes and attachment full text — clicking a full-text hit opens the exact matching PDF directly to the matching page |
| **Semantic & Hybrid** | Search by meaning (semantic search). Combines keyword search with local 256-dim vector similarity (Zotero `#6012` compatible) to find papers by meaning even with zero overlapping keywords. Enabled by default and can be turned off in **Settings > AI**. |

**Full text** and **Semantic & Hybrid** show the best match first. The button on the right above the results sorts them by year, title or another field instead; choosing the same field again turns the order round. They show up to 200 and 80 papers, and the sorting applies to those.

Put words in quotation marks to keep them together: `"John Smith"` finds a paper by John Smith, but not one by John Oliver and Jane Smith.

You can also type structured quick-search shorthands directly in the search box (`by:`, `author:`, `after:`, `before:`, `year:`, `tag:`, `title:`, `type:`, `venue:`, `collection:`, plus `AND`, `OR`, `NOT`, `-`, and parentheses); a syntax-highlighted strip appears below the toolbar with an **Open in Advanced Search** shortcut.

![Semantic & Hybrid Search results showing relevance bars, match badges, and highlighted snippets](../screenshots/semantic-hybrid-search-light.png)

Press `Ctrl+F` to search the library. For multi-condition or nested searches use [Advanced Search](#saved-searches).

### Unread dots

A small accent dot marks items you have not opened. Turn it off with **Settings > General > Show unread dots**. Use **Mark as Read** or **Mark as Unread** in the item menu. This state is stored only on this computer (in `read-state.json` in the settings folder, see [Folders](first-run.md#folders)) and is not synced.

### Tabs, Split View, Multi-Window & the New Tab page

The top tab bar opens PDFs, full-screen notes, web views, additional Library tabs, and Settings alongside the main **Library** tab:

- **Simplified Card-view New Tab (`+` / `Ctrl+T`):** opens the card list of the library on a page of its own, with all search modes (including **Semantic & Hybrid**), the filters **All**, **PDFs & Docs** and **Notes**, Advanced Search and tag chips, grouping and sorting, and buttons to create a note or open a PDF. A click on a paper opens its PDF or note in the place of the page; `Enter` in the search box opens the first one, or creates a note with that title if nothing matches. To select papers instead, use the checkboxes or `Ctrl`-click. The keys and the right-click menu of the library list then work here too, and reach only what the filter shows.
- **2-Pane Split Tab View:** drag any tab to the left, right, top, or bottom edge of the workspace (or right-click a tab and choose **Split Vertically** / **Split Horizontally**) to view two tabs side-by-side or stacked with a resizable divider, swap/flip controls, and per-pane close buttons.
- **Movable Library Tab, Pinning & Tabs Switcher:** drag any tab — including **Library** — anywhere in the tab bar to reorder it, right-click to **Pin Tab** (protecting it from closing), open extra Library tabs (**File > New Library Tab**), open independent secondary windows (**File > New Window** / `Ctrl+Alt+N`), reopen recently closed tabs — or the last window you closed — (`Ctrl+Shift+T`), or jump across open and recently closed tabs with the searchable **Tabs Switcher** (`Ctrl+;` or the `⌄` button next to `+`).
- **Global Undo & Redo (`Ctrl+Z` / `Ctrl+Y`):** undo and redo metadata edits, adding papers to a collection or taking them out, adding and removing tags and stars, related-item links, trash actions, renamed files, changes to collections, tags, tag colours and saved searches, and PDF reader annotations from the **Edit** menu or keyboard. A message says what was undone, and on which papers. Some changes cannot be undone, such as a new note, the text of a note, an attached file or merging duplicates. The first `Ctrl+Z` after such a change only says so; press it again to undo the change before it. A deleted collection comes back with all its papers, except those that were deleted permanently since then. Undoing **Relate Selected** removes only the links that it made.
- **Undo in text boxes:** while you type in a text field, `Ctrl+Z` (`Cmd+Z` on a Mac) takes back your last change there, and `Ctrl+Y` (`Cmd+Shift+Z`) brings it back.
- **Reopen your windows and tabs:** switch on **Settings > General > Reopen windows and tabs at the start**, and every library window that was open when you quit comes back at the next start in its place, size and screen, with its tabs, active tab, pins, split view, and each library tab's collection, search and selected paper. Windows you closed on purpose before quitting stay closed (use `Ctrl+Shift+T` to bring back one you closed by mistake); closing the last open window counts as quitting. Each tab's contents load only once you view it. The setting is off by default. After a crash the windows and tabs come back, with the library shown in front.
- Close the current tab with `Ctrl+W`, or switch tabs with `Ctrl+Tab`, `Ctrl+Shift+Tab`, and `Ctrl+1`–`Ctrl+9`.

![Simplified Card-view New Tab page with search options, scope filters, and quick actions](../screenshots/new-tab-launcher-light.png)

![Two-pane vertical Split Tab View showing the Library beside a PDF open in the reader](../screenshots/split-tab-view-dark.png)

### The item menu

Right-click an item (or a selection) for the menu — nested entries such as **Add to collection** and **Locate** open as cascading popout submenus:

- **Open**, and **Locate** (see [Locate engines](locate-engines.md));
- **Find Full Text** and **Find Full Text (open access only)** (see [Find Full Text](find-full-text.md));
- **Mark as Read** and **Mark as Unread**;
- **Show in collection…**, **Add to collection** (prepends up to 5 **Recently Used** collections with full folder paths), **Relate Items** / **Unrelate Items** (with two or more items selected), **Copy DOI**, **Copy Link** (see [Links to papers](#links-to-papers));
- **Show in My Publications** or **Remove from My Publications**;
- entries for adding notes and attachments, **Duplicate Item**, [**Copy to…**](#copy-items-to-another-library), **Merge Items…** (with two or more items selected), **Copy Reference**, **Copy Citation**, **Retrieve Metadata for PDF**, **Create Parent Item…**, **Rename Main File…** (for one paper), **Rename Main File from Metadata** (also for several papers: each main file gets the name of its own paper) and **Edit Title…** (for a file that lies directly in a collection) where they apply;
- **Move to Trash**.

### Links to papers

A link that starts with `zinc://` opens a paper or a collection in Zinc from another program, for example from your notes. Right-click a paper and choose **Copy Link** to get its link. With several papers selected, you get one link per line.

| Link | What it does |
|---|---|
| `zinc://select/library/items/ABCD1234` | selects the paper |
| `zinc://open-file/library/items/ABCD1234` | opens its main file, usually the PDF |
| `zinc://open-file/library/items/ABCD1234?page=3` | opens it at page 3 |
| `zinc://open-file/library/items/ABCD1234?annotation=EFGH5678` | opens it at a highlight or another annotation |
| `zinc://select/library/collections/CDEF3456` | shows a collection |
| `zinc://select/library/collections/CDEF3456/items/ABCD1234` | selects the paper in this collection |
| `zinc://select/library/searches/GHJK4567` | shows a saved search |

- `ABCD1234` stands for the key of the paper. The key of an attachment works too.
- `@` and the citation key can stand in place of `ABCD1234`, for example `zinc://select/library/items/@miller2025`. Such a link stops working when the citation key changes; the key in **Copy Link** never changes.
- `library/` can be left out: `zinc://select/items/ABCD1234`.
- To get the link of one file of a paper, right-click the file below the paper, or press **More actions** in the item pane, and choose **Copy Link**.
- To get the link of a collection or a saved search, right-click it in the sidebar and choose **Copy Link**. When a paper is no longer in the collection of its link, Zinc selects it in the whole library.
- For a page or a passage, use the link of the file or of a highlight. The link of the paper opens its main file, which can change: when you add the published version to a preprint, page 3 may show something else. The links of the preprint's file and of its highlights keep working as long as you keep the file.
- To get the link of a highlight, click the highlight in the PDF, then the link button next to **Delete**. The link keeps working when you change the colour or the comment. If you delete the highlight, the link only opens the PDF.
- The page is counted from the first page of the PDF, not the number printed on it. Files without pages, such as books in EPUB format and saved web pages, open without going to a page.
- For a paper in a group library, the link has `groups/` and the number of the group in place of `library`.
- Zotero's links work with `zinc` in place of `zotero`, because papers synced through zotero.org have the same key in both apps. Zotero writes `open-pdf` instead of `open-file`; Zinc accepts `open-pdf` only for these links. Links to saved searches are the exception: saved searches are not synced, and have another key in each app.
- `zotero://` links in other programs still open Zotero.

### Keyboard shortcuts

The defaults are Zotero's. Press `Ctrl+/` (or choose **Tools > Keyboard Shortcuts**) to see the list in the app, with any keys you changed. Change them under [Settings > Shortcuts](settings.md#shortcuts).

**Commands** (you can change these):

| Keys | Action |
|---|---|
| `Ctrl+N` | New item |
| `Ctrl+Shift+N` | Add an item by identifier (DOI, ISBN…) |
| `Ctrl+Shift+O` | New standalone note |
| `Ctrl+Shift+I` | Import |
| `Cmd+Option+Shift+I` (Mac only) | Import from Clipboard. On Windows and Linux it has no key by default; you can set one in Settings |
| `Ctrl+Shift+C` | Copy references of the selected items |
| `Ctrl+Shift+A` | Copy citation of the selected items |
| `Ctrl+Shift+K` or `Ctrl+F` | Quick search (the search box above the list) |
| `Ctrl+Shift+F` | Advanced Search |
| `Ctrl+Shift+L` | Focus the sidebar (then use the arrow keys) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PageDown` / `Ctrl+PageUp` | Next / previous tab |
| `Ctrl+1` to `Ctrl+8`, `Ctrl+9` | That tab; the last tab |
| `Ctrl+T` | Open a New Tab launcher |
| `Ctrl+W` | Close the current tab |
| `Ctrl+,` | Settings |
| `Ctrl+/` | Keyboard Shortcuts |

On a Mac, `Cmd+H` hides Zinc, `Cmd+Option+H` hides the other apps, and `Cmd+M` minimizes the window. On Windows and Linux, `Ctrl+H` minimizes all Zinc windows, and `Ctrl+M` minimizes only the one you are in. Zinc has no key there for hiding the other apps: Windows has `Win+Home` for that, and Linux desktops have their own. If you give any of these keys to a command under Settings > Shortcuts, the command gets it.

You can change any of these under Settings > Shortcuts. Add by Identifier does not use `Ctrl+Shift+I`, because Zotero uses that key for Import.

**In the item list** (click an item first):

| Keys | Action |
|---|---|
| `Up` / `Down`, `Shift+Up` / `Shift+Down` | Move through the items; extend the selection |
| `Home` / `End`, `PageUp` / `PageDown` | First / last item; a page up or down |
| `Left` / `Right` | Close / open the attachments and notes under an item |
| `+` and `-` | Open and close the attachments and notes under every item (see [Attachments and notes under an item](#attachments-and-notes-under-an-item)) |
| `Enter` | Open the item's PDF, EPUB or snapshot |
| `Ctrl+A` | Select all items |
| `Delete` | Move to the Trash. Zinc asks first; for a single item you can turn that off with **Ask before moving to the Trash** in [Settings](settings.md#item-list). With an attachment or a note selected below an item, only that one is moved. In a collection: remove from the collection; the items stay in the library. In the Trash: delete permanently. Afterwards the next item is selected, so that you can press `Delete` again. Holding the key down removes only one. |
| `Shift+Delete` | Move to the Trash without asking; in a collection, move to the Trash instead of removing from it |
| `1` to `9` | Add the tag coloured at that position to the selected items, or remove it when they all have it |

**In the sidebar** (click a row or press `Ctrl+Shift+L` first):

| Keys | Action |
|---|---|
| `Up` / `Down` | Show the previous or next library, view, saved search or collection |
| `Left` / `Right` | Collapse or expand a collection; on a closed one, `Left` moves to its parent, and on an open one, `Right` moves to its first subcollection |
| `Home` / `End` | The first or last row |
| `+` and `-` | Expand and collapse all collections |
| `F2` | Rename the selected collection or saved search |
| `Delete` | Delete the selected collection or saved search (asks first; the items stay in the library) |

Zotero shortcuts with no counterpart here: Save to Zotero (`Ctrl+Shift+S`, a browser-connector key), the feed keys (`Ctrl+Shift+R`, ``Ctrl+Shift+` ``), `Shift+Delete` on a collection (delete the collection and its items), and holding `Ctrl` to highlight the collections an item is in. The reader's shortcuts are in [Reader](reader.md#navigation-and-keyboard-shortcuts).

## Library views

The first group of the sidebar, **Library**, holds fixed views:

| View | Contents |
|---|---|
| **My Library** | Every item that is not in the Trash. |
| **Unfiled** | Items that are in no collection. |
| **My Publications** | Items you have marked as your own work. |
| **Trash** | Deleted items, and attachments and notes that were removed from an item. |
| **Duplicate Items** | Opens the duplicate merge dialog. |

### Group libraries

If you belong to Zotero groups and [sync with zotero.org](sync.md#group-libraries), a **Group Libraries** group appears in the sidebar. By default it sits below **Library**, **Saved Searches** and **Collections**; drag its heading to move it. Each group is a row with its own collections; click it to list its items, click a collection to list only that collection. Search, tags, the item pane and every view setting work within the selected library, and new items (Add by identifier, from a file, from a link, new item or note) are added to the library you are looking at.

To hide a group that you do not need, right-click it and choose **Hide Group**. It still syncs. To see the hidden groups again, right-click the heading **Group Libraries** and choose **Show Hidden Groups**. They are grey, with a crossed-out eye; click the eye to stop hiding the group.

Groups where you cannot edit are read-only. Edit actions are hidden or disabled, and fields are locked in the item pane. Anything that still reaches the library, such as a keyboard shortcut, is refused with "is a read-only library".

The **Duplicate Items** merge works inside one library; items are never merged across libraries. Whole-library export and the MCP server accept a library choice too.

**Upgrading.** The first time the app (or the MCP server) opens an existing library after this change, the library file is upgraded. The change only adds: a Libraries table and a library column on items and collections, with your current data marked as My Library. Before it runs, a backup is written next to your library as `library.backup-v3-to-v4-<date>.sqlite`.

### Copy items to another library

Drag items from the list onto a group or onto **My Library** in the sidebar. Zinc copies them there, and the originals stay where they are. To put them into a collection of the other library, right-click them, choose **Copy to…** and pick the collection.

- **What is copied:** the item with its tags, files, links and annotations. Each copy has its own file, so a later change in one library does not appear in the other. A file or note that belongs to an item is copied only together with the item.
- **Notes** and [AI notes](mcp.md#ai-notes) are left out, because everyone in a group can read them. When an item has some, **Copy to…** has a box to include them. Pictures in notes are not copied.
- **Copying an item again** makes no second copy. Zinc finds the one that is there, also when Zotero made it, and asks what to do with it. Both answers also put it into the collection that you picked:
  - **Merge** adds the files, links, notes, annotations and tags that the copy does not have, and fills in empty fields. Where a field, note or file differs, Zinc shows both sides, and you choose which one to keep. With several differences, **All from “…”** chooses the same side for all of them. You can also keep both files or notes. An annotation with another comment or color stays as it is in the copy. **Show** opens one side in its library, and a bar at the bottom brings you back to your choices with **Back to Merge**.
  - **Overwrite** makes the copy like the original. Its other files and notes go to the Trash. Without the box for notes or AI notes, those stay as they are. Annotations that only the copy has on a PDF that is the same on both sides stay too.
- **Groups:** you can copy into groups that you may edit. From a read-only group, you can copy an item into My Library and change it there. If a group does not allow files, the item is copied without them.

The browser edition cannot copy between libraries.

### My Publications

Right-click an item and choose **Show in My Publications** to add it, or **Remove from My Publications** to take it out. Only regular top-level items can be added (not attachments, notes or annotations). The view is a filter over your library, so removing an item from it does not delete the item.

### Trash

**Move to Trash** (or `Delete`) is reversible. In the Trash view the item menu offers **Restore** and **Delete Permanently…**. Right-click the **Trash** row, or use **Tools > Empty Trash…**, to delete everything in it. Emptying the Trash is permanent and is pushed to your Zotero library at the next [sync](sync.md).

### Duplicates

The **Duplicate Items** row shows a count of duplicate sets. Selecting it (or **Tools > Duplicate Items…**) opens a dialog with the sets on the left. Sets are found by matching DOI, ISBN or title, and you can filter the list by those reasons.

For the chosen set you pick the master item (the oldest by default) and, for each field that differs, which version's value to keep. **Merge N items** keeps the master, moves the others to the Trash, and combines their tags, collections, child items and relations. **Not Duplicates** marks the set so it is not offered again. You can also select two or more items and choose **Merge Items…** from the item menu to merge a set of your own choosing.

## Collections

Collections are the folders of the sidebar. Click the **+** at the right of the **Collections** header (or right-click the header and choose **New collection**) to create one, and type a name. Drag items onto a collection to add them; an item can be in many collections. Collections can contain subcollections.

Right-click a collection for its menu:

| Entry | Effect |
|---|---|
| **New subcollection** | Creates a child collection. |
| **Rename** | Renames in place. |
| **Pin to top** / **Unpin** | Shows or removes a copy in the **Pinned** group at the top. |
| **Colour** | Tints the folder: Blue, Sky, Green, Amber, Rust, Rose, Violet or Slate, or **None**. |
| **Icon** | Replaces the folder with one of a set of icons (book, star, flask, microscope and so on), or **Folder (default)**. |
| **Move to section** | Puts a top-level collection in a named section (see below). |
| **Move to top level** | Appears on subcollections. |
| **Copy Link** | Copies a [link](#links-to-papers) that shows the collection. |
| **Delete…** | Deletes the collection only; the items inside stay in your library. |

### Sections, sorting and grouping

The **⋯** menu of the Collections header sets how the list is arranged:

- **Sort by**: Name A-Z, Name Z-A, Date created, Date modified, Number of items.
- **Group by**: None, By colour, or By section.

A section is a heading you make yourself. Use **Move to section > New section…** on a collection, then group the list **By section** to see them. Right-click a section header to **Rename section** or **Delete section**.

**Local only.** Colours, icons, sections and pins are presentation settings stored on this computer (in `collection-style.json` in the settings folder, see [Folders](first-run.md#folders)). They are not part of your Zotero library and are not synced.

## Tags

The **Tags** pane at the bottom of the sidebar lists the tags in the library as pills, with a **Filter tags** box. It always stays at the bottom of the sidebar. You can hide it under [Settings > Appearance > Sidebars](settings.md#sidebars). Click a tag to filter the item list by it; click several and they combine (an item must have all of them). The **⋯** menu offers **Display Automatic** (on by default; turn it off to hide tags that only importers and translators added, except coloured ones), **Deselect All**, and **Delete Automatic Tags in This Library…**.

Right-click a tag for:

- **Assign Colour…**: Red, Orange, Gray, Green, Teal, Blue, Navy, Purple or Plum. Coloured tags appear first in the pane, show a dot, and appear as badges on cards. **Remove colour** undoes it.
- **Rename Tag…**: if the new name already exists the two tags are merged.
- **Delete Tag…**: removes the tag from every item.

The palette is Zotero's tag palette. Colours are stored in the library database.

## Saved searches

**Tools > Advanced Search…** (`Ctrl+Shift+F`) opens a redesigned condition builder supporting **nested `ALL`/`ANY` condition groups**, **result levels** (**Top-Level Items**, **Attachments**, **Annotations**, **Notes**), and valueless **`is empty` / `is not empty`** operators alongside standard text, date, tag, collection, annotation, and attachment conditions. To find the papers of one person, whether the name is written as J. Smith, J. K. Smith or John Smith, use **Creator** **begins with** `Smith, J`, or type `by:"Smith, J"` in the search box. Clicking **Open in Advanced Search** from a structured quick search pre-fills the equivalent conditions automatically. Options let you search subcollections, include items in the Trash, include parent and child items of matches, and show only top-level items.

Give the search a name and click **Save** to keep it. Saved searches appear in the **Saved Searches** group of the sidebar (the **+** in its header opens a new search). It is a group of its own, not part of **Library**, so it shows whether or not **Library** is open. The group reads "No saved searches" until you save one. You can hide or move it under [Settings > Appearance > Sidebars](settings.md#sidebars). Right-click one for **Edit Search…**, **Rename**, **Copy Link** or **Delete…**. Deleting a saved search never deletes items.

## The item pane

Selecting an item shows its details on the right. At the top is a resizable header containing the item type, title, creators, publication, date, an inline preview, and action buttons (**Open PDF**, **Open EPUB**, or **Open snapshot**, **Copy Reference**, **Find full text** when there is no PDF yet, and a **⋯** menu with **Locate**, **Copy Reference**, **Copy DOI**, and **Find full text again**).

- **Inline live preview:** PDFs and images show a scrollable preview stage with `< 1 / N >` page navigation and an expand/collapse toggle; web snapshots and items with a DOI or URL show compact favicon and source preview cards that expand cleanly without clipping long author or venue lines.
- **Resizable split:** drag the hover-glow horizontal splitter between the top preview and the section tab row to resize anywhere from a minimal title header to a full-width preview stage. Double-click the splitter to reset the height.
- **Automatic expand and compact:** clicking or editing metadata in the bottom pane compacts the top preview automatically; clicking the title area above the preview expands it again. The top preview keeps this size for the next items you select. The expand button on the preview opens it tall enough for the whole first page, as far as the window allows. When a paper leaves too little or too much room for the page, **Fit height to page** moves the splitter to where the page fits. **Show two pages side by side** shows pages 1 and 2 next to each other, in about half the height, and the arrows then turn two pages; Zinc keeps this choice after a restart. Zinc keeps the height you choose with these buttons or by dragging the splitter, also after a restart. The buttons on the preview and its page arrows appear when the mouse is over it, or after a tap on a touch screen. Double-click the preview, small or large, to open the file in the reader. Set the starting style under **Settings > Layout > Item pane > Default top pane view** (**Expanded** or **Compact**).
- **Independent scrollbars:** both the top preview pane and the bottom metadata pane have draggable vertical scrollbars so each scrolls on its own. If your system hides scrollbars that are not in use, these appear while you scroll or when the mouse is on them. In the web version they always do so.

Below the splitter, a tab row jumps between sections of the scrolling metadata pane. The highlighted tab shows the section in view, whether you clicked it or scrolled there, and the next item you select starts at the top of that section. Click the header of a section to collapse or open it; Zinc remembers collapsed sections after a restart, and a click on the tab of a collapsed section opens it. When the item pane is wide, each tab displays both its icon and label (plus counts); below 480 px, labels collapse cleanly to icons and counts. This is the default order. To change it, [edit the layout](layouts.md#item-pane-sections-as-panes); the tabs follow:

| Tab | Section |
|---|---|
| **Details** | Editable fields of the item (click a field to edit it) with inline frequency-ranked **auto-suggest** for authors, journals, publishers, and places, plus **View on PubMed** / **View on PMC** chips when a PMID or PMCID is present. Changing the item type changes the available fields. |
| **Abstract** | The abstract. |
| **Files** | Attachments (PDFs, snapshots, links), with a preview of the PDF's pages at the top. |
| **AI notes** | Only for items that have them: the [files in which assistants keep their notes](mcp.md#ai-notes). |
| **Notes** | Child notes of the item; see [Notes and web tabs](notes-and-web-tabs.md). |
| **Collections** | The collections the item belongs to. |
| **Tags** | The item's tags. |
| **Related** | Segmented **Linked**, **Similar** (instant local vector similarity), **Cited By**, and **Related** (OpenAlex discovery with citation counts, **In Library** badges, and one-click **+ Add**) sub-tabs. |

**Dates** have three fields: **Day**, **Month** and **Year**. The year alone is enough. Press `Tab` to go from one field to the next. A year such as 94 becomes 1994. For the month, type its first letters or its number, or choose it from the list. You can also paste a whole date into any of the three fields. Zinc saves the date when you press `Enter` or leave the row, and `Esc` brings the old date back. A date such as 03/04/2024 can be read in two ways. Click it to see how Zinc reads it, and choose the other way if that is wrong. For a date that these fields cannot hold, such as "in press", "Spring 2026" or "1995-96", click the pencil (**Write as text**).

Selecting several items opens a **Batch Edit Metadata** card in the item pane where you can **Set**, **Append**, or **Clear** shared fields (Publication, Date, Publisher, Language, Place, Rights, Extra) across all selected items at once (undoable with `Ctrl+Z`). Edits are saved as you make them and picked up by the next [sync](sync.md).

### PDF preview

When an item's main attachment is a PDF, you can preview its pages both in the item pane header (scrollable with `< 1 / N >` navigation) and at the top of the **Files** section as thumbnails. The preview does not open the full reader, so it appears quickly, and only the pages you scroll to are drawn. Zinc also draws the first pages of the papers above and below in advance, so their previews appear at once. On battery it waits, unless you choose **Always** under [Settings > Layout > Prepare nearby previews](settings.md). Double-click a page to open the PDF in a reader tab. In the **Files** section, the arrows on the preview turn the pages, and a padlock locks scrolling: scrolling over the preview then moves only the item pane. **Show two pages side by side** works there too, with its own setting: you can have two pages at the top and one under **Files**, or the other way round. Zinc keeps these choices after a restart. The arrows and the buttons appear when the mouse is over the preview, or after a tap on a touch screen.

![The item pane preview showing two pages of a PDF side by side](../screenshots/preview-two-pages-light.png)

- EPUBs, snapshots and links get no PDF page preview (web items and snapshots show compact source preview cards in the header instead). Double-click a card, or an attachment in the **Files** section, to open it.
- In the **Files** section, each attachment has a folder button, which shows the file in Finder, Explorer or your file manager, and a **More actions** menu with the same entries as a right-click on the attachment in the list (see [Attachments and notes under an item](#attachments-and-notes-under-an-item)). If a paper has several files, the label **Main** marks the one that **Open PDF** opens.
- Click an attachment below an item in the list to scroll the item pane to it.
- An attachment whose file is not on this computer is crossed out and labelled **Missing**. Zinc looks again each time you select the item.
- A large file, or one that is only in the cloud (for example OneDrive "online-only"), can take several seconds to load.
- Moving quickly through the list with the arrow keys does not load each PDF. The preview waits until you stop on an item. Pages you saw recently show again at once.
- Both the top preview pane and the bottom metadata pane have draggable vertical scrollbars.

Next: [Adding items](adding-items.md), [The reader](reader.md).
