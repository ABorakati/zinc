# Changelog

Notable user-facing changes to Zinc are tracked here under `## [Unreleased]` and promoted into a versioned heading on release.

Structured around [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html) (originally introduced to Zinc by Andrea Alberti, @alberti42). Releases `0.1.0` through `0.1.2` shipped under the name Zotero Next; notes for `0.1.0`–`0.2.5` are preserved from their GitHub Releases (minus installation instructions).

## [Unreleased]

### Added

- **The page you are reading, when you cite:** if a paper is open in the PDF reader, the Citation Manager and the citation window for Word and LibreOffice offer its page beside **Page / Locator**. Click it to take it. Zinc uses the page number printed in the paper when the PDF has one, and says when it is only the page of the file. Before, Zinc filled in the page of the file without asking.
- **Printed page numbers in the reader:** new highlights and notes made from highlights use the printed page number when the PDF has one.
- **All windows come back:** with **Settings > General > Reopen windows and tabs at the start**, Zinc now reopens every library window in its place, with its tabs, collection, search and selected paper. `Ctrl+Shift+T` also brings back a window that you closed.

### Changed

- **Faster previews (#167, @alberti42):** the preview of a PDF in the item pane is drawn two to three times as fast, measured on a Mac with Apple Silicon. The text under a highlight also stays readable in it now.
- **Search while you type:** the quick search by title, creator and year shows results after every letter, and no longer waits for a pause in typing. The spinner only appears when a search takes longer. Common words such as "the" are found in about half the time.
- **Less memory for large files:** Zinc sends files to zotero.org and gets them from there piece by piece. Before, it held the whole file in memory, twice for an upload.
- **Less work when you sync with Zotero on the same computer:** for a few changed papers, Zinc no longer reads the whole Zotero library.

### Fixed

- **"is empty" and "is not empty" in Advanced Search (#168, @alberti42):** these conditions were left out when a search ran, was shown or saved. A search for papers without a DOI did not run, and together with other conditions they had no effect.
- **Highlights in the PDF reader (#166, @alberti42):** in some PDFs, a highlight covered the text under it when the page was small, and single letters at its edge on a larger page. Now the text stays readable.
- **Ranges and approximate dates:** importing from CSL JSON kept only the first year of "2019–2021" and dropped "circa". Both stay now, also in citations, and so do years BC.
- **Every date field of Zotero 11:** the original date of a reprint and the dates of patents and laws are read and written the way Zotero 11 stores them.
- **References for other programs:** a program that asks Zinc for a reference in a style that is missing now gets a clear error, and not an empty text. The references no longer contain "(Version 0)". The colours of tags that a program sets are now the colours you see in Zinc.
- **Syncing when a server does not answer:** Zinc stops after a few files, names the service and continues with the next sync.
- **Linux (X11):** with several screens, Zinc draws at the rate of the screen it is on, and could stay at 60 pictures a second before. Windows open again where they were. **Copy** is now always the main button when you open the Citation Manager from Zinc with its keys.
- **A second window** said "Browser & Word unavailable", and the first letters you typed there could be lost.

## [0.10.4] - 2027-01-02

### Added

- **A button for the Citation Manager:** it is now at the top of the Zinc window. The arrow beside it opens the Citation Manager with the papers you selected, or keeps it at the side of the screen. It is also in the **Tools** menu, as **Citation Manager…** instead of **Quick Cite Picker…**.

  ![The Citation Manager with a menu for the format and one for the style](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.4-citation-manager.webp)

- **Citation keys alone:** the Citation Manager has a new format, **Citation Key** (`Alt+7`), which gives `smith2023,patel2023` for your own `\cite` command. You can also make it the **Default output format** in **Settings > Cite**.
- **See what your files will be called (#145, @alberti42):** in **Settings > Files & Storage**, the settings for file names and subfolders now show the name that they give to a paper of your library. **Change…** lets you take another paper. To change a name, choose another one from a list, or put its parts together yourself with **Own format…**: drag them, add and remove them, and choose which authors are named, how long a title may be and what stands between the parts. The file name can also be the citation key. **Subfolder** is now called **Subfolder for papers**.

  ![The list of file names in Settings, each shown for a paper of the library](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.4-file-names.webp)

- **Templates from Zotero for file names and folders (#161, @alberti42):** Zinc now saves these names in the syntax of Zotero's file name templates. With **Edit as text** you can paste yours from Zotero or write one, for example with a part only for papers with more than two authors. A template that is too special for the row of parts stays as it is, and so do patterns such as `{%a}`. Renaming a file now also follows **Strip diacritics from names and folders** when you did not change the file name.
- **Turn off the daily backup (#141, @alberti42):** if you back up your library with a third-party backup solution, switch off **Make a daily backup before syncing** in **Settings > Files & Storage > Library backups**. Each daily backup is as large as your library. Zinc asks you to confirm that you have such a backup, and can delete the daily backups that are there. The list now says which backups are daily ones. Zinc still makes a backup before an update.
- **Smaller backups, and a command for third-party backups (#142, @alberti42):** `zinc backup-library <file>` writes the library into one file, also while Zinc is open, so a third-party backup can store it. With `--exclude-cache-data` it leaves out the search index and the text extracted from PDFs, which Zinc rebuilds after a restore: 62 MB instead of 1.3 GB for a library with 10,000 PDFs. **Settings > Files & Storage > Library backups** shows this command, and has a switch that leaves the same data out of the daily backups.
- **A backup as small text files (#158, @alberti42):** `zinc backup-library <folder> --as-text-files --exclude-cache-data` writes the library into many small files, and next time only those that changed. A backup program that stores only changes then has to store much less. `zinc join-backup-files` makes one library file from them, after comparing the checksum of every file.
- **AI notes when you copy or move files to a folder (#144, @alberti42):** **Copy Files to Folder…** and **Move Files to Folder…** left out the AI notes of a paper without saying so. Now Zinc asks whether to include them. They go into a folder of their own for each paper, and you can change its name with **Subfolder for AI notes** in **Settings > Files & Storage**.
- **Keys for the commands of plugins (#150, @alberti42):** a plugin can now offer commands with a keyboard shortcut. They are listed in **Settings > Shortcuts** under **Plugins**, where you can change the keys. For plugin authors: `extend.register-shortcut`.
- **Find an author by last name and initial (#159, @alberti42):** `Smith, J` finds the papers of J. Smith, J. K. Smith and John Smith. Use it in **Advanced Search** with **Creator** **begins with**, or as `by:"Smith, J"` in the search box. Both parts belong to the same author, so a paper by Jane Miller and Peter Smith is not found.
- **A column with a check box for a status tag (#163, @alberti42):** choose a tag and a title, for example "To be read", and the list shows a check mark for each paper that has the tag. A click on the check box adds or removes the tag, also for several selected papers. The list can be sorted by it, and the List view can show the same check boxes on its cards. Add one with **Add a Column for a Status Tag…** in **Customise Classic View**.

### Changed

- **Dates are easier to enter:** the item pane now has separate fields for the day, the month and the year. The year alone is enough, and `94` becomes 1994. You can also paste a whole date. If a date such as `03/04/2024` can be read in two ways, click it to choose the right one. For "in press" or "Spring 2026", click the pencil to write the date as text.
- **Format and style menus in the Citation Manager:** two menus replace the rows of buttons, in the window and in the sidebar. The style menu has a search, your last three styles and all styles on this computer. `Alt+S` opens it.
- **The Citation Manager remembers its options:** the style, format, tab, pin, sidebar or window, and the size and place of the window are the same after a restart, also when you use it with Zinc closed.
- **Copy is the main button when you open the Citation Manager from Zinc:** there is usually no document to insert into. From another app it is still **Insert**.
- **AI notes for every assistant:** an assistant that cannot reach your disk can now change its [AI notes](https://aborakati.github.io/zinc/user-guide/mcp/#ai-notes) too, not only create and read them. The new tool `manage_agent_file` is there for AI Chat, for assistants connected through MCP and as the command `zinc manage-agent-file`. AI Chat still asks you before a change in a group library, and for notes that you moved out of Zinc.

### Fixed

- **Tags of highlights are safe when you sync:** if you changed a tagged highlight from zotero.org in Zinc, for example its comment, its tags were removed, with the next sync also on zotero.org. Tags that you gave a highlight in Zinc did not arrive there. Both work now. At the first start, Zinc brings back the tags whose removal was not synced yet, and sends the ones that never arrived. Tags that are already gone on zotero.org can only come from a backup or another device.
- **Annotations that are part of a PDF stay as they are:** when you sync with Zotero on the same computer, Zinc no longer changes them or uploads them.
- **Citing finds every paper:** the Citation Manager, its sidebar and the citation window for Word and LibreOffice searched only the list in the main window. With a collection, a search or the Trash open, papers were missing. Now they search My Library and your groups, find every author of a paper, and ignore accents. With Zinc closed, the first papers are there almost at once.
- **Reference lists in APA match Zotero's:** the first word after a colon in a title now has a capital ("Sleep and memory: A five-year study") in APA, Academy of Management and Freshwater Science styles, and in the journal styles based on them. In LibreOffice and Word, the list now has the line spacing of its style, which is double in APA, and the indent that Zotero gives numbered lists. In a document that already has a list, choose the style again to get the new spacing.
- **Smooth scrolling while you edit:** in a large library, the item pane scrolled slowly while you edited an author, a publication, a publisher or a place. With 12,000 papers, scrolling now takes about a tenth of the time.
- **Cite from LibreOffice with the Zinc window closed:** when only the background service was running, the citation window closed again at once, and "{Citation}" stayed in the text.
- **The citation window opens faster from Word and LibreOffice:** Zinc noticed the request up to 0.4 seconds late.
- **Windows open where you left them on Linux with X11:** some desktops put them somewhere else.
- **Plugins copy text correctly (#149, @alberti42):** letters such as "ü" came out wrong when a plugin copied text, on a Mac with Zinc started from the Finder or the Dock, and on Windows. Plugins now also use the citation style you chose for copying instead of always APA, and can copy the same text as **Copy Reference**.

### Contributors

- **Andrea Alberti (@alberti42):** turning off the daily backup (#141), smaller backups (#142), backups as text files (#158), AI notes in Copy Files and Move Files to Folder (#144), examples for file names (#145), templates for file names and folders (#161), keys for the commands of plugins (#150), search by last name and initial (#159), columns for a status tag (#163), text that plugins copy (#149), and a repair of What's New (#165). Thank you!

## [0.10.3] - 2027-01-02

### Added

- **Sort full-text and semantic results:** the button above the results sorts them by year, title or another field. The best match is still first unless you choose something else.

  ![The menu that sorts the results of a full-text search](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.3-sort-results.webp)

### Changed

- **The New Tab page uses the list of the library:** its cards look and work like those of the library. You can select papers there, use the keyboard and the same menus, and open the files and notes below a paper. A click still opens a paper in the place of the page.

  ![The New Tab page with the list of the library](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.3-new-tab.webp)

- **Large libraries react faster:** after a change, Zinc reads only the papers that changed instead of the whole list. Undoing, duplicating, attaching a file, adding a note or a tag, sorting and grouping no longer get slow with thousands of papers. Long lists of full-text and semantic results no longer make it pause either.
- **The status bar says which sync is running:** the sync with zotero.org (and your WebDAV server) and the one with Zotero on this computer each have their own place, also for a problem. They show only while they work. **Sync Status** lists both too.
- **No message after every change when you sync with Zotero on this computer:** Zinc showed "Synced with Zotero" each time it wrote a change into Zotero or read one. Now it syncs quietly and tells you only when something goes wrong, or when you choose **Sync Now**.
- **Full-text and semantic search look where you are:** in a collection, with a tag or in the Trash, they find only the papers there, like the other kinds of search. Before, they always searched the whole library.
- **Zinc asks before a single paper goes to the Trash (#154, @alberti42):** also before an attachment or a note. Until now it asked only for several papers in the list, so one wrong key was enough. Press `Enter` to confirm. **Settings > General > Ask before moving to the Trash** turns this off, and `Shift+Delete` never asks.
- **Your last changes reach your other computers (#156, @alberti42):** when you change something and quit within a few seconds, Zinc closes its window at once, sends the change to zotero.org in the background, and then ends. Until now it was sent at the next start. Without a network Zinc ends after at most 10 seconds, and sends the change next time. If that sync finds a conflict, Zinc asks about it at the next start.
- **"Copy Reference" instead of "Cite" (#148, @alberti42):** the button **Cite** in the item pane and on the cards copied only the short form for a text, such as "[1]" or "(Smith, 2023)". The button is now called **Copy Reference** and copies the full reference in your citation style, without the number of a numbered style such as "[1]". **Create Bibliography from Items…** keeps the numbers. **Copy Bibliography** in the menus has the same new name. **Copy Citation** still copies the short form.

### Fixed

- **New Tab page:** it shows a nested Advanced Search above the list, and it follows a change of language, contrast or corner style at once. The number of items is in your language.
- **Buttons of the cards:** after the list changed its width, as in a split view, they could keep the size for the old width until something else changed.
- **The keyboard works in full-text and semantic results:** the arrow keys, `Home`, `End` and `Ctrl+A` go by the results on screen. Before, they selected papers that the results did not show, and a command for several papers could change those.
- **`Enter` on a search result:** it opens the PDF at the page of the match, like a double-click. Before, it opened the first page.
- **Customise List View:** the panel opens and closes at once. Before, this could wait until something else changed in the list.
- **Citation Key column in Classic:** it also shows a key that is written as `citation key:` in the **Extra** field, like List does.
- **The list always shows your last change:** a paper that you deleted while the list was being refreshed could come back on screen, and an edit could show its old text.
- **Results stay up to date while you search:** after you edit a note, papers that no longer match leave the results. Semantic search no longer finds papers that are in the Trash or in another library, and without a text it no longer blocks sorting and switching collections.
- **A search in the Trash no longer erases other papers:** full-text and semantic search also found papers that were not in the Trash. Deleting one of them there erased it for good after the usual question. Now they find only what is in the Trash, and nothing else can be deleted permanently.
- **Semantic search always finishes:** after Zinc had retrieved metadata, the results could show old titles. A paper added while you were typing could keep the search from starting, and switching semantic search off while it was running left the list unfiltered.
- **Files of a paper from a web page:** the list shows them as soon as they are saved. Before, it showed none until something else changed.
- **Undo in a semantic search:** a paper that you deleted from the results comes back into them.
- **Sort within months:** with the list grouped by **Date Added** or **Date Modified**, sorting by another column, such as the title, changed nothing. Now it sorts the papers of each month.
- **The selected paper stays in sight:** when you sort or group the list, or switch between **List** and **Classic**, the list goes to the selected paper. Before, it often went to the top or stayed somewhere else.
- **The list stays where you are:** after `Delete`, an undo or a sync, the list went back to the top, or to about the 500th paper in larger libraries. The same happened when you added a note, changed a year or chose another field. Now the paper at the top stays where it is, in both views. After a search, and when you sort or group in another way, the selected paper stays in sight.
- **Duplicate an item in larger libraries:** the copy is selected and shown, so that you can change its title at once. With more than 500 papers, Zinc did not find it in the list.
- **The button to customise the list stays on the right:** with several sort levels or in a narrow window, it moved to a line of its own on the left.
- **Code in a code font on a Mac (#157, @alberti42):** commands and other code appeared in a normal font on a Mac, because Zinc asked for "SF Mono", which macOS gives to no program. Zinc now uses Menlo, which every Mac has.
- **See at once that there are more plugins (#155, @alberti42):** **Tools > Plugins…** uses the height of the window, so it shows more plugins. When there are still more, a scroll bar beside the list is always visible.
- **Advanced Search keeps what you typed (#152, @alberti42):** when you changed a condition, for example from **contains** to **is not**, or from **Title** to **Creator**, Zinc emptied the text field. Now the text stays when it fits the new field and condition, and so does the condition.
- **No wrong message after a change by an assistant (#147, @alberti42):** when the assistant in AI Chat, or another one that is connected to Zinc while it runs, changed your library with Zinc's tools, Zinc could say "Library updated externally".
- **Rename Main File… changes one file only (#146, @alberti42):** with several papers selected, or one paper with several files, **Rename File…** gave the name you typed to all of them. The entry of a paper is now called **Rename Main File…**. It renames the file labelled **Main**, and is only there when one paper is selected. **Rename Main File from Metadata** also leaves the other files of the paper alone; before, a supplement got the name of the paper too. To rename another file, right-click that file.
- **Save from the Zotero Connector into a group (#153, @alberti42):** papers always went into **My Library**, even with a group open in Zinc. Now they go into the group or its collection that is open. In the window of the Connector, you can also pick another library or collection after saving. The Zinc Web extension still saves into **My Library**.
- **Search for authors (#151, @alberti42):** the search mode **Title, Creator, Year** now finds a paper by any of its authors. Before, it searched only the names that the Creator column shows, such as "Smith et al.". Words in quotation marks now stay together in every mode except **Semantic & Hybrid**: `"John Smith"` finds a paper by John Smith, but not one by John Oliver and Jane Smith.

### Contributors

- **Andrea Alberti (@alberti42):** a question before a paper goes to the Trash (#154), the last changes sent before Zinc quits (#156), saving from the Zotero Connector into a group (#153), Copy Reference (#148), search by any author (#151), renaming only the main file (#146), Advanced Search that keeps the text (#152), a taller list of plugins (#155), the code font on a Mac (#157), and no wrong message after a change by an assistant (#147). He also wrote tests for copying papers to another library (#143) and repaired an automatic check (#160).

## [0.10.2] - 2027-01-01

### Added

- **Copy papers to another library (#135, @alberti42):** drag them from the list onto a group or onto **My Library** in the sidebar, or right-click them and choose **Copy to…** to pick a collection. Files, links, annotations and tags are copied too. Notes and AI notes only if you tick them, because everyone in a group can read them. If the paper is there already, you choose: **Merge** adds what is missing and shows you where the two differ, **Overwrite** makes the copy like the original. If Zinc closes in the middle, copy the paper again: Zinc finds the unfinished copy, and **Merge** completes it.

  ![The window in which you choose the library and the collection for the copy](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.2-copy-to.webp)

- **Undo for more changes (#139, @alberti42):** you can now undo taking papers out of a collection, a star, and the number keys for coloured tags. The same goes for renaming a file, renaming or moving a collection, deleting a collection with its papers, renaming, merging or deleting a tag, changing its colour, and changing or deleting a saved search.

### Changed

- **A small panel to customise both views (#130, suggested by @alberti42):** the **Customise** icon now opens the same kind of panel in the List and the Classic view. It lies beside the list and stays open, so you can try several options and see each change at once. Click outside or press Esc to close it.

  ![The Customise panel beside the list](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.2-customise.webp)

- **More fields in both views:** under **More fields** you can now show volume, issue, pages, series, place, ISBN, call number and more, as columns in the Classic view and in a line of their own on the cards of the List view. Fields that plugins add, such as a rating, can now be shown in the List view too. You can sort by every field that you have chosen, and volumes, issues and pages are sorted as numbers.

### Fixed

- **Text under highlights stays readable (#134, reported by @tuoyuangui):** highlights that some other programs save in a PDF covered the text with solid yellow. Now the text shows through, as in other PDF readers.
- **A rare crash on Linux:** Zinc could close by itself while it started, when it opened its window and prepared the drawing of PDF pages at the same moment.
- **Attachment icons in one line (#137, @alberti42):** in the **Classic** view, the number beside an attachment icon moved the icon to the left. Now all icons are in one line. A single attachment shows its number too, as in the item pane.
- **Press Delete again for the next paper (#138, @alberti42):** after you remove a paper with `Delete` or `Shift+Delete`, Zinc selects the one below it, as a mail program does. Before, nothing was selected and the next `Delete` did nothing. Holding the key removes only one.
- **Undo no longer takes back the wrong change (#139, @alberti42):** Zinc cannot undo every change, for example a new note or an attached file. `Ctrl+Z` then took back an older change without saying so. Now it changes nothing, says which change it cannot undo, and names the change that the next `Ctrl+Z` takes back. The same when an undo fails: before, no older change could be undone any more. The message after an undo also names the paper.
- **Stop the search index (#140, @alberti42):** the message of **Rebuild** and **Index missing files** has a **Stop** button, and so has the row in **Settings > Files**. Before, the index could only be stopped by quitting Zinc. If you close the message, it no longer comes back; the status bar shows **Indexing…** until the index is done. The files that Zinc reads by itself after an import show there too, and **Stop** ends that as well.

### Contributors

- **Andrea Alberti (@alberti42):** copying papers to another library (#135), undo that can be trusted (#139), the next paper after Delete (#138), a Stop button for the search index (#140), and attachment icons in one line (#137). He also suggested the panel to customise both views (#130).
- **@tuoyuangui:** reported the highlights that covered the text, with a PDF that showed it (#134).

## [0.10.1] - 2027-01-01

### Added

- **Sort, group and filter citation styles (#131, asked for by @alberti42):** the list under **Settings > Cite** is now in alphabetical order. You can also sort it from Z to A or by the latest update, group it by field of study or citation type, and show only one field of study, for the installed styles and for the ones online. The styles in the document settings of the Word and LibreOffice add-ins are in alphabetical order too.
- **Assistants can keep notes in a file (#121, @alberti42):** an assistant that uses Zinc's tools can now create a file, `AGENTS.md`, in a collection or on a paper. It writes down there what it learned, and finds it again in the next conversation. Zinc shows the file as **AI notes**. In a group library, AI Chat asks you, because everyone in the group gets the file. See [AI notes](https://aborakati.github.io/zinc/user-guide/mcp/#ai-notes).
- **A section for AI notes (#122, @alberti42):** the item pane shows the files in which assistants keep their notes in a section of their own, **AI notes**, below the attachments. To see them among the other attachments, turn off **Settings > AI > Show AI notes in their own section**.
- **Reopen your tabs at the start (#115, @MDrueke):** switch on **Reopen tabs at the start** in **Settings > General**, and the papers, notes and library tabs of last time are open again. It is off by default.
- **Ask while the assistant is still working:** press **Enter** during an answer, and your question waits above the message box until the answer is finished. **Send now** gives it to the assistant at once: Claude Code and Codex take it into the running answer, other assistants are stopped first.
- **Several chats at once:** **+** in AI Chat now opens another chat beside the first, each with its own assistant, and the chats are tabs at the top of the sidebar. Drag a chat to the tabs of the window to give it the whole width or to have it beside a paper, and drag it back when you like.

  ![A chat in a tab beside the library, and another chat in the sidebar](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.1-chat-tabs.webp)

- **Previous chats:** the clock at the top of AI Chat lists the chats your assistant kept, with a search for their titles. Click one to read it again and go on with it, also after you have closed Zinc. The assistant keeps the chats, not Zinc, so this works with assistants that can list them, such as Claude Code, Codex and Oh My Pi. **Show chats of all assistants** adds those of the others.

  ![The list of previous chats with the search field](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.1-previous-chats.webp)

### Changed

- **Customise the view you are in (#130, suggested by @alberti42):** the button in the sort bar is now only an icon and leaves more room for the sort levels. The Classic view has it too, with its own options: the columns, the selection checkboxes and the order of files and notes. The entry in the tools menu follows the view as well.
- **Attachments before notes (#128, @alberti42):** the item pane now shows the attachments of a paper before its notes, as Zotero does. If you changed the order of the sections, yours stays. To change it, choose **Edit layout** in the Tools menu, and drag the grip on the heading of a section.
- **A label for the main file (#129, @alberti42):** if a paper has several files, the label **Main** marks the one that **Open PDF** opens. It no longer moves to the top: the attachments are shown by the date they were added, and in the list the notes come after them.
- **Sort the files and notes of a paper (#129, @alberti42):** with the **Customise** icon, choose **By date** or **By title**. **Open PDF** opens the same file in both orders.

### Fixed

- **AI Chat no longer freezes Zinc while it searches a large library:** the assistant now reads the library away from the window, and its passage searches are much faster. Closing Zinc while the assistant works no longer waits for its searches either.
- **Find Full Text no longer takes the PDF of another paper:** for a paper without a DOI, OpenAlex is searched by the title, and Zinc took the first result, even if it was another paper with a similar title. Now the title has to match.
- **AI Chat quotes the right PDF:** if a paper has several files, such as an article and a supplement, the assistant now quotes the one that matched, and a click on the citation opens that file.
- **AI Chat keeps to the files you gave it:** in a chat about selected papers, the assistant can no longer read a file that you add to one of them later. Start a new chat to include it.
- **The assistant knows why it cannot read a paper:** it is told whether the PDF is missing, not downloaded to this computer, or an e-book or a web page, instead of always "this item has no PDF". PDFs whose file type is missing or has extra details are found as well.
- **AI Chat in group libraries:** the assistant can now read the papers of a group library, and a chat you start there is about that library. Before, it found them but could not open them.
- **AI Chat no longer gets stuck:** an assistant that never answers can be closed and no longer keeps Zinc from quitting. One that does not stop when you press Stop is let go after 15 seconds.
- **Your question no longer gets lost:** if the session has expired, for example after the computer slept, the question you send connects again, and the assistant goes on with the same chat if it can open earlier ones. While a plugin uses the assistant, your question waits until it is done.
- **Very long chats keep working:** after about 250 questions the sidebar stopped updating. Now it shows the newest 500 messages.
- **A PDF when the browser finds none (#114, @MDrueke):** if you save a paper with the Zotero Connector and the browser cannot download its PDF, the Connector asks Zinc for an open-access copy. Zinc never looked for one. Now it searches the sources chosen under **Settings > Find Full Text** and attaches the PDF. It does this only for papers with a DOI, so that you do not get the PDF of another paper.
- **The Zinc Connector finds more PDFs and keeps Zinc free:** if the page has no PDF that can be downloaded, it now looks in the sources you chose under **Settings > Find Full Text**, like the rest of Zinc. Before, it had a short list of its own. While it searches, you can go on changing your library. The same goes for papers an assistant adds.
- **Enter sends while the assistant is still connecting:** after you open AI Chat, Zinc connects to the assistant for a few seconds, and until then Enter and the send button did nothing. Now your question is sent as soon as it is connected.
- **Scrollbars in the menus of AI Chat:** long lists, such as the modes and models, show a scrollbar while the pointer is over them.

### Contributors

- **Andrea Alberti (@alberti42):** notes files for assistants (#121) and their section in the item pane (#122), attachments before notes (#128), and the label for the main file (#129). He also asked for sorted citation styles (#131) and for options that fit the view (#130).
- **Moritz Drüke (@MDrueke):** open-access PDFs for the Zotero Connector (#114), and tabs that open again at the start (#115).

## [0.10.0] - 2026-12-31

### Added

- **Interface languages and language packs (#111):** switch Zinc's menus, dialogs and settings to another language under **Settings > Appearance > Language** without restarting, leaving your library data and PDFs untouched. Zinc starts in English until you pick another language or choose **System language**. Simplified Chinese and Arabic are included as machine translations that native speakers have not checked yet (with mirrored right-to-left layout for Arabic, tested on Linux only so far), and other languages can be installed as data-only `.znplugin` language packs in **Settings > Plugins**.

  ![Zinc with its menus and buttons in Simplified Chinese](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.0-languages.webp)

- **AI Chat can look at pages as pictures:** for scans, figures and formulas. It asks before more than 15 pages of a paper for one question, and again after 60. You can give this to another assistant or model in the chat settings.

  ![An AI Chat answer about a page it looked at as a picture, with Read aloud and Read with explanations below it](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.0-ai-chat.webp)

- **Hear AI Chat answers:** **Read aloud** under a finished answer reads it with your Read Aloud voice, or one you choose in the chat settings. Tables, formulas, code and web addresses are said sensibly, and **Read with explanations** has a model put them into plain sentences first.
- **Ask AI Chat to read a paper to you:** "read me the abstract" opens the PDF and starts Read Aloud there. Zinc asks first before it uses an online voice that may cost money.
- **Choose the assistant's mode, model and more in AI Chat (#123, reported by @alberti42):** menus under the message box and in **Chat settings** change the settings the assistant offers, such as its mode, model and thinking level, and Zinc remembers your choice for the next chat. Assistants and models now show their logos. Before, they could only be read, and the mode was shown twice.

  ![The message box of AI Chat with the assistant, model, effort and mode buttons, and the list of modes open](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.10.0-chat-menus.webp)

- **OpenCode and Oh My Pi in AI Chat:** they are now listed like Claude Code and Codex when Zinc finds them on your computer. Zinc starts them so that they ask before they change files or run commands. If you added OpenCode before, from the list or by its command, it stays as it was.
- **Tools from plugins:** plugins can bring tools for assistants. In **Settings > AI > Tools from plugins** you choose for each plugin whether AI Chat and other AI apps may use them; both are off at first. AI Chat asks you before every single use and shows the plugin and everything that is sent to it. Other AI apps get only the tools you agreed to: those that an update adds or changes wait until you offer them too.
- **Ready-made prompts from plugins in AI Chat:** plugins can bring prompts, which you find in a menu at the message box. Picking one adds its text to your message, and you send it yourself. For plugin authors, the new guide *Prompts for AI Chat* shows how.
- **A switch for other AI apps:** **Settings > AI > Let other AI apps use your library** lets AI apps you connected, such as Claude Code, use your library, or stops them all at once. If you already use Zinc, it is on and your apps stay connected. New users start with it off. On Windows it also covers the AI tools of the Word add-in, but an add-in you already have does not update by itself: close Word and click **Reinstall** under **Settings > Integrations**.
- **Plugin actions beside selected PDF text (#99, @letrangerj):** plugins with Reader access can add buttons to the floating text selection popup, for tools such as translation or dictionaries.
- **Give a file a title (#120, @alberti42):** right-click a file and choose **Edit Title…**. The file keeps its name. When you rename a file, a title that was only its old name now changes with it, as in Zotero.
- **Hide groups you do not need (#126, @alberti42):** right-click a group in the sidebar and choose **Hide Group**. Right-click **Group Libraries** and choose **Show Hidden Groups** to see them again. Hidden groups still sync.

### Changed

- **Programs must ask before they change your library. Scripts that write need an update:** until now, any program on your computer could change your library through Zotero's local address (`/api/users/...` and `/api/groups/...`, ports 23119 and 23120) without Zinc asking, although the guide said that it could only read. Now Zinc asks you, as Zotero 10 does: **Deny**, **Allow** for one change, or **Always Allow**. You can take a permission back under **Settings > Integrations > Programs that may change your library**. Reading, the browser save button, Word and LibreOffice work as before. **If you wrote a script that changes the library this way, it now gets the error 428 or 401** until it asks for a key. [The guide](https://aborakati.github.io/zinc/user-guide/zotero-plugins/#if-you-write-scripts) shows how, and tools made for Zotero 10, such as `pyzotero` 1.18, already do it. Better BibTeX requests that change something (`autoexport.add`, `collection.scanAUX`, `item.regenerate_key`) ask each time.
- **AI Chat asks before the assistant uses the `zinc` command to change your library:** before, only changes with Zinc's own tools asked. Commands that only read, and commands you run yourself, do not ask. An assistant that wants to can still get around this; [the guide](https://aborakati.github.io/zinc/user-guide/ai-chat/#what-approval-does-not-cover) says how.
- **All AI settings on one page (idea by @alberti42 in #122):** **Settings > AI** now holds AI Chat, the tools for other AI apps, and search by meaning (semantic search), which was under General before. Your settings stay as they are.
- **Double-click the preview of a card (#125, @alberti42):** in the List view, one click on the picture of a PDF opened it. Now one click selects the paper and a double-click opens the PDF, as in the item pane. The icon of a website works the same way. A PDF without a paper opens with a double-click on its card too.
- **Sharp previews at every size (#112, @alberti42):** the pages in the item pane, at the top and under **Files**, are now drawn for the exact size they have on your screen. While you resize the item pane they are stretched, and they no longer flicker.
- **The same width everywhere in the item pane (#112, @alberti42):** the sections are now as wide as the preview at the top, and a PDF under **Files** no longer has a second grey frame. Its pages grow with the item pane.
- **Less memory:** Zinc keeps the previews it prepared in much less memory, and reserves less for drawing PDFs. On Linux it also returns memory that it no longer needs. Previews appear as quickly as before.
- **Safer questions in AI Chat:** **Allow** works only after the question has been in its place for a moment without typing, so a click or key meant for something else is not an answer. Dialogs, menus and messages of plugins wait while Zinc asks whether an assistant, a program or a new plugin may do something.

### Fixed

- **Papers from zotero.org and from other programs are found:** a paper that a program added or changed through Zotero's local address (`/api/users/...`, for example with `pyzotero`) was missing from **Full text** in the search box and New Tab, and from the search of AI Chat, of connected AI apps and of the `zinc` command, until something else changed it. Its notes were also missing from **Everything**. The same happened to **every paper that arrived or changed through the sync with zotero.org**, and to papers changed by a linked `.bib` file or by your choice in a sync conflict. After the update, Zinc repairs the search of your library once, in the background, so papers that were missing or found by their old text are found as they are now.
- **Whole sentences in Reading View and AI Chat:** a sentence that goes on in the next column or on the next page is no longer cut in two, with a caption, a note or the page title in between. In papers with many formulas, each printed line was a paragraph of its own; now the lines of a paragraph stay together.
- **Tables in Reading View and AI Chat:** many more tables with a caption and lines are now read with their rows and columns, also those with a line around every cell, and a source in an AI answer marks the row it means. Formulas and figures are no longer shown as tables. Where a table cannot be read with certainty, the assistant is told to look at its picture.
- **Headings in Reading View and AI Chat:** lines of text are no longer shown as headings, long titles are one heading instead of several, and bold headings in the size of the text are found.
- **Long documents are read to the end:** AI Chat and Reading View stopped after page 120 of a long document without saying so. Now they have all pages, up to 2,000. For a longer document, both say which pages are missing.
- **Hidden text in PDFs:** some files hold text that you cannot see, such as white letters on white paper, and it can tell an AI assistant to praise the paper. AI Chat, Reading View and Read Aloud now leave such text out, and the assistant is told on which pages it is. The text layer of scanned pages is kept.
- **Hyphens at the end of a line:** "open-domain" became "opendomain" when a line ended after the hyphen. Zinc now looks at how the document writes the word elsewhere and keeps hyphens that belong to it.
- **Chinese and Japanese PDFs:** spaces between the characters of stretched lines ("乙 炔 雌 醇") are gone from Reading View, AI Chat and copied text, and Find finds such words.
- **Arabic, Persian and Hebrew PDFs:** in many of these files each word came out backwards, so Find did not find it, and copied text, Read Aloud, Reading View and AI Chat were wrong. Words now have their letters in the right order, also beside Latin words and numbers. Find treats the Arabic and Persian forms of the same letter alike and ignores vowel signs. In Reading View, long paragraphs in these languages can still stand partly outside the column.
- **Links to a passage of a long book:** opening one from AI Chat no longer stops the window while Zinc reads the book.
- **AI Chat right after Zinc starts:** a chat opened while Zinc was still starting said that the assistant could not add, organise or export anything. The chat now waits until Zinc has started, and the assistant gets all tools.
- **Your assistant asks in the chat:** if you also connected your assistant to Zinc for use outside the chat, AI Chat now keeps it on Zinc's tools in the chat, which ask you before each change. This works fully for Claude Code and Codex, and partly for others; the user guide has a table. Your assistant's own settings are not changed.
- **Antigravity finds Zinc again:** **Add to Antigravity** in **Settings > AI** wrote to a file that current versions of Antigravity do not read. It now writes to the right one, and Antigravity can use your library while Zinc is closed too. If you added Zinc before, press the button once more.
- **The key of your own speech server is kept after a restart:** with an API key for an **OpenAI-compatible server**, Read Aloud stopped sending it once Zinc was closed, so a server that asks for it refused to speak until you entered the key again. This was so since Read Aloud arrived in 0.4.15.
- **Tools made for Zotero 10 can add papers through the local address:** `pyzotero` and Zotero MCP servers refused to write to Zinc, or said that a paper was not added when it was. Zinc now sends the `Zotero-Server-ID` and the list of new keys that they look for.
- **Folded sections stay folded (#124, @alberti42):** **Saved Searches** and **Group Libraries** in the sidebar were open again after each start. Zinc now remembers them. A link and a new saved search open the section they belong to.
- **The save button of a saved search is no longer cut off (#132, reported by @alberti42):** when you edited a saved search, the buttons did not fit in the window, and only the icon of **Save Changes** was visible. **Add condition** and **Add group** are now right below the conditions. In the other dialogs, buttons go to a second line when they need the room.
- **An emptied field stays empty (#127, @alberti42):** if you deleted the text of a field in the item pane, such as the date, and then clicked elsewhere, the old text came back. Now Zinc saves the empty field, as it already did with `Enter`. A title keeps its text.
- **Keys in the log:** with the most detailed log level (`ZN_LOG=trace`), Zinc wrote whole requests, with their keys, into its log file. It no longer does.

### Contributors

- **Andrea Alberti (@alberti42):** sharp previews and one width in the item pane (#112), titles for files (#120), folded sections stay folded (#124), the double-click on the preview of a card (#125), hidden groups (#126), and a field that stays empty (#127). The page with all AI settings (#122) and the menus for mode and model (#123) go back to an idea and a report of his, and he reported the cut-off save button (#132).
- **@letrangerj:** plugin actions beside selected PDF text (#99).
- **@tuoyuangui:** asked for Zinc in other languages, first of all Simplified Chinese (#111).

## [0.9.7] - 2026-12-30

### Added

- **Group libraries sync with zotero.org (#102, @alberti42):** **Sync now** and the automatic sync now also bring your Zotero groups into Zinc, with their collections and files, and send your changes to the groups you may edit. They appear in the sidebar under **Group Libraries**. Before, only My Library was synced.
- **Changes from zotero.org arrive within seconds (#104, @alberti42):** with **Sync automatically** on, zotero.org now tells Zinc when something changed on another computer or tablet, and Zinc syncs right away. Before, this could take up to 5 minutes.
- **Answer an assistant's questions in AI Chat:** pick an option, tick several, type your own answer, or dismiss the question. Requests to use a tool now show every choice the assistant offers.
- **Previews that are there at once (#109, @alberti42):** when you stop at a paper, Zinc draws the first pages of the papers above and below it in the background, so their preview at the top of the item pane appears without a wait. On battery it does not, unless you choose **Always** under **Settings > Layout > Prepare nearby previews**.
- **Pictures in What's New:** the notes about a new version can now show what changed.
- **Plugins can set "Date Added" (#92, @alberti42):** a plugin that you allow to change your library can set when an item was added, and the date syncs to zotero.org and Zotero. Zinc shows the main file of a paper first and its other attachments by this date, so a plugin can now sort them. The sample plugin **Attachment Order** shows how.

### Changed

- **Sync when you come back to Zinc (#103, @alberti42):** with **Sync automatically** on, Zinc now also syncs when you come back to it from another program, unless it synced less than a minute ago. So changes from another computer or your tablet arrive before you go on working. Before, this could take up to 5 minutes.
- **Faster previews (#109, @alberti42):** when you select a single paper, Zinc draws its preview right away, and the item pane changes in one step together with it. Zinc still waits while you hold an arrow key.
- **A wider item pane (#113, @alberti42):** in a large window, you can now drag the item pane to up to 60% of the window. Before, it stopped at 620 px. The list always keeps some room, and in a smaller window the item pane gets narrower by itself.
- **Quicker start on a busy computer:** Zinc shows the window with your first items before it loads the rest of the library.

### Fixed

- **AI Chat finds your assistants on a Mac (#117, reported by @alberti42):** when Zinc was started from the Finder or the Dock, it did not see Claude Code or Codex in folders such as `~/.local/bin`. Now it looks in the usual folders, also for Node.js. **Chat settings** shows which program it found, and you can add folders of your own.
- **The privacy notice of AI Chat says what to do:** it asks you to select an assistant first, instead of showing a grey button. The button is now called **Accept**.
- **Zinc stayed in front of other windows:** on Windows, the window could remain on top after a start, even when you clicked another window.
- **Smoother maximize and restore on Windows:** the window now shows its new layout from the first moment of the animation. Before, it was empty for a moment.
- **Files that nobody uploaded no longer count as failed (#102, @alberti42):** when an entry on zotero.org names a file that was never uploaded there, Zinc does not ask for it any more. Before, the message after each sync said that it could not be synced.
- **A busy group no longer holds up your other groups:** when others kept changing a group while Zinc read it, the groups after it were not synced. Now they are.
- **New rights of your zotero.org key always reach your groups:** when a sync stopped at the wrong moment, a group could stay read-only, or stay open for changes, although the key had new rights.
- **No column under the AI Chat:** with a section of the item pane in a column of its own, the chat could cover the columns at the right. Now they get narrower, and in a small window the item pane is hidden, as it is without such a column.
- **Double-click in text fields (#116, @MDrueke):** a double-click on a word in the search box, or in any other text field, now selects the word, and a triple-click selects the whole line. Before, both only moved the cursor.
- **No more thin line through the text of a PDF (#119, @MDrueke):** at some zoom levels, a line one pixel high or wide could cut through the letters where two parts of an enlarged page meet.
- **Screen readers on Linux know where Zinc is:** under X11, Zinc did not tell accessibility tools where its window was, so they could not click its buttons or point at them.
- **Screen readers say more about your papers:** a paper in the item list is now read with its title, authors and year, not only its title, and the count at the bottom of the window is read too. Clicking a paper from a screen reader or another accessibility tool now works when the paper is only partly in view.

### Contributors

- **Andrea Alberti (@alberti42):** group libraries (#102), changes from zotero.org within seconds (#104), sync when you come back to Zinc (#103), previews that are there at once (#109), a wider item pane (#113), "Date Added" for plugins (#92), and reported that AI Chat did not find assistants on a Mac (#117).
- **Moritz Drüke (@MDrueke):** double-click in text fields (#116), and no thin line through the text of a PDF (#119).

## [0.9.6] - 2026-12-30

### Added

- **Diagrams, formulas and charts in AI Chat:** answers can contain drawn diagrams (Mermaid), formulas (LaTeX), tables that you can sort, charts, cards of your papers and choices to pick from. You can open a diagram larger, and copy a formula or the data of a table or chart.

  ![An AI Chat answer with a formula and a flowchart](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.9.6-ai-chat.webp)

  ![An AI Chat answer with a bar chart](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.9.6-ai-chat-chart.webp)

- **Add assistants to AI Chat from a list:** search assistants that work with Zinc, install one with a click, and sign in from the chat. You no longer have to type a command.
- **Attach things to a question:** selected papers, the open PDF and highlighted text show in the message box and can be removed. Drag papers onto the chat, right-click them and choose **Add to AI Chat**, or attach files and images.
- **Two pages side by side in the PDF previews (#107, @alberti42):** a new button on the preview at the top of the item pane, and on the previews under **Files**, shows two pages next to each other, in about half the height. So you can recognise a paper by the figures on its first pages, also on a small screen. The arrows then turn two pages. Zinc keeps this choice after a restart, separately for the top and for **Files**.

  ![The preview in the item pane, showing two pages next to each other](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.9.6-two-pages.webp)

- **Your own order for the sidebar (#106, @alberti42):** drag a heading, such as **Group Libraries**, to move that part of the left sidebar up or down. **Settings > Appearance > Sidebars** has **Up** and **Down** buttons for it, and **Reset** restores the default order. Tags stays at the bottom.
- **PDF selections for plugins (#98, @letrangerj):** a plugin that may read the reader can now react when you select text in a PDF, and when the selection goes away.
- **Links to papers (#95, @alberti42):** a `zinc://` link in your notes or in another program now selects the paper in Zinc, or opens its PDF at a page or at a highlight. The link can also contain the citation key (`@miller2025`). **Copy Link** in the right-click menu gives you the link of a paper, of one of its files, of a collection or of a saved search, and the link button on the card of a highlight gives you the link of that highlight. Links from Zotero work when you write `zinc` in place of `zotero`.

### Changed

- **Big libraries load faster:** after the first items show, the rest of the list now loads in about half the time.
- **AI Chat connects by itself:** it uses the assistant you used last. The list of assistants only shows the first time, or when none can be used.
- **Fewer messages:** Zinc no longer shows a message for something you can already see, such as copying, tagging, marking as read, opening a link or a folder, or changing a setting. Problems, finished background work, moves to the Trash and hints still show one.
- **AI Chat works with your whole library:** it searches all your papers and notes by default and can use every library tool that other AI assistants get from Zinc. It asks you before each change. You can still limit it to some papers in the chat settings.

  ![AI Chat asks before it adds a tag, with Don't allow and Allow buttons](https://raw.githubusercontent.com/ABorakati/zinc/main/gpui-rs/assets/whats-new/0.9.6-ai-chat-approve.webp)

- **AI Chat shows that it is working:** a moving bar, the current step and the time taken, with a clear stop button. It also has a scrollbar, elastic scrolling, and answers you can select and copy.
- **AI Chat button:** it is hidden while AI Chat is off.
- **Scrollbars in the item pane hide when you do not use them (#108, @alberti42):** they appear while you scroll or when the mouse is on them, and then fade out. This follows the system: on a Mac, **System Settings > Appearance > Show scroll bars**, and on Windows, **Settings > Accessibility > Visual effects > Always show scrollbars**. The web version always hides them. The PDF previews under **Files** now have a scrollbar too.

### Fixed

- **A wide AI Chat cut off the item pane:** the item pane and the sidebar now get narrower to make room.
- **Links in notes:** a web address or a `zinc://` link that you paste into a note is now a link, and a click opens it. A link to an item selects the item in the same window. Before, only a typed web address became a link, and you had to hold `Ctrl` to open it.
- **Page links in notes:** a click on a highlight that you added to a note opened the PDF, but not at its page.
- **Typing in AI Chat with a PDF open:** keys such as space scrolled the PDF instead of reaching the message box. While the chat has the focus, every key now stays there.
- **Buttons of plugins (#94, @alberti42):** after a click on a button or a menu entry of a plugin, Zinc no longer shows a message with internal names, such as "Plugin action: refresh", or says "Library updated externally". A message now appears only when something went wrong. Buttons that a plugin turns off are greyed out. A change that a plugin makes to an item now shows in the list and the item pane by itself.
- **No more crash when a window closes on a Mac (#97, @alberti42):** Zinc could quit unexpectedly when one of its windows closed: at the first start with a new library, when the small window with the progress went away, or when the citation picker closed after **Cite Quote**.
- **Undo while you type (#90, @alberti42):** `Cmd+Z` (`Ctrl+Z` on Windows and Linux) now takes back your last change in a text field, and `Cmd+Shift+Z` (`Ctrl+Y`) brings it back. Before, these keys did nothing there.
- **Editing keys in text fields (#90, @alberti42):** on a Mac, `Cmd` or `Option` with the arrow keys, `Ctrl+A`, `Ctrl+E`, `Ctrl+D` and the other usual keys now work, also with `Shift` to select. `Ctrl+A` selected everything before and now goes to the start of the line; `Cmd+A` selects everything. On Windows and Linux, `Ctrl` with the arrow keys moves by word, and `Shift+Home` and `Shift+End` select.
- **Long text in a field (#90, @alberti42):** when you edit a long title or web address, the text now moves with the cursor. Before, the cursor left the field and you typed without seeing it.
- **No more "Double-click to open" over the previews (#107, @alberti42):** the tip covered part of the page and got in the way of the buttons on the preview. A double-click still opens the file.
- **The arrow back on the preview at the top of the item pane (#100, @alberti42):** when you scroll down on the first page, **‹** is now active and brings you back to the top. Before, it stayed grey. Partway down any other page, it goes to the top of that page first.
- **Files dropped on a paper (#93, @alberti42):** a file that you drop on the item pane, or on an expanded paper and its attachments in the list, is now attached to that paper. Before, Zinc added it to the library as an item of its own. Dropping a file elsewhere on the list still adds a new item. While you drag, a label says what will happen, such as **Attach to** and the title of the item. Files dropped right after a key press are no longer ignored.
- **Linked files in your own base folder:** with a folder chosen under **Settings > Files & Storage > Linked attachment base directory**, or one set in Zotero, Zinc looked for linked files in another place and could not open them. Opening, previews, **Show File**, plugins and AI Chat now use that folder, and a change works at once.
- **Attachments folder in Settings:** it named, and opened, a folder that Zinc does not use. It now shows where the files you add are stored.
- **Copy text in the reader with the keyboard (#105, @MDrueke):** `Ctrl+C` (`Cmd+C` on a Mac) did nothing for text selected in a PDF or in Reading View, and only the **Copy** button worked. It now copies the selected text, whichever annotation tool is on.
- **The reader's annotation keys work:** `Alt+1`, `2`, `3`, `6`, `7` for the tools, `Alt+8` (`Alt+4` in Reading View) for the next colour, `1` to `5` to pick one, `S` to select, `Ctrl+Alt+1` and `2` to mark selected text, and `Delete` for the selected annotation did nothing.
- **Go to a page:** `Ctrl+Alt+G`, or a click on the page number in the reader's toolbar, now lets you type a page. Before, there was no box.
- **Moving in a PDF:** `Page Down`, `Page Up`, `Space` and the up and down arrows jumped a whole page. They now scroll, and the left and right arrows move sideways across a page that is wider than the window.
- **Find next and rotate in the reader:** `Ctrl+G` turned the page instead of going to the next match, and `Ctrl+]` and `Ctrl+[` asked to change the file. They now step through the matches and turn the view; with `Shift`, the current page is rotated in the file.
- **Bold in a note:** `Ctrl+B` showed or hid the sidebar instead. In a note, the note's own keys now come first.
- **Keys after closing a dialog or tab:** shortcuts could stop working until you clicked somewhere.
- **Keys that depended on where you last clicked:** copying a citation or bibliography and `Esc` now also work from the sidebar and the details pane, and the zoom keys of a picture tab work wherever you clicked. `Ctrl+1` there goes to the first tab again.
- **Search from anywhere:** `Ctrl+Shift+K` in a document now puts the cursor in the search box, and `Ctrl+Shift+F` opens Advanced Search from every tab. `Esc` also clears a tag filter.
- **Keys shown on a Mac:** menus, tooltips and Settings said `Ctrl` where the key is `Cmd`.

### Security

- **Two security updates on Linux (#110, @alberti42):** Zinc uses newer versions of two libraries that talk to the desktop (`zbus` and `zvariant`).

## [0.9.5] - 2026-12-29

### Added
- **AI Chat (optional):** ask about your papers in a sidebar, with links that open the exact lines, figures and tables. It uses Claude Code, Codex or Antigravity with the sign-in you already have. It is off until you turn it on during first setup or in **Settings > Integrations**, and changes to your library need your approval.
- **Manage notes, collections, tags, export, and import from AI assistants:** AI assistants and the `zinc` command can now read and edit notes as Markdown while protecting images, colours, citations, and annotations (`manage_notes`), rename, move, or delete collections with confirmation (`manage_collections`), list, rename/merge, or delete tags while keeping tag colours (`manage_tags`), export libraries or collections in standard formats (`export_items`), and preview or import reference files (`import_items`).
- **Find and apply reference updates from AI assistants (#96):** AI assistants can now check papers for missing details and published versions of preprints (`find_reference_updates`), then apply only the fields you choose (`apply_reference_updates`) while keeping citation keys, tags, collections, notes, attachments, and preprint details in Extra.
- **Open PDFs in another app:** **Settings > Reader > Open PDFs with** opens them in your computer's default app or an app you choose, instead of Zinc's reader. **Open in Default App** is now in the right-click menu of a paper too.
- **Hide and minimize with the keyboard (#79, @alberti42):** on Windows and Linux, `Ctrl+H` minimizes all Zinc windows and `Ctrl+M` the one you are in. On a Mac, `Cmd+H` hides Zinc, `Option+Cmd+H` hides the other apps, and `Cmd+M` minimizes the window.
- **Custom columns (#77, @alberti42):** plugins can add their own columns to the Classic view, for example with a rating or a number of citations. Choose them under **Plugin Columns** in the column menu, drag them where you want them, and click a header to sort.
- **Plugins can rename files (#78, @alberti42):** a plugin that you allow to change files can give the file of an attachment a new name (`attachments.rename-file`). Files that Zinc leaves alone, such as those in Zotero's own folder, keep their names.
- **Chinese title sample plugin** (#73, @Durees) lets you review a local Ollama translation and save it in Extra while keeping the original title.

### Changed
- **Less battery and disk use while Zinc is idle (#88, @MDrueke):** Better BibTeX, two-way `.bib` auto-exports, watched documents, local Zotero sync and the edge citation sidebar no longer wake Zinc or open the library database again and again when nothing has changed.
- **A menu for each attachment (#76, @alberti42):** right-click an attachment or a note below an item, or press `Shift+F10`, to open the file, open it in your default app, show it in Finder, Explorer or your file manager, rename it, or move only this one to the Trash. **More actions** in the item pane has the same entries.
- **Moving through papers with one section in view (#64, @alberti42):** each paper you select now starts at the top of the section whose tab is highlighted in the item pane, whether you clicked the tab or scrolled there. A click on a tab, such as **Tags** or **Related**, brings its section to the very top. Before, the last sections often stopped halfway, and each paper showed a different place.
- **The top of the item pane keeps its size (#64, @alberti42):** once you make the preview small or large, it stays so for the next papers. Before, it went back to its starting size with each paper.
- **Your own height for the PDF preview (#69, @alberti42):** the expand button on the preview in the item pane now shows the whole first page. A new button, **Fit height to page**, appears when a paper leaves too little or too much room for the page. Zinc keeps this height, or the one you drag the line below the preview to, when you click or edit below it, select other papers, or restart Zinc. A double-click on the line goes back to the standard height.
- **The buttons no longer cover the PDF preview (#69, @alberti42):** the buttons and page arrows on the preview appear when the mouse is over it, or after a tap on a touch screen.
- **Double-click the preview to open it (#69, @alberti42):** a PDF or an image in the item pane now opens in the reader with a double-click, as in the item list, and only the expand button makes the small preview large. Before, one click did this, also by accident.
- **More room on small screens (#72, @alberti42):** the number of items is shown once, in the status bar, instead of three times. The table no longer has a bar of its own at the bottom, and the sort levels have the whole width of their bar.
- **The box at the top of the list deselects first (#72, @alberti42):** when any item is selected, a click on it now deselects everything. Before, it selected all items first. This replaces the **Clear** button.
- **Buttons and icons that stay in place (#72, @alberti42):** beside the small preview, **Open PDF** and the other buttons no longer move down for papers with a long title or many authors, and the numbers on the section tabs no longer move their icons.
- **Double-click to open files in the item pane (#72, @alberti42):** snapshots, web addresses and the attachments under **Files** now open with a double-click, as in the item list.
- **One card for each attachment (#72, @alberti42):** the item pane listed attachments twice, first the previews and then the buttons. Now each attachment has one card with a button that shows the file in Finder, Explorer or your file manager, and a **More actions** menu. In that menu, **Rename File…** shows the name of the file, so that you can change it.
- **The main file comes first (#72, @alberti42):** the file that **Open PDF** opens is now the first attachment, in the item pane and in the list, also when a saved web page was added before it.
- **Straight to the attachment you click (#72, @alberti42):** a click on an attachment below a paper in the list now scrolls the item pane to that attachment. Before, it went to the beginning of the **Files** section.
- **PDF preview under Files (#72, @alberti42):** the preview is as high as one page, and arrows on it turn the pages. The name and the size of the file share one line. A padlock locks scrolling, so that scrolling over the preview moves only the item pane, and Zinc remembers it after a restart. The buttons **Fit to width** and **Open in Reader** are gone.
- **Collapsed sections stay collapsed (#69, @alberti42):** Zinc remembers which sections of the item pane you collapsed when you restart it. Before, all of them were open again.
- **Attach File copies the file into the library (#75, @alberti42):** **Attach File…** only linked to the file, so it was not synced and was lost when the original was deleted. Zinc now keeps a copy, and the original stays where it is. **Link to File…** is a new entry for a link.
- **Faster answers to the browser, Word, the tray icon and the global shortcut (#67, @MDrueke):** Zinc now reacts at once. Before, it could take up to 400 ms.
- **Less battery use while Zinc is idle or in the background (#67, @MDrueke):** the window looks for new work every 5 seconds when nothing happens, instead of 2.5 times a second. The background service looks every 2 seconds instead of 10 times a second.
- **Less battery use on Linux with X11 (#66, @MDrueke):** the shortcut that opens the citation picker from other apps no longer looks for key presses 25 times a second. It now waits for the key.

### Fixed
- **PDFs beside another pane:** with two tabs side by side, **Fit width** made the page as wide as the whole window, so the text was cut off at both sides. It now fits the space the reader has, and the toolbar does too.
- **Linked files with a base folder in AI tools:** AI assistants and the `zinc` command now resolve linked attachments saved relative to your chosen base folder (or Zotero's linked-file folder) in `get_item`, `get_file_path`, `get_fulltext`, and the PDF tools, and pick up setting changes without restarting Zinc.
- **Safer PDF output files in AI tools:** `pdf_edit` no longer overwrites existing output files, blocks system, startup, credential, network, device, Zinc library/storage, and Zotero data folders (including through links), checks every part of `split` before writing, and rejects relative output paths over HTTP (they continue to work with the `zinc` command). `pdf_annotate` is now marked as destructive because it can delete annotations.
- **Changes by other programs:** when another program changed the library, Zinc could miss it and keep showing the old list. It could also say "Library updated externally" after your browser saved a paper.
- **Web links below an item (#76, @alberti42):** a double-click or `Enter` on a web link in the list now opens it in your browser. Before, it opened a tab in Zinc or said "File not found".
- **No menu for a hidden item (#76, @alberti42):** when the selected item was in a collapsed group, `Shift+F10` opened its menu over the other items. **Move to Trash** then removed an item that you could not see.
- **Show File for a deleted file (#76, @alberti42):** Zinc now says that the file is not on this computer. Before, it said that it had opened the folder.
- **Long file names (#78, @alberti42):** renaming a file failed when the new name was long and in a script such as Chinese or Japanese. Zinc now shortens the name.
- **Window menu on a Mac (#79, @alberti42):** **Minimize**, **Zoom** and **Close Window** in the menu bar did nothing and now work, and the menu bar shows a shortcut you change in Settings right away.
- **Papers with a missing PDF and a good one:** **Open PDF**, a double-click and the preview now use the PDF that exists. Before, they used the one that was added first, even when its file was gone.
- **Preview after renaming a file:** the preview of a PDF or picture in the item pane went blank after **Rename File…**, **Rename from Metadata** or a move, because it still looked for the old file.
- **Files used by two attachments:** Zinc no longer renames or moves a file that an attachment in the Trash also uses. That attachment lost its file, so restoring it did not bring the file back.
- **Timers of plugins (#65, @MDrueke):** when two plugins wait for a timer at the same time, both now get it. Before, the second plugin could take the place of the first one's timer, which then never came.
- **Selecting several items with Shift (#70, @alberti42):** `Shift+Up`, `Shift+Down` and clicks with Shift now extend or shorten the selection from the item where it started. Before, the arrow keys never selected more than two items.
- **Scrolling a PDF preview (#72, @alberti42):** scrolling over a PDF under **Files** moved the item pane at the same time. Each movement now scrolls only one of them.
- **Files deleted while Zinc is open (#72, @alberti42):** when you came back to a paper whose PDF had been deleted in the meantime, the item pane showed a blank page. It now says that the file is missing.
- **New attachments show up in the list (#75, @alberti42):** an attachment that you or a sync added to an open item was missing below the item until you changed to another collection.

### Contributors
- **Andrea Alberti (@alberti42):** a menu for each attachment (#76), clearer attachments and buttons that stay in place (#72), the height of the PDF preview (#69), papers that start at the highlighted section (#64), extending a selection with Shift (#70), attached files copied into the library (#75), columns from plugins (#77), renaming files from plugins (#78), and hiding and minimizing Zinc from the keyboard (#79).
- **Moritz Drüke (@MDrueke):** less work while Zinc is idle (#68, #88), faster answers to the browser, Word and the global shortcut (#67), the shortcut on Linux with X11 (#66), and timers of plugins (#65).
- **@Durees:** the Chinese title sample plugin (#73).
- **@yeruouo:** suggested reference updates through AI assistants (#96).

## [0.9.4] - 2026-12-28

### Added
- **Zinc skill for AI assistants:** in **Settings > Integrations > AI Tools** or on the first-run screen, you can add a small instruction file that teaches Claude Code, Codex and other assistants to use the `zinc` command with your library. It is off until you add it, and Zinc never changes a file that you wrote or edited.
- **Connect an AI assistant in one click:** in **Settings > Integrations > AI Tools**, add or remove Zinc in Claude Desktop, Claude Code, Cursor, Antigravity, and Pi without editing config files by hand. Zinc only changes its own entry and leaves the rest of your assistant settings untouched.
- **Browser extension without the zip:** Zinc now comes with its extension for Chrome and Edge. **Settings > Integrations > Get Zinc Extension** puts it in a fixed folder that you load once. Zinc updates that folder, and the Zinc button in your browser shows **Reload** when a new version is ready. This makes the download about 22 MB larger.
- **Attachment files on your own WebDAV server (#55, @alberti42):** Zinc can keep the files of My Library on a WebDAV server such as Nextcloud, in the same way as Zotero, so both can use the same server. Set it up in **Settings > Sync > Where attachment files are kept**. Before, Zinc asked for a WebDAV address but never moved files there. Items still sync through zotero.org, and files of group libraries stay there.
- **Sync progress (#54, @alberti42):** while Zinc syncs with zotero.org, the status bar shows how much is done, and pointing at it shows the counts, such as "Getting your library from Zotero: 4,500 of 20,273". An empty library says so in place of "No items".
- **Automatic sync with zotero.org (#63, @alberti42):** Zinc now syncs when it starts, about 10 seconds after your last change, and every 5 minutes. **Settings > Sync > Sync automatically** was on by default but did nothing. You start the first sync of a library yourself with **Sync Now**. If you want to sync only by hand, turn the setting off.
- **Sync with Zotero on this computer and zotero.org together:** you no longer have to choose one. Zinc, Zotero and zotero.org stay in step, and changes from all three are combined. If Zotero uses the same account, its changes appear in Zinc at once, and Zinc writes nothing into Zotero's database.
- **A warning before the first sync:** the first time a library syncs with zotero.org or with Zotero on this computer, Zinc says what syncing can change, how many changes are waiting to be sent, and how to back up your Zotero data folder. Nothing syncs until you agree, also not automatically.
- **Backups before syncing, and a way back:** Zinc copies your library before its first sync with zotero.org or with Zotero on this computer, and then once a day before it syncs. Without that copy it does not sync. To go back, open **Settings > Files & Storage > Library backups**. The library you replace is kept too. PDFs and other files are not part of a backup.

### Changed
- **Edits on two sides are combined, as in Zotero:** when a paper changed both in Zinc and on zotero.org, or in Zotero on this computer, Zinc kept only the newer version of the whole paper. It now keeps the changes of both sides, and asks only when the same field was changed differently.
- **Opening Zinc on Windows:** when Windows takes a while to check Zinc for viruses before it can start, for example after an update, an "Opening Zinc" window now appears almost at once. Before, nothing happened on the screen until the check was over.
- **Less battery use while Zinc is idle (#57, @MDrueke):** the connection for Word, LibreOffice and WordCraft no longer wakes the processor 50 times a second.
- **Typing in the search box (#51, @MDrueke):** letters appear faster in a large library, and the list stays where you scrolled to until the results are there.
- **Less battery use after saving from a website (#58, @MDrueke):** once Zinc had read a web page, it woke the processor 200 times a second until you quit. It now stops when the page is done.
- **The zinc command is now optional:** Zinc no longer adds it to your terminal by itself. Turn it on or off in **Settings > Integrations > AI Tools**, or on the first-run screen. If you already have it, it stays.
- **Less battery use for plugins (#59, @MDrueke):** Zinc no longer looks for plugin work a few times a second, or 40 times while a plugin waits for a timer. Plugins now wake it when there is something to do.
- **Less battery use while idle on Linux (#60, @MDrueke):** idle background helper threads now exit instead of waking the processor four times a second.

### Fixed
- **Deleting an attachment (#74, @alberti42):** with an attachment or a note selected below an item, `Delete` moved the whole item to the Trash, or took it out of the collection. It now moves only the attachment or the note to the Trash.
- **Single attachments in the Trash (#74, @alberti42):** the Trash now shows attachments and notes that were removed from an item, so you can restore them. Before, they did not appear there, but **Empty Trash** still deleted them for good.
- **Deleting with collapsed groups (#74, @alberti42):** `Delete` leaves selected items alone while their group is collapsed.
- **Crash with some PDFs (#71, @alberti42):** Zinc quit when a PDF in the reader had a line such as "Figure 3" at the very top or bottom of a page.
- **Folders on Mac and Linux:** plugins on a Mac are now in `~/Library/Application Support/zotero-next/plugins`, where Mac apps keep their files. Zinc moves the ones you have. Prepared plugin code and small pictures are now in your own cache folder on both systems.
- **Dark mode at the start:** with the **System** theme on a dark computer, Zinc no longer shows a light window for a moment when it opens.
- **Slow starts on a busy Windows PC:** Zinc could take many seconds to open its window while other programs kept the processor busy. It now gets a slightly higher priority until its window is on the screen.
- **Opening Zinc maximized on Windows:** a white strip no longer shows at the right and bottom edges for a moment.
- **PDF text selection for plugins (#56, @letrangerj):** plugins with the reader permission can read the text selected in a PDF and its highlight position, for tools such as translation or dictionaries.
- **Sync settings are followed (#53, @alberti42):** syncing with zotero.org ignored **Attachment files** and **Send changes to zotero.org** in Settings > Sync, and sent changes and files whenever the API key allowed it. It now does what the settings say. **Download only** is the default for attachment files, so choose **Download and upload** if you want Zinc to keep uploading files.
- **Large attachment files sync (#53, @alberti42):** syncing with zotero.org could not download files over 64 MB, and gave up on a file after 30 seconds. The largest size is now 1 GB, and Zinc says so when a file is larger.
- **Downloads continue after a broken connection (#53, #55, @alberti42):** when an attachment file stopped arriving halfway while syncing, Zinc could wait 30 minutes before it went on. It now tries the file again on a new connection after 30 seconds without data.
- **Connecting to zotero.org after importing from Zotero (#53, @alberti42):** the first sync sent most imported items back to zotero.org and reported conflicts for items that were the same. Importing now queues only what Zotero had not sent yet. If you connect another account than the one Zotero uses, everything is queued.
- **Syncs that are interrupted:** when the disk filled up, the connection broke or Zinc closed at the wrong moment during a sync, later edits could stay unsent, a deleted paper could come back, or a change made on another computer could be overwritten.
- **Damaged PDFs do not replace good ones:** when a PDF on zotero.org or your WebDAV server was cut off or damaged, syncing put it in place of the good one here. Zinc now keeps yours and tells you.
- **Newer Zotero versions:** if a later Zotero changes the format of its library in a way that Zinc does not know, Zinc no longer writes into it, and says so.
- **Plugins and the clipboard:** a plugin that may read what you copied now has to ask you first, once each time you start Zinc, and can only read it while a Zinc window is in front. It could read it at any time before.
- **Filing papers in Zotero while Zinc has unsent changes:** if you put a paper in a collection or in the trash in Zotero, and Zinc still had an unsent edit of that paper, the next sync silently undid the move. Both changes are now kept.
- **Items appear before their files (#54, @alberti42):** the first sync with zotero.org showed your items only after all attachment files had been downloaded, which can take hours. They now appear as soon as they are saved.
- **Syncing when the file server disappears (#55, @alberti42):** Zinc tried every remaining attachment file in turn and waited for each one. It now stops after three failed connections in a row, and the next sync continues with the missing files.

### Contributors
- **Andrea Alberti (@alberti42):** automatic zotero.org sync (#63), WebDAV attachment storage (#55), sync progress (#54), zotero.org sync settings, large files, and import queue fixes (#53), fixing debug PDF indexing crashes (#61), a reader crash (#71), and deleting single attachments and notes (#74).
- **Moritz Drüke (@MDrueke):** faster search typing (#51) and idle CPU reductions for Word (#57), web translators (#58), plugins (#59), and Linux background threads (#60).
- **Long Sebastian W (@letrangerj):** PDF text selection API for plugins (#56).

## [0.9.3] - 2026-12-26

### Added
- **Zinc on the command line:** type `zinc` in a terminal or a script to search and edit your library, also while Zinc is closed. Installing or updating Zinc adds the command. It has the same tools that AI assistants get, including those of your plugins.
- **Adding papers through AI assistants:** an assistant can add up to 100 papers at once, from DOIs, ISBNs, PubMed and arXiv numbers, or links to article pages. Papers you already have are not added again, and Zinc can attach the free PDFs it finds.

### Changed
- **Searching a large library (#49, @MDrueke):** Zinc now finds and sorts all matches once instead of again for every 1,000 items, so a search with many matches is complete sooner and takes less work.
- **Upgrading a library on a full disk:** before an upgrade, Zinc checks that there is room for the backup and the upgrade; if not, it changes nothing and says how much space it needs.

### Fixed
- **Opening Zinc:** the window opens about a second sooner if you have downloaded the AI search model. Zinc waited for the graphics card first, and stopped answering for a few seconds when the download finished.
- **Opening Zinc after a large import or sync (#50, @MDrueke):** the window could take seconds to appear, or freeze while it was open, because Zinc first created the citation keys of all new and changed papers. It now opens at once and creates them in the background. A thin strip under the top bar and the status bar show how far it is.
- **Grouping by date added or modified:** the list no longer shows the same month many times while your library loads, in search results of several collections, or after you delete a paper.
- **Selecting a large library:** Zinc stops answering for a shorter time when you select thousands of papers. The item pane lists the first 100 of them.
- **Changing many papers at once:** starring, tagging, adding to a collection and editing a field are much faster for a large selection. Each change is saved for all the papers or, if something goes wrong, for none, and Zinc tells you. **Unstar All** can now be undone.
- **Copy Citations and Copy Bibliography:** Zinc keeps answering while it prepares a large selection.
- **Relate Selected:** relating thousands of papers could stop Zinc for good. It now works for up to 100 papers at a time and says so. Undo removes only the links that the action added.
- **Small changes in a large library:** starring, tagging or filing a paper no longer rebuilds its search entry.
- **AI search and long PDFs:** preparing long PDFs for AI search now stays on the graphics card. Before, it failed there, and AI search used the slower processor until you restarted Zinc.
- **Upgrade backups:** starting an unfinished library upgrade again no longer removes the backups from earlier upgrades.

### Contributors
- **Moritz Drüke (@MDrueke):** single-pass large-library search (#49) and background citation-key generation with progress (#50).

## [0.9.2] - 2026-12-25

### Added
- **All annotation colors at once (#41, @MDrueke):** right-click the color button in the PDF toolbar to choose one from a list.
- **Recognise text in scanned PDFs:** a bar in the reader offers to read pages that are pictures, so that you can select, search, highlight and listen to them. On Linux it first downloads the free recognition models (about 31 MB). Downloaded recognition models now use the graphics card when available and fall back to the processor automatically.
- **Graphics & Acceleration settings:** choose whether PDF rendering, local AI search, and scanned PDF text recognition use the graphics card or **CPU only** in **Settings > General > Graphics & Acceleration**.

### Changed
- **Adding a citation in Word is much faster:** in a 200-citation document, adding a citation that does not renumber the others (such as APA, or Vancouver near the end) now finishes in about a second after you pick it instead of 4 to 10 seconds, or about 2 to 3 seconds instead of 12 to 25 with Track Changes on and 50 tracked edits. Adding one at the very start of a 200-citation numbered document, where all 200 numbers change, now takes about 5 to 6 seconds instead of 9 to 11.
- **Local AI search on Windows, macOS, and Linux:** Zinc now runs the local AI search model directly on your graphics card (and falls back to your processor automatically) without bundling separate AI runtime libraries, reducing the app size. If you already downloaded the AI search model in an earlier version, your existing AI search index is kept; Zinc lets you know on your first AI search and asks for one updated model download (about 202 MB), then deletes the old model files automatically.
- **Pointer glow:** the soft glow that follows the pointer over items and sidebar rows is now off, because it redrew the window for every movement of the mouse. Turn it on in **Settings > Appearance > Pointer glow**.
- **Less work while you move the mouse, scroll and click (#44, @MDrueke):** the sidebar, the item list and the item pane are now drawn again only when they change, not whenever anything in the window does.
- **Drawing on a PDF:** the pointer is now an arrow for ink and the eraser, and a cross for areas. You can now start a stroke on a link or a citation.
- **Touchpad scrolling on Linux with Wayland (#42, @MDrueke):** pages and lists move three times as far, as in Firefox, and glide further after a flick. You can change the speed in **Settings > Appearance > Touchpad scrolling speed**.
- **Faster selecting (#43, @MDrueke):** items, and most entries in the sidebars and in Settings react when you press the mouse button, not when you release it. Buttons, menus, tabs and collections still wait for the release.
- **Selecting items with a PDF (#46, @MDrueke):** Zinc draws the pages in the **Attachments** section only when you scroll to them, so going through a list of papers takes less work.
- **Holding an arrow key in the item list (#48, @MDrueke):** the selection moves more smoothly. The item pane shows the new item as soon as you stop.

### Fixed
- **Citations in All Caps text in Word:** adding, editing or refreshing citations inside All Caps text or an All Caps heading style no longer breaks their hidden citation data, while keeping their All Caps look.
- **Word proofing and layout settings:** Zinc no longer switches off Word's spelling, grammar and background page layout settings while it updates many citations; if Word was closed during an update, they could stay off; you can switch spelling check back on under File > Options > Proofing.
- **Hand-edited citations in LibreOffice, WordCraft and Google Docs:** adding a citation or a reference list no longer overwrites a citation you edited by hand without asking.
- **Hand-edited reference lists in Word:** if you edit or delete an entry in the reference list by hand — or a reviewer adds a tracked insertion inside it — Zinc now asks once whether to keep your changes instead of replacing them without warning.
- **Tracked citations and undo in Word:** renumbering a citation that someone else inserted with Track Changes on now keeps their tracked insertion, author and date instead of turning it into ordinary text, and pressing Undo once after inserting a citation in the main text now also restores renumbered citations in footnotes and endnotes.
- **Deleted citations with Track Changes in Word:** a citation deleted with Track Changes on could be counted again and put back into the reference list when you later added or updated a citation in the same document. Deleted citations now stay excluded.
- **Saving from PubMed:** the browser button now saves the whole abstract, the page numbers and the authors' full names. Before, the abstract was cut short and names could be the wrong way round.
- **Keyboard focus:** a button without a background, such as the tools button beside the search box, turned solid blue when you reached it with `Tab`, and the search box could do so after `Backspace`. Buttons now get an outline.
- **Saving from the browser:** Zinc no longer also says "Library updated externally" when the browser adds the PDF or a snapshot to a paper it has just saved.
- **Starting on older processors:** Zinc now starts on 64-bit Intel and AMD processors without AVX2, on Windows and Linux. AI search works there too, more slowly.
- **Installing on slow Windows computers:** the Word add-in and browser connector are now set up in the background when Zinc first opens. Before, this could take longer than the installer waits, and it then said "Install Partially Succeeded".
- **PDF pages on some laptops with Intel graphics (#45, @MDrueke):** with **Hardware-accelerated PDF rendering** on, a page could take half a second or more to appear. It now takes about a tenth of that.
- **Citing in Google Docs (#36, @MDrueke):** new citations now show their text. Before, they stayed `{Updating}`.
- **Keyboards without a layout on Linux with Wayland (#38, @MDrueke):** Zinc no longer crashes when such a keyboard connects.
- **Choosing a reference for Google Docs (#37, @MDrueke):** you can now take up to 15 minutes to choose a reference. Before, the citation failed when Zinc's window stayed open for more than 25 seconds, and `{Updating}` stayed in the document.
- **Page appearance (#40, @MDrueke):** a change in **Settings** now also applies to PDFs that are open or that you opened before. A PDF keeps its own look only if you choose one with its toolbar button. If you did that in an earlier version, choose it again.
- **Saving to a large library:** each paper you added froze the window, for about a second in a library of 12,000 papers, and saving many at once could fail with "The Zinc library is busy". Both are fixed, and imports finish much sooner.
- **Your place in a PDF:** closing a PDF before it had loaded, or while it asked for its password, no longer sends you back to the first page.
- **Areas in a PDF (#41, @MDrueke):** click an area to select it and write a comment, also while the area tool is on.
- **Comments in a PDF:** a comment you are typing on an annotation is saved when you click elsewhere or close the PDF. Press `Esc` to discard it.
- **Reading view:** the first line of a paragraph was sometimes shown as a heading. This happened on a page where the references are in smaller type than the text above them. It is now one paragraph.
- **Reading view:** references could be split in two or run together, and could get the wrong number, for example when a line began with a year. Each reference now keeps its own number and all of its lines, also across columns and pages. German and French reference list headings are now recognised too.
- **Citation card:** the **Add to library** button showed two plus signs (`+ + Add to library`). It now shows one.
- **Citations in notes:** when Zinc was stopped in the middle of updating a note, it could say at the next start that another program had changed the note. No text was lost. This no longer happens.
- **Browser extension:** saving to the browser library, or opening it, no longer fails with "Could not establish connection" when two requests arrive at the same moment, for example the options page and a save. Before, the second one could reach the library before it was ready.
- **Selecting text in a PDF (#39, @MDrueke):** all words between the start and the end are selected, also over two lines or into the next column.

### Contributors
- **Moritz Drüke (@MDrueke):** Google Docs citation fixes (#36, #37), Wayland keyboard and touchpad scrolling (#38, #42), PDF text selection, page appearance, annotation areas/colors, and Intel GPU rendering (#39, #40, #41, #45), and library responsiveness improvements (#43, #44, #46, #48).

## [0.9.1] - 2026-12-24

### Changed
- **Citing in Word is faster:** when you add, split or delete a citation or add a bibliography, Zinc reads the document's citations once instead of twice. In a test document with 200 APA citations, adding one took 3.4 seconds instead of 6.2, adding the bibliography 3.7 instead of 6.6, splitting a citation 3.6 instead of 5.6, and deleting one 3.6 instead of 5.7.
- **Renumbering in Word is about twice as fast:** in a numbered style such as Vancouver, adding or deleting a citation near the start changes every number after it. Rewriting 181 citations now takes 2.7 seconds instead of 6.4. Changing the citation style is faster too.

### Fixed
- **Installing on Windows:** Zinc now comes with the Microsoft Visual C++ files it needs to start. Before, on a PC without them, Zinc did not open and its installer said "Install Partially Succeeded".

## [0.9.0] - 2026-12-23

### Added
- **Homebrew:** on Apple Silicon Macs, install Zinc with `brew install --cask aborakati/tap/zinc`.
- **Cite while Zinc is closed:** Word, LibreOffice, WordCraft and your browser can start Zinc's citation engine when they need it, and it stops after 15 minutes without use. This is on unless Zotero is on your computer; change it in **Settings > Integrations**.
- **Citations in Obsidian and other Markdown notes:** add a folder in **Tools > Scan Document Citations** and Zinc keeps pasted citations and the `{{BIBLIOGRAPHY}}` list in your notes up to date, with no plugin and with the Zinc window closed.
- **The right citation format for each app:** the Citation Manager starts with Pandoc in Obsidian and other Markdown editors, LaTeX in LaTeX editors, and rich text in word processors, mail and browsers, and it remembers a different choice for each app. On Linux with Wayland it starts with the format you used last.
- **A citation shortcut that works with Zinc closed:** on Linux, **Settings > Cite** shows the command to bind to a key in your desktop's own settings.

### Security
- **Zinc's local server:** it refuses requests whose length is unclear and headers that contain line breaks (CVE-2026-66752 and CVE-2026-66753 in the `tiny_http` library).

### Changed
- **Citing in Word with Zinc closed:** the Word add-in starts only Zinc's citation engine, in the background, instead of opening the whole app.
- **Citation Manager sidebar:** it now closes to its tab at the screen edge when you click somewhere else. Press **Pin** to keep it open.
- **Watched documents** can also be refreshed while the Zinc window is closed. For documents you already watch, turn it on one by one with **Also While Closed** in **Tools > Scan Document Citations**. A Markdown file watched **In-Place** now keeps its `[@key]` citations as you typed them.

### Fixed
- **Citations closer to Zotero's:** page ranges typed inside another locator (`ch. 2, p. 10-12`), full stops in author names, the order of grouped citations and web links now come out as Zotero writes them.
- **Citation styles that could stop formatting:** a style that repeats itself without end is refused, and deeply nested formatting in a title no longer causes a failure.
- **Citing with Zinc closed:** the Citation Manager finds every item in your library instead of the first 60, and **Insert** pastes into your document. While it is open, Word and the browser can still reach Zinc's background service.
- **Copied citations on Linux:** they stay on the clipboard after Zinc closes, and formatted and plain text are copied together without installing `wl-clipboard`.
- **Copy Citation and Copy Bibliography:** they copy formatted text together with plain text, so italics survive in Word and other word processors, and Zinc can refresh a copied citation later.
- **Refresh Clipboard:** links and italics are kept, and citations with generated citation keys are found.
- **Shortcut status on COSMIC:** Settings now says that the desktop does not allow the global citation shortcut.
- **Citation Manager on Sway:** the window grows when you choose an item, so its buttons are visible.
- **Citation Manager shortcuts:** on Windows and Linux the format buttons now show `Alt+1` to `Alt+6` instead of the Mac symbol for that key.
- **Add/Edit Citation in Word:** the button on the **Zinc** tab now has an icon. Before, the space above its name was empty.
- **Open in Zinc from Word:** it now opens Zinc when only its background service is running. Before, nothing happened.
- **Browser Connector setup:** if Zinc cannot write to one browser's folder, it still sets up the others and tells you which browser failed. Before, a blocked Chrome folder on a Mac also stopped setup for Edge and Firefox.
- **Citing with the Zinc window closed:** when only Zinc's background service runs, Add Citation and Document Preferences in WordCraft, LibreOffice and connector-based documents now open Zinc's small citation window. Before, the document only said "Open Zinc and try again".
- **Allowing access with the Zinc window closed:** when a program asks for access to your library and only Zinc's background service runs, Zinc opens a small window that asks you. Before, the request was refused. Pressing **Enter** no longer allows access, so typing at the wrong moment cannot say yes.
- **Updates on Windows:** citing in Word while Zinc updates itself no longer makes the update fail. Word waits until the update is done.
- **Pasted citations in .docx and .odt files:** scanning a document now also updates rich citations that were pasted into it, in the text and in footnotes and endnotes. Only the citation's text changes.
- **WordCraft:** the status bar no longer shows an error after a citation command that worked.
- **LibreOffice:** switching a document between in-text and footnote styles sends the plugin the commands it knows, so the citations move.
- **Markdown exports:** journal names in italics and the numbers of numbered reference lists are now written correctly.
- **Plugins:** the time you take to answer a plugin's dialog never counts towards its time limit. On a busy computer, the plugin could be stopped right after you answered.
- **Zinc's local server:** a program that sends many requests at once, or does not read a large answer, can no longer stop Zinc from answering other programs.

## [0.8.1] - 2026-12-22

**Before you upgrade:** a library opened by this version can no longer be opened by older Zinc versions. Zinc makes a crash-safe backup of the library first.

### Security
- **Your files stay private from web pages:** web pages and other programs can no longer read files on your computer through Zinc's local services.
- **Local access token and program confirmation:** local API writes, MCP, and browser library export require a per-user access token handed automatically to the Word add-in, LibreOffice, and browser native host, and opening an external program asks for confirmation inside Zinc. Older 0.8.0 integrations either keep working on compatible routes or show a clear message naming which integration to update in **Settings > Integrations**.
- **EPUB books:** scripts inside a book can no longer reach your library.
- **Signed updates:** installed copies now accept only releases that are signed with the Zinc release key.
- **AI assistants:** the citation scan tool can no longer create or overwrite files where it should not.
- **Plugins:** a plugin allowed to reach one website can no longer reach services on your computer, and each plugin action now needs its own permission. A plugin can no longer permanently delete items just because it may edit your library.

### Fixed
- **No start-up freeze when updating a library:** opening a library that needs a first-write backup or database upgrade now shows an **Updating your Zinc library** progress window immediately while the backup and search-index update run off the UI thread. Backups write to a `.partial` file until verified, and schema upgrades run in a single transaction so closing Zinc mid-upgrade leaves your library untouched.
- **Renaming no longer loses files:** changing only the capitalization of a file name keeps the file, and renaming leaves files in Zotero's own storage folder unchanged.
- **PDF annotations are saved where you made them:** one unusual annotation no longer blocks saving, highlights in a second paper are saved, editing one annotation leaves your others unchanged, and rotated or cropped pages keep correct positions. A damaged PDF is reported instead of being replaced by sample content. Saving into the PDF writes only annotations you added or changed.
- **Notes keep their content:** editing the source or plain text of a note keeps its images, citations and lists, and one edit conflict no longer creates a new copy of the note on every save.
- **Unfinished typing is kept:** a field you are still editing is saved when you close or quit Zinc.
- **Undo collection deletion:** deleting a collection can now be undone with `Ctrl+Z` (`Cmd+Z` on Mac), restoring the collection and its item memberships.
- **First start:** pressing Escape no longer leaves you in a temporary library that is lost on quit.
- **One Zinc at a time:** starting Zinc again brings the open window to the front.
- **Two-way `.bib` sync is safer:** turning it on keeps what your file says, only what you change is copied, an empty or unfinished file pauses syncing, many entries disappearing at once are kept, and fields you clear in Zinc stay cleared.
- **Large libraries:** exporting more than 5,000 items exports all of them, and deleting a collection with its items handles more than 1,000 items.
- **Sync:** the location of linked files is sent to zotero.org, so syncing no longer points Zinc back to an old location.
- **Word and LibreOffice:** switching documents while the sidebar is working no longer writes into the other document, changing to an in-text style keeps footnotes that hold your own text, and Refresh in LibreOffice no longer moves or deletes citations.
- **Browser extension library tab:** the tab is now read-only, because changes made there were not saved.
- **Web app:** a second tab opens read-only so it cannot overwrite the first, a failed save is reported and tried again, and a reset link asks before deleting your library.
- **Unpacked browser extension:** Chrome and Edge now give it the ID the desktop app accepts, so it works while Zinc is closed.
- **Importing from Zotero:** existing annotations and the text of standalone PDFs can be searched.
- **BibTeX import:** LaTeX commands no longer appear in titles and abstracts.
- **Citation keys:** the browser connector and AI assistants use the same keys as the app.
- **Shortcuts:** `Ctrl+Shift+C` copies the bibliography and `Ctrl+Shift+A` copies the citation, as in Zotero.
- **Views and dragging:** a reload no longer shows the previous view's items, and Shift-dragging items out of Zinc on Windows no longer crashes.
- **Buttons that did nothing:** the attachment buttons and the sync conflict choice now do what they say.
- **Plugins:** plugins can save to the library, run off the UI thread with time limits so slow calls cannot freeze Zinc, and render list views, tables, canvases, and menu updates in their dialogs.
- **Keyboard and screen-reader access:** shared buttons, switches, dialogs, and menus are keyboard-focusable with visible focus rings, dialogs trap focus with `Tab`/`Enter`/`Escape`, `Menu` / `Shift+F10` opens item and sidebar menus, child rows can be selected with the keyboard, and controls expose accessibility roles and labels.
- **Corner style everywhere:** changing Corner style (**Rounded**, **Subtle**, or **Sharp**) applies consistently across panels, sidebars, toolbars, dialogs, cards, and overlays.
- **Search:** text in Chinese, Japanese and Korean is found correctly.

### Changed
- **Updates** download the whole new package each time.
- **Editing the layout** is `Ctrl+Shift+M` (`Cmd+Shift+M` on Mac). **Import from Clipboard** has a default key on Mac only.
- **Status bar:** it now says **Browser & Word ready** or **Browser & Word unavailable**.
- **Hand-edited citations in Word:** in the question Refresh asks, **OK** replaces your edits and **Cancel** or `Esc` keeps them.
- **Zotero backups:** besides the last two, Zinc keeps the first backup of each of the last five days of writing.
- **Appearance:** larger text sizes (16, 18 and 20 px), accent colours that would be hard to read are adjusted, and Zinc follows your system's setting to reduce motion.

### Added
- **Damaged citations in Word:** Refresh lists them and can show you the first one.
- **Move your browser library into Zinc:** a button on the browser extension's settings page copies the library kept in the browser into the app.

## [0.8.0] - 2026-12-21

### Added
- **Semantic & Hybrid Search (Zotero `#6012` Compatible):** search your library by meaning—even with zero overlapping keywords—using the new **Semantic & Hybrid** search mode in both the Library and New Tab views, plus a **Similar** tab in the Item Pane. Enabled by default with an on/off toggle and optional PDF chunk indexing at the top of **Settings > General**. Compatible with Zotero's `bekko-embedding-v1-a8m` 256-dim vector format (importing existing Zotero `embeddings.sqlite` vectors without re-indexing), running model downloads, indexing, and optional local ONNX neural inference asynchronously in the background with GPU/NPU acceleration where available (DirectML on Windows, CoreML on macOS Apple Silicon, WebGPU/Vulkan on Linux, with automatic CPU fallback) and sub-millisecond vector similarity search (`0.11 ms` for 10k vectors, `0.30 ms` for 100k vectors).
- **2-Pane Split Tab View & Movable Library Tab:** view any two tabs side-by-side vertically or horizontally by dragging a tab onto the pane edges or using the tab context menu, with a resizable divider, swap/flip/close pane controls, and full drag-to-reorder support for the Library tab itself.
- **Multi-Window, Tab Pinning & Searchable Tabs Switcher:** open independent secondary windows (**File > New Window** / `Ctrl+N`), open multiple Library tabs, pin tabs to protect them from closing, reopen recently closed tabs (`Ctrl+Shift+T`), and jump across open or recently closed tabs with the searchable Tabs Switcher (`Ctrl+;`).
- **Global Undo & Redo (`Ctrl+Z` / `Ctrl+Y`):** undo and redo metadata edits, collection and tag changes, related-item links, trash actions, and PDF reader annotations from the **Edit** menu or keyboard.
- **Redesigned Advanced Search & Structured Quick Search:** build nested `ALL`/`ANY` condition groups, choose result levels (Top-Level Items, Attachments, Annotations, or Notes), filter with `is empty` / `is not empty`, and type structured quick-search shorthands (`by:`, `after:`, `before:`, `tag:`, boolean operators) with live syntax highlighting and accent-/typographic-insensitive matching.
- **Exact PDF & Page Jump from Full-Text Search:** opening a full-text search hit now jumps straight to the exact matching attached PDF and page.
- **Metadata Auto-Suggest & Batch Editing:** get inline frequency-ranked autocomplete suggestions for authors, journals, publishers, and places when editing fields in the Item Pane, and batch-edit shared metadata fields (`Set`, `Append`, `Clear`) across multiple selected items at once.
- **Cite Quote from PDF, Cited By & Related Records:** highlight any passage in the PDF reader to copy or insert a formatted quotation paired with its citation, explore **Cited By** and **Related** papers directly in the Item Pane (with citation counts, **In Library** badges, and one-click **+ Add**), open **View on PubMed** / **View on PMC** links directly from PMID/PMCID fields, and relate/unrelate multiple items or pick from **Recently Used** collections in the context menu.
- **Upgraded Citation Dialog & Sync/Plugin Controls:** added a live formatted citation preview, open-PDF page locator auto-suggestion, an **Annotations** picker tab with one-click conversion to citations, a Library collection browser sorted by cited count, Zotero storage quota alerts, group library owner info, dynamic plugin blocklist warnings, and Local API v3 write + synced `/settings` support.

### Changed
- **Simplified Card-View New Tab Page & Faster Sidebar Reflow:** redesigned the New Tab page as a smooth virtualized Card view with full library search options, scope filters (`All`, `PDFs & Docs`, `Notes`), Active Advanced Search/tag chips, and grouping/sorting; eliminated wasted sidebar and Item Pane repaints so opening and closing sidebars reflows noticeably faster across both Card and Table views.

### Fixed
- **Security Hardening (Zotero 10.0.10–10.0.11 Parity):** blocked path traversal on `storage:` attachments, replaced Windows `cmd /C start` and interpolated PowerShell trash calls with direct Win32 `ShellExecuteW` and safe argument passing, tightened note HTML sanitization (`href` / `img src`) to strict URL allowlists, enforced strict `#RRGGBB` validation for tag and annotation colors, and added a confirmation dialog before opening external files from shared Group libraries.
- **What's New Version Selection & Badge Contrast:** automatically selects the installed release in **What's New**, increases visible version pills to 6, links to GitHub Release notes for unbundled versions, and improves contrast on the **Added** badge.

## [0.7.0] - 2026-12-21

### Added
- **New Tab Page (`+` / `Ctrl+T`) & Drag-to-Reorder Tabs:** added a `+` button in the top tab bar (and `Ctrl+T` shortcut) that opens a clean New Tab launcher with quick actions for opening a PDF in the reader, creating or opening a full-screen note, or jumping straight back into recent papers and notes. All closable tabs (PDFs, notes, web views, settings, and new tabs) can now be reordered by dragging while keeping the Library tab pinned first.
- **Full-Screen Note Editor & Reader Tab:** open any child or standalone note in its own full-screen tab (from the New Tab page or the Item Pane) with Edit, Read, and Source modes, rich formatting controls, word count, and automatic saving.
- **Floating Dropdowns & Cascading Context Submenus:** toolbar and inline dropdowns now float cleanly above surrounding panels without clipping, and nested context-menu submenus (such as **Add to collection** and **Locate**) open as cascading popout submenus.

### Changed
- **Standalone Static Hermes `citeproc-js` Sidecar (No Embedded V8 or Brimstone):** replaced the embedded V8 (40.7 MB) and Brimstone (8.2 MB) JavaScript engines with a lightweight, ahead-of-time compiled Lean Static Hermes sidecar (`zinc-citeproc-worker`, `2.73 MB` Windows zip / `2.80 MB` Linux `.tar.gz`, SHA-256 verified on-demand download in **Settings > Cite > Formatting mode** with zero restart, `0 MB` embedded in Zinc), cutting 4,527 net lines while running optional `citeproc-js` **4.4–9.6× faster** than Brimstone at **3.9× lower peak RAM** (`913 ms` vs `6,898 ms` first APA; `24.9 ms` vs `110.4 ms` warm 3-item APA; `477 ms` vs `4,569 ms` 50-item bibliography; `1.99 ms` incremental cluster update; `265 MiB` vs `1,040 MB` peak RSS; within `1.24–1.30×` of V8) with full ICU4X 2.2.0 collation parity, timeout recovery, and automatic fallback to built-in `citeproc-rs`.
- **Faster Filtered Library Searches & Web Translators:** enabled the SQLite sort index on filtered item queries outside Trash (~2.2× faster `All Fields` searches on large libraries) and upgraded the sandboxed WebAssembly translator runtime to Lumen `v0.1.8` with static snapshot loading (~1.5× faster BibTeX/RIS translator runs).
- **Platform & Runtime Upgrades:** upgraded GPUI to `1.32.0`, Vello to `0.12.1`, Wasmtime to `51`, SQLite (`rusqlite`) to `0.44`, `html5ever` to `0.40`, and Bun tooling to `1.5.0`, and added formal Verus verification for the live document citation session state machine.

### Fixed
- **Reliable Tab Hover Highlights on Windows:** fixed tab hover states dropping when moving the pointer from the themed window title bar onto tab buttons on Windows (`WM_NCMOUSELEAVE` / `WM_MOUSELEAVE` handling and stable tab state IDs).
- **Linux PDF Reader Teardown Crash:** resolved a segmentation fault during PDF reader tab teardown on Linux.

## [0.6.5] - 2026-12-19

### Added
- **Hardware-Accelerated PDF Rendering, Photo-Preserving Dark Mode & High-Zoom Tiling:** PDFs now render with GPU acceleration by default (with automatic CPU fallback and a **Hardware-accelerated PDF rendering** toggle under `Settings > Reader > PDF viewer`), preserve natural colors in embedded photographs and figures in Dark Mode, and tile crisp pages seamlessly at high zoom levels.
- **Scanned-PDF OCR, Standard PDF Annotation Streams & Page Operations:** added scanned-page OCR with searchable PDF text layers, standard embedded PDF appearance streams and smooth ink curves for saved annotations (including encrypted PDFs and signature-preserving saves), page split, merge, extract, rotate, delete, and crop operations, ligature- and hyphen-aware search across line breaks, and four new MCP PDF inspection, rendering, annotation, and editing tools.
- **Actionable Update Notifications:** update notifications in both popup toasts and the notification tray now include **Download**, **Restart to Update**, **Release notes**, live download progress bars, and **Ignore for now** buttons.

### Changed
- **Faster App Startup, Instant PDF Opening & Smaller Executable:** cut executable size by over 44 MB and reduced cold launch time by eliminating unused startup network waits, skipping Windows system font rescans, deferring collection item-count queries, custom citation style folder scans, and connector manifest checks off first paint, coalescing background library loading batches, rendering the first visible PDF page immediately before background document analysis, and keeping visible pages warm across open PDF tabs for instant tab switching.

### Fixed
- **Seamless Desktop Auto-Updates While Microsoft Word Is Open:** staged the Windows Word add-in outside the versioned application folder so open Word documents no longer lock application files during auto-updates, added pre-restart lock detection that keeps downloaded updates ready to retry without re-downloading, and added cross-platform end-to-end auto-update verification across Windows, macOS, and Linux.
- **Single Connected Indicator in the Status Bar:** removed the duplicate steady-state sync indicator next to **Connected** in the bottom status bar so sync status only appears during active syncing or sync errors.

## [0.6.0] - 2026-12-19

### Added
- **Themed Window Title Bar Across Windows, macOS & Linux:** Zinc's top bar now extends seamlessly into the window frame in every Light and Dark palette — with flush right-hand Minimize, Maximize/Restore, and crimson-hover Close buttons on Windows (preserving Windows 11 Snap Layouts on hover, Aero Snap dragging, rounded corners, and drop shadows), integrated traffic-light buttons on macOS (centered automatically whether the in-window menu bar is hidden or shown, preserving Split View / Window Tiling menus, smooth tab dragging, and the system double-click title bar action), and themed window controls with resize edges on Linux Wayland and X11. When the in-window menu bar is enabled, window controls and drag areas pin cleanly to the top row.
- **Themed Window Title Bar Setting:** added a **Themed window title bar** toggle under `Settings > General > Window` so you can switch back to the operating system's standard title bar (applied immediately on Linux with clear desktop feedback when a compositor requires app-drawn controls, and on restart on Windows and macOS).

## [0.5.5] - 2026-12-18

### Added
- **Resizable Item Pane Header with Live Previews, Scrollbars & Labeled Tabs:** added an inline scrollable PDF and image preview stage (with `< 1 / N >` page navigation, expand/collapse toggle, and right-edge scrollbar), saved web snapshot and website-favicon DOI/URL preview cards, a hover-glow vertical resize splitter between the top header and section tabs, automatic expand/compact when clicking or editing either half, a **Default top pane view** (`Expanded` vs `Compact`) setting under `Settings > Layout`, responsive text labels next to all 7 section tab icons when wide, and draggable vertical scrollbars on both the top and bottom item panes.
- **Elastic Overscroll in the PDF Reader & Reading View:** scrolling past the top or bottom edge of a PDF or Reading View article now smoothly stretches and springs back (matching the library list's **Elastic scrolling** setting under `Settings > Appearance`).

### Changed
- **Instant Website Favicons When Scrolling the Library:** upgraded website favicons in Card view to use a pre-decoded raw-pixel disk cache, directional scroll prefetching ahead of the viewport, and visible-first slow-scroll GPU promotion so cached favicons appear immediately without pop-in while scrolling.
- **Subtle Press Feedback in Dark & Light Modes:** softened the active press shadow across section accordions, list group bands, sidebar headers, the search-mode dropdown, and menus to a subtle inset press without outer glow or 1 px vertical shift in both Dark and Light themes.
- **Forge `v0.2.3` Across All Release Platforms:** upgraded Linux, macOS Apple Silicon, and Windows release builds to Forge `v0.2.3`.

### Fixed
- **Uncropped DOI, URL & Snapshot Header Preview Cards:** fixed non-PDF items with long author lists or venue lines clipping the bottom of the website/DOI preview card above the action buttons in the Item Pane header.

## [0.5.4] - 2026-12-18

### Fixed
- **Contextual Find Jumping & Active Highlight in Reading View:** clicking a match in the contextual Find list (or stepping through results with Enter/Up/Down) in Reading View now scrolls directly to the exact paragraph and line of the match using word-level PDF-to-Reading-View provenance (accurate on two-column papers, repeated words on the same page, stitched paragraphs, headings, and tables), highlights the active hit in bright orange over yellow matches, and also scrolls Reading View on page jumps.

## [0.5.3] - 2026-12-17

### Added
- **Inline Advanced Search & Active Filter Bar:** moved Advanced Search directly into the search dropdown so multi-condition queries can be run without saving them first, and added live active filter pills under the search bar alongside tags.
- **Contextual Find Results Dropdown in the Reader (#31, #32, @ashutoshjangle):** searching in the PDF reader now opens a floating list of every match shown in its sentence with bold highlights, indexes pages past 120 in the background, and floats cleanly on narrow windows without shifting the page.
- **In-App PDF Metadata Retrieval (Desktop & Web):** added **Retrieve Metadata from PDF** for sparse or untitled items with attached PDFs in the item list context menu, Item Pane `…` menu, and Attachments toolbar, backed by CORS-safe OpenAlex, Open Library, and local PDF/XMP extraction in Zinc Web.

### Changed
- **Faster PDF Thumbnails & Rendering:** added the ZNT2 thumbnail cache, SIMD/SWAR kernels, memory-mapped caching, a two-lane thumbnail queue to reduce pop-in, and ItemPane GPU atlas cleanup.
- **Smooth Kinetic List Scrolling:** added momentum scrolling to virtualized item lists and sidebar panes in Zinc Web and phaseless touchpad streams, and fixed a Linux Wayland single-axis `AxisStop` edge case.

### Fixed
- **Reader Find `Esc` & Highlight Clearing (#31, #32, @ashutoshjangle):** pressing `Esc` now reliably closes Find from both the search box and the page, clears highlights in PDF View and Reading View, returns focus to the document, and keeps scroll events from leaking through the floating match list.
- **Direct Browser PDF Capture & Open in Web:** saving a PDF opened directly in the browser now attaches the PDF automatically, retrieves bibliographic metadata instead of creating an untitled webpage, supports extension `PATCH` requests cleanly (with Native Host fallback), and opens the exact PDF when clicking **Open in Web**.

### Contributors
- **Ashutosh Jangle (@ashutoshjangle):** contextual Find results dropdown, `Esc` closing, and highlight clearing in the reader (#32).

## [0.5.2] - 2026-12-15

### Added
- **Two-Way Reading View & Shared Read Aloud Layout:** Reading View now tracks exact source PDF coordinates for every reflowed word and paragraph — syncing scroll position bidirectionally when toggling between PDF and Reading View, mapping highlights and annotations directly by geometry (even for repeated phrases or rect-only highlights), and highlighting the active spoken word and sentence in Read Aloud.
- **Non-Blocking Loading Skeletons:** added clean theme-matched loading placeholders for Reading View reflow, PDF page opening, duplicate scans, search refreshes, Advanced Search previews, and the Document Scanner so heavy operations stay responsive instead of freezing the window.

### Changed
- **Scrolling & Responsiveness Overhaul:** eliminated random UI freezes and scroll locks across large libraries (10,000+ items), Card and Table views, and Reading View — moving background reloads, imports/exports, duplicate detection, multi-tag filtering, document scanning, logging, and PDF thumbnail decoding off the UI thread, fixing Windows Precision Touchpad gesture stalls, pooling GPU texture pages, caching DirectWrite font lookups, and fixing the bundled Literata variable font so it renders cleanly on Windows.

### Fixed
- **PDF Reading View Multi-Column & Sidebar Reflow (#30):** fixed two-column academic papers and asymmetric sidebar layouts (such as eLife) merging line-by-line across columns, prevented elevated superscript citation numbers from gluing onto preceding words or misclassifying body prose as headings, and filtered rotated vertical margin stamps out of the reading stream.
- **Web Snapshots & Distinct Web Attachment Icons:** fixed web snapshots failing with "Unable to display this page here" by resolving stored Zotero snapshot files and falling back cleanly to saved URLs, preserved imported Zotero storage paths across sync, fixed Browser Connector snapshot session saving, and gave web snapshots a distinct web icon instead of the PDF page icon.
- **Windows 11 Taskbar & Cross-Platform App Icons:** fixed Zinc showing a generic icon on the Windows 11 taskbar by shipping spec-compliant multi-size `.ico` resources, registering both large and small window icons before first show, mirroring the shortcut icon into `%LOCALAPPDATA%\Programs\Zinc\icon.ico` during install and update for Windows 11's sandboxed taskbar, and adding automated icon verification across Windows, macOS, and Linux.
- **Library & UI Polish:** sped up note deletion, fixed duplicate hover styling on table group headers, fixed item pane accordions, and resolved a concurrent SQLite startup statistics issue.

## [0.5.1] - 2026-12-14

### Added
- **Document-Format Plugin API in the Reader (#29, @ashutoshjangle):** installed `document-format` WebAssembly plugins (such as the community [DjVu Reader](https://github.com/ashutoshjangle/zinc-djvu-reader) plugin by @ashutoshjangle) can open additional file types directly in a reader tab like PDFs across Windows, macOS, and Linux — complete with zoom, rotation, page colours, thumbnails, find, outline, links, text selection, highlights, underlines, notes, Reading View, and Read Aloud. Hardened with a 1 GiB per-document Wasmtime memory cap, 512 MiB file size cap, immediate tab-close memory reclamation, and a 1024-byte `%PDF-` guard.
- **JS Plugin SDK Web Shims & Updated Agent Skills:** added zero-dependency `URL`, `URLSearchParams`, and `structuredClone` shims to `@zinc/plugin-sdk`, synced `zinc-plugin-create` and `zinc-plugin-port` skills with `plugin-extractor` and `plugin-format`, and fixed downloadable skill zip packaging on the website.

### Changed
- **Pure-Rust JavaScript Stack (Zero `rquickjs` & Zero `tikv-jemalloc-sys`):** replaced QuickJS C bindings across Zinc with a **Wasmtime 50 + Lumen `.wasm`** translator sandbox (per-run isolated stores, 64 MiB memory cap, deterministic 50 ms epoch interruption, and subprocess `.cwasm` AOT caching) plus a native pure-Rust **Brimstone** engine (with cross-platform `mmap`/`VirtualAlloc` heap allocation) for optional `citeproc-js` evaluation.
- **Forge `v0.2.1` Across All Release Platforms:** upgraded Linux, macOS Apple Silicon, and Windows MSVC CI/release builds to Forge `v0.2.1`.

### Fixed
- **Reader Toolbar Responsive Overflow:** replaced fixed 640 px / 980 px toolbar breakpoints with a budget-aware multi-tier layout (compact icon labels, second-row Find strip when space tightens, and a wrapping `...` overflow tray) so `Print` and annotation tools no longer overlap or clip at medium widths or with Find open.

### Contributors
- **Ashutosh Jangle (@ashutoshjangle):** document-format WebAssembly plugin API in the reader (#29).

## [0.5.0] - 2026-12-14

### Added
- **Zinc Citation Manager (Right-Edge Sidebar & Standalone Search Box):** always-on right-edge tab, native always-on-top pinning, smooth fixed-surface drag-resizing with a click-through gutter on Wayland, single-row Format & searchable Style dropdowns (2,800+ Zotero Style Repository styles with 1-click install), **Plain Text** default citation copy alongside **Rich Citation**, immediate auto-copy, direct cross-platform **Insert** (Wayland RemoteDesktop portal, Win32 `SendInput`, macOS `Cmd+V`), built-in Citation Manager Settings, `--serve` global hotkey, and standalone `--edge-sidebar` / `--cite-picker` modes.
- **Plugin-Free Live Citations & Surgical `.docx`/`.odt` Scanner:** `#zn-cite:v1:` rich-HTML clipboard refresh across Google Docs, Word for the Web, Word, LibreOffice, and email; surgical `.docx`/`.odt` scanning preserving Track Changes, comments, and layout; automatic Watch-on-Save; and MCP citation tools (`cite_cluster`, `refresh_rich_citations`, `scan_document_citations`, `download_csl_style`).
- **Reference-Type Style Preview:** preview Journal Article, Book, Book Chapter, Webpage, Conference Paper, Thesis, Selected item, or All types side-by-side in `Settings > Citations` and the Zotero Style Repository preview.
- **Direct `.bib` Editing & Two-Way Sync:** open `.bib` files directly (`File > Open .bib File…` or CLI) and enable two-way sync on Better BibTeX auto-exports with loss-minimizing round-trip preservation.
- **Cross-Platform Read Aloud (PDF & Reading View) (#24, @ashutoshjangle):** listen in both PDF View and Reading View with live sentence shading, word/line marking, auto-scroll, seamless view switching, math/chemistry pronunciation, and free built-in OS System voices on macOS, Windows, Linux, and Zinc Web alongside local Kokoro / OpenAI-compatible servers and cloud providers (OpenAI, Azure Speech, Speechify).
- **Customizable Themes & Rosé Pine:** Warm Paper, Cool Slate, Sepia, Rosé Pine, and True Black / OLED palettes, contrast and corner radius controls, title font and card/header styles, and custom theme JSON import/export.
- **What's New After Updates:** automatic release highlights modal after updating Zinc, plus anytime access via `Help > What's New…` and `Settings > About`.
- **Trackpad Pinch-to-Zoom & Reading View Figure/Table Zoom:** native trackpad pinch-to-zoom across the PDF reader, image viewer, and Reading View; figures and structured tables in Reading View now enlarge into a zoomable lightbox supporting zoom buttons, `Ctrl+`/`Ctrl-`/`Ctrl+0`, `Ctrl+wheel`, trackpad pinch, and 2D scrolling.

### Changed
- **Faster Scrolling & Bounded Caches:** improved Wayland/Linux mouse-wheel scroll distance and touchpad kinetic glide, cut Cards list offscreen overdraw and per-row theme cloning, coalesced PDF scroll cooldown timers, and added byte-weighted `quick_cache` with singleflight deduplication for PDF thumbnails, site favicons, and CSL repository previews.
- **Security Dependency Upgrades:** resolved all 9 reported Rust security advisories (`zip` 9.9, `velopack` 1.3, `wry` 0.58 / `glib` 0.22, and `citeproc-rs` `salsa` 0.16 / `html5ever` 0.27 / `xml5ever` 0.18).

### Fixed
- **Zooming in the PDF reader keeps your place (#27, #28, @ashutoshjangle):** zoom buttons, `Ctrl+` / `Ctrl=` / `Ctrl+Numpad+` / `Ctrl-`, Fit Width, and Fit Page keep the reading spot anchored instead of jumping, work immediately on opening or switching to a PDF tab, and `Ctrl`/`Cmd` + mouse wheel zooms around the pointer in the standard direction without scrolling the page.
- **Page thumbnails follow the pages (#27, #28, @ashutoshjangle):** as you scroll through a PDF, the thumbnail list keeps the current page's thumbnail in view and the toolbar page indicator no longer lags a page behind, while preserving manual thumbnail browsing.
- **Window buttons and resizing on GNOME Wayland (#25, #26, @ashutoshjangle):** when the desktop draws no title bar, Zinc draws minimize, maximize/restore, and close buttons in the top bar, supports drag/double-click/window-menu on empty top-bar space, and provides 5 px edge / 10 px corner resize strips (also on the floating citation window).
- **Restart to Update & Dock Reopen on macOS (#22, @ashutoshjangle):** `.pkg` updates prompt cleanly once for administrator permission, and closing the window on macOS restores from the Dock or hands off cleanly to the background daemon.
- **Better BibTeX Citation-Key Idempotence:** fixed `strip_citation_key_line` on repeated carriage returns (`\r\r\n`) caught by nightly fuzzing.

### Contributors
- **Ashutosh Jangle (@ashutoshjangle):** Read Aloud (#24), macOS Restart to Update and Dock reopen (#22), GNOME Wayland window controls and resizing (#26), and PDF zoom anchoring and thumbnail tracking (#28).

## [0.4.11] - 2026-12-11

### Changed
- **Faster Startup, Lower Memory, & Smoother Idle Power Usage:** cut idle VSync and timer wakeups, lazy-loaded bundled fonts and deferred CSL disk scans on startup, wired `rusty_alloc` 2.7.1, added SIMD recoloring/MLP kernels in the PDF reader and ONNX runtime, and enabled trigram prefiltering in advanced search evaluation.
- **Faster Citations & Word Document Edits:** parallelized cold citation formatting in `citeproc-rs` while skipping Rayon fan-out on warm single-citation Word edits (cutting 300-citation APA warm edits from ~23–32 ms to ~4.8 ms and Vancouver from ~10–11 ms to ~1.8 ms).
- **Leaner Top Chrome & Forge Linux/macOS Builds (#19):** removed redundant status badges from the top bar and switched Linux and macOS CI/release builds to Forge.

### Fixed
- **Settings > Plugins Layout & Zotero Translators Guide:** fixed text wrapping and overflow in the **WASM web extractors** and **Optional Zotero site translators** cards so long captions and empty-state banners no longer overlap buttons or clip past the card edge, and added a direct **Browse List** link (`github.com/zotero/translators`) with one-click and manual installation instructions.
- **Startup Peak Memory Spike (`VmHWM`):** stopped the short-lived `zn-bbt-backfill` startup worker from opening a second 256 MiB SQLite `mmap` and re-running schema migration checks, cutting startup peak `VmHWM` by ~93.5 MiB on large libraries.
- **Linux AppImage Login Autostart:** preferred `$APPIMAGE` over `std::env::current_exe()` when writing `~/.config/autostart/org.zinc.app.service.desktop` so autostart survives reboot instead of pointing at an ephemeral `/tmp/.mount_*` path.
- **Malformed PDF Parser Panics:** upgraded `hayro` from 0.8 to 0.10 to prevent parser panics on malformed PDFs.
- **Zotero Sync & Web Extractor Metadata:** recorded the exact `dateModified` Zotero holds as the push baseline in `zn-sync`, honored schema-mapped title fields (`caseName`, `nameOfAct`) in the web extractor, serialized deferred CSL disk scans, and scoped registered font tracking per GPUI `App` instance.

## [0.4.10] - 2026-12-10

### Added
- **Password-Protected PDFs:** opening an encrypted PDF now displays an unlock prompt inside the reader so you can enter its password and read, search, view outlines, and follow links without errors.
- **No-Flicker PDF Zoom & Parallel Page Rendering:** zooming in PDF view keeps the scaled previous page visible until the crisp page finishes rendering, while nearby pages pre-render in parallel in the background.
- **Bounded Reader Graphics Memory:** far-offscreen PDF pages and closed reader tabs now release their graphics memory automatically so long books stay light.

### Changed
- **Right-Click Link Previews & Left-Click Navigation in PDF and Reading View:** internal and external PDF links in both PDF view and Reading view now follow the link immediately on left-click (recording **Back / Forward** history for internal links) and open a persistent preview card on right-click — showing the scrollable destination page for internal links and the full address with **Open** and **Copy** for external links — until closed with `Esc`, `×`, or an outside click. Citations and figure mentions continue to open preview cards on hover.

### Fixed
- **Hover Preview Cards Closing Under the Pointer:** moving the pointer into a citation or figure hover card body no longer triggers an early hide timer in PDF view or Reading view, and the gap between the link and card is smoothly bridged so you can scroll and click controls inside the card reliably.
- **Taskbar & Dock Icons on Windows and Linux:** embedded the application icon directly into the Windows executable (fixing blank taskbar, Start Menu, and pinned shortcut icons in Velopack installs), packaged Linux releases with a matching application ID and icon, set window icons for X11, and registered the user desktop entry on Linux startup for Ubuntu Wayland.
- **Smooth, Fast Scrolling in Reading View:** cached reflowed document blocks and inline spans, virtualized offscreen blocks, culled offscreen text lines during painting, stopped unnecessary re-renders when moving the pointer across plain text, and tuned wheel and keyboard scrolling (`PageUp`, `PageDown`, `Home`, `End`, arrows) in Reading View.
- **Citation Formatting Fallback:** when the optional JavaScript citation runtime is not installed, document sessions now fall back to the built-in Rust formatter instead of dropping page numbers, prefixes, suffixes, author suppression, and footnote `ibid.` rules.

## [0.4.9] - 2026-12-10

### Added
- **Link Cards in PDF View & Reading View (#17, thanks to @ashutoshjangle):** hover an internal PDF link (a LaTeX `\ref` to a theorem, lemma, equation, section or footnote) in either PDF view or Reading view to open a card showing the page it points to, at the size you are reading, scrolled to the destination, with a blue marker at the exact spot and the section heading — following the same hover-to-preview, click-to-pin model as citation and figure cards. The card scrolls through the whole page; scrolling past its top or bottom edge, or clicking **Show page N**, adds the page before or after for statements cut by a page break. Click a page or **Go to** to follow the link (staying inside Reading view when active, with floating **Back / Forward** history pills to return). Hover an external link to see its address, with **Open**. Pages come from the reader's own page cache (with instant thumbnail fallback) and are rendered by `hayro` on a background thread only when needed.

### Changed
- **Browser Extension as Default Web Option & Agent Install Guide:** promoted `Zinc-Extension-<version>.zip` as the default browser/web download on the website and updated the AI agent install guide with both Desktop and Browser Extension installation steps and current Velopack release filenames.

### Contributors
- **Ashutosh Jangle (@ashutoshjangle):** link cards in PDF View and Reading View (#17).

## [0.4.8] - 2026-12-09

### Added
- **Selection Checkboxes & Select All on Item Lists:** added leading selection checkboxes on both **Cards view** and **Classic Table view** (click toggles an item, Shift+click selects a range), an indeterminate/checked **Select All** toggle (in the Sort bar for Cards view and the leading column header for Classic Table), a quick **Clear** selection action, and a **Show selection checkboxes** toggle in **Customize Cards** and **Settings > Layout**.
- **Nested Dropdown & List Scrollbar Indicator:** added a subtle right-edge scrollbar thumb indicator and persistent scroll state on item pane pickers (`Item Type`, `Add to Collection`) so long scrollable pickers clearly show scroll position.
- **OS-Aware Website Downloads & Web Edition Highlight:** updated the download page and homepage with automatic OS detection, per-platform install instructions, side-by-side Web Edition & Browser Extension downloads, and clarified 2,867-style CSL parity results.

### Fixed
- **Nested Scrollable Lists Bleeding Scroll Outside:** isolated scrolling with `.occlude()` and `.flex_none()` rows across 20+ nested dropdowns, pickers, Settings lists (including the 2,867-style CSL list and BBT scope dropdown), modal dialog lists, and reader popovers so scrolling inside a list never scrolls the outer pane underneath.
- **Customize Cards in the Wrench Menu:** fixed **Customize Cards…** in the toolbar wrench (Tools) menu and top menu bar via `MenuAction::OpenCustomizeCards` so it opens the **Customise Cards** dialog instead of Settings > Appearance.
- **Fit Columns to Window with Checkboxes:** accounted for the 32 px checkbox column width when fitting Classic Table columns to the window width.
- **CI Build Speed & Reliability:** switched release builds to thin parallel LTO, split macOS packaging after tests, pinned Linux CI runners to `ubuntu-24.04`, and enabled remote S3 `kache` caching.

## [0.4.7] - 2026-12-09

### Added
- **Guided 4-Step First-Run Setup Wizard:** replaced the single-screen start page with a step-by-step onboarding flow covering **1. Library & Import** (Create New, Open Existing, Import from Zotero, Import from EndNote / Mendeley / Citavi / Papers 3 / BibTeX / RIS / CSV, or Demo), **2. Citation Engine** (`citeproc-rs`, optional one-click `citeproc-js`, or `Hayagriva`), **3. Web Browser & Word Processor Connectors** (Chrome/Edge/Firefox native host, `:23119`, Microsoft Word, LibreOffice/WordCraft `:23116`, and Floating Citation Picker), and **4. Sync & Sign In** (optional Zotero.org OAuth / API key or 100% local).
- **One-Click Optional `citeproc-js` Installer in Settings & Onboarding:** download, SHA-256 verify, hot-reload, and remove upstream `citeproc-js` (`2.4.63`) on demand across Windows, macOS, and Linux into the per-user vendor folder with zero restart required and zero copyleft code bundled in Zinc.
- **Native Reference Manager Importers & 15-Format Import Dialog:**
  - **EndNote 20/21/25 (`.enl` + `.Data/`, `.enlx` ZIP)** pure-Rust SQLite importer preserving references, creators, notes, nested Group Sets/Custom Groups, and PDF attachments (plus actionable XML guidance for legacy EndNote ≤X9).
  - **Citavi 5/6/7 (`.ctv5`, `.ctv6`, `.ctv6bak` ZIP)** pure-Rust importer preserving references, hierarchical Categories & Groups, Keywords, Knowledge Items, local attachments, and PDF highlight annotations.
  - **Papers 3 (`.papers3` / `Database.papersdb`)** pure-Rust CoreData SQLite importer preserving publications, nested collections, keywords, PDFs, notes, and reader annotations.
  - **Mendeley Desktop PDF Highlights & Sticky Notes + Encrypted SQLite Wiring:** wired GPUI Desktop Mendeley imports through `zn-sync` with AES-256-OFB decryption, PDF attachment copying, and `FileHighlights`/`FileNotes` annotation import.
  - **BibTeX / JabRef / BibDesk / RIS / EndNote XML / Refer (`.enw`) / CSV Overhaul:** routed GPUI text imports through `zn-ops` so notes, nested collections (JabRef `groups`/`jabref-meta`, BibDesk `Bdsk-File-N` & Static Groups), RIS `L1`, EndNote XML `internal-pdf://`, Refer `.enw`, and CSV files import completely with path-traversal guards.
- **Cross-Platform Parity Improvements & Tests:**
  - **In-app ZotMoov Attachment Modals:** replaced Windows-only PowerShell prompts with native GPUI dialogs for Rename Attachment File, Move/Copy Confirmation, and Convert to Stored across Windows, macOS, and Linux.
  - **Pure-Rust Native Messaging Host Installer (Win/Mac/Linux):** one-click native host registration for Chrome, Chromium, Edge, and Firefox unlocked in Settings > Integrations and onboarding across all desktop OSes.
  - **Firefox MV3 Extension Build Target:** added `--firefox` build flag (`extension/build.ts`) and guarded `chrome.offscreen` cleanly.
  - **MCP HTTP & Stdio Symmetry:** unified `POST /mcp` (`format_bibliography`, `format_document`) and `--mcp-stdio` (plugin tools + citation tools, 18/18 parity).
  - **macOS Native Menu Bar, Browser/WASM System Dark Mode & Dynamic Shortcut Labels:** registered standard macOS app menus (`cx.set_menus`), wired live `window.appearance()` dark-mode tracking in `zn-gpui-web`, and added runtime macOS shortcut/font detection.

### Fixed
- **Security & Keychain Persistence:** persisted Linux plugin secrets with 0600 atomic file creation and closed the Zotero sync API key 0600 TOCTOU window; replaced Windows `cmd /C start` URL launchers with `rundll32 url.dll,FileProtocolHandler` (`CREATE_NO_WINDOW`) and `wasm32` `cx.open_url`.
- **macOS Self-Updater & Packaging:** fixed `Contents/MacOS/zinc-gpui` binary verification in macOS self-updates, ad-hoc codesigning, and Linux `org.zinc.app.desktop` / case-sensitive path handling.
- **Floating Citation Picker & Wayland Reliability:** switched default global hotkey to `Ctrl+Alt+K` / `Cmd+Shift+Y`, dispatched macOS Carbon hotkeys on the main thread via GCD, subscribed to Wayland GlobalShortcuts responses, prioritized `WAYLAND_DISPLAY` in `rich_clipboard`, and improved Wayland WebView guidance.
- **Non-Blocking `citeproc-js` Worker Reload:** dropped previous `CiteprocHost` workers on a detached thread so removing `citeproc-js` while prewarm is active never stalls the UI thread, and trusted Linux FHS bytecode roots.

## [0.4.6] - 2026-12-09

### Added
- **Find Reference Updates & Preprint → Published Upgrade:** right-click any regular item (or multi-selection) and choose **Find Reference Updates…** to re-query Crossref (`relation["is-preprint-of"]`, `is-version-of`, `has-version`), OpenAlex (`publishedVersion`), arXiv, PubMed, Europe PMC, and Open Library — upgrading preprints to published journal articles while preserving `Preprint-DOI:` / `arXiv:` in `extra`, reviewing field-by-field diffs in a Quiet Paper modal, and keeping collections, tags, notes, PDF attachments, and citation keys intact.
- **Watched Folders + Auto-Match PDFs:** configure one or more watched folders in **Settings > Files & Storage > Watched Folders** (with recursive scanning, target collection, post-import file actions — Keep in place, Move to Zinc storage, Move to `"Imported"` subfolder, or Trash original — and **Scan Now**). Debounced settle checks ignore in-progress downloads (`.crdownload`, `.part`, `.tmp`), validate `%PDF-` / `PK` headers, deduplicate by SHA-256 across restarts, and run automatic off-UI-thread `pdf_metadata` DOI/ISBN/arXiv matching plus ZotMoov storage organization.
- **Universal Floating Citation Picker ("SmartCite Anywhere") & Document Citation Scanner:** trigger Zinc's frosted-translucent floating citation picker over any writing app via configurable global hotkey (`Ctrl+Shift+C` / `Cmd+Shift+C` with native Win32, macOS Carbon, Linux X11, and Wayland GlobalShortcuts portal support), system tray (**Quick Cite Picker…**), or CLI (`--cite-picker`). Switch between **Formatted** (plain + rich HTML via `citeproc-rs`), **Bibliography**, **LaTeX** (`\cite`, `\parencite`, `\textcite`, `\autocite`), **Pandoc / Markdown** (`[@key]`), and **Scannable** (`{Author, Year #key}`) output modes, and scan `.md` or `.rtf` manuscripts via **Tools > Scan Document Citations (RTF / Markdown)…** to export formatted citations and bibliographies without overwriting the source file.
- **Expanded test suites:** added 5 headless GPUI UI harness test suites (`reference_updates.rs`, `watched_folders_ui.rs`, `universal_cite_scanner_ui.rs`, `dec_settings_integrations.rs`, `dec_dialogs_reader_ui.rs`) plus comprehensive `zn-epub` (27 tests) and MV3 browser extension (82 tests) unit suites.

### Fixed
- **Headless daemon concurrent startup safety:** retried `open_server_db` with short backoff on transient `SQLITE_BUSY` when `:23120`, `:23119`, and `:23116` open a fresh library simultaneously at startup instead of silently falling back to an in-memory database.
- **Embedded Universal Citation Picker focus:** fixed input auto-focus when opening the Universal Citation Picker inside `OverlayHostView`.
- **CI build caching:** bumped `kache` `max-size` to `6GiB` in `gpui-rs.yml` to prevent large-crate cache evictions across runs.

## [0.4.5] - 2026-12-09

### Changed
- **Dual `MIT OR Apache-2.0` license:** relicensed Zinc's source tree, crates, website, packaging metadata, and About UI from AGPL-3.0 to dual **MIT OR Apache-2.0** (`LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`). Removed deprecated TypeScript `core/`, `gpui-ui/`, `reader-host/`, and vendored copyleft scripts; `citeproc-js` (`CPAL-1.0 / AGPL-3.0`) and Zotero translators (`AGPL-3.0`) remain supported as optional, user-supplied extensions.
- **Clean-room `zn-base` schema, localization, date parser, and particle parser:** shrank `schema.json` by 91.3% (393 KB → 34 KB) for 16.8× faster cold parse with 100% API parity, added 17 original clean-room UI localization packs (`locales/*.json`) with lazy loading and RTL support, and replaced `date.rs`, `parse_particles`, `commit-lint`, and compatibility test suites with original implementations.

### Added
- **Pure-Rust HTML metadata extractor (`zn-connector`):** built-in, zero-JS URL capture supporting Highwire / Google Scholar (`citation_*`), PRISM, Schema.org JSON-LD and microdata (`VideoObject`, `VisualArtwork`, `Book`, `Report`, `DefinedTerm`, `Preprint`), COinS (with Wikipedia footnote-COinS filtering), Dublin Core, OpenGraph, `<link rel=alternate>`, and automatic DOI/PMID/PMCID/arXiv/ISBN enrichment + PDF attachment promotion.
- **Clean-room MV3 browser extension (`extension/`):** zero-dependency `MIT OR Apache-2.0` extension for Chrome, Edge, and Firefox with a 3-tier transport waterfall (Desktop HTTP → optional Native Messaging Host → embedded browser WASM library), Quiet Paper popup and options UI, and built-in EPUB & sanitized web-snapshot reader.
- **Shared pure-Rust `zn-epub` crate:** `#![forbid(unsafe_code)]`, `wasm32`-compatible ZIP/ZIP64, EPUB 2/3, and HTML snapshot sanitizer crate wired into both Desktop Zinc (`/reader/epub`, `/reader/snapshot`) and `zn-core-wasm`.
- **Sandboxed WASM web-extractor plugin API (`zinc:plugin/web-extractor@0.1.0`):** added the data-only `plugin-extractor` WIT world, Rust/JS SDK bindings, unified priority-sorted dispatch in `add_identifier.rs`, and a sample MIT/Apache YouTube extractor plugin (`plugin-api/samples/youtube-extractor/`).
- **Settings > Plugins > Web Extractors & Site Translators:** new settings panel showing installed WASM extractors, one-click download/update/remove for optional upstream Zotero site translators (with hot-reload and commit metadata), and a **Prefer installed Zotero site translators** priority toggle.
- **`citeproc-rs` WASM Word demo:** wired the standalone Word sidebar demo and tests to pure-Rust `zn_cite_runtime.wasm` (making `citeproc-js` optional everywhere).
- **Updated website and documentation:** refreshed the home page with an interactive `citeproc-rs` vs `citeproc-js` citation speed race, everyday capture/Word speed strip, all-native stack summary, and updated user/developer guides.

### Fixed
- **15–40× faster `citeproc-rs` APA disambiguation & faster WordCraft/LibreOffice dialogs:** bumped `citeproc-rs`, replaced dialog polling with `Condvar` wakeups, and cut redundant Zotero protocol RPCs, SQLite N+1 queries, and rich-text writes.
- **Zotero translator compatibility:** added a clean-room `Zotero.RDF` triple-store shim for `Embedded Metadata → RDF.js` chains and fixed forwarding of nested translator `exports` and `itemDone` handlers.
- **UTF-8 safety & Zotero protocol edge cases:** prevented UTF-8 byte-slice panics on non-ASCII author names in `html_meta.rs`, matched upstream Zotero edit-citation parsing and dialog state, rejected invalid citation shapes, and separated Zinc Browser Connector from official Zotero Connector settings.

## [0.4.4] - 2026-12-08

### Added
- **Restored Word add-in & Browser Connector install buttons in Settings > Integrations:** direct **Install** / **Reinstall** / **Uninstall** controls for the Microsoft Word COM add-in and Browser Connector native-messaging host, with a close-Word safety guard and packaged Velopack path discovery alongside dev layouts.
- **Startup missing-connector reminder:** shows an unobtrusive bottom-right card on launch when the Word add-in or Browser Connector is not installed, with one-click install actions, **Integrations Settings**, and **Never ask again**.
- **Settings toggle for startup connector prompts:** **Notify on startup if connectors are not installed** in Settings > Integrations (`promptMissingConnectors`, on by default).
- **Documentation screenshots:** added floating citation picker (compact & expanded) and Document Preferences screenshots to the user guides and README.

### Fixed
- **Local Zotero sync worker races:** captured post-sync file and outbox stamps before publishing idle state, stopped clearing pending `push_due`/`pull_due` timers when only the other side fires, and included the SQLite header file change counter in file stamps so rapid same-size commits are never missed.
- **CI build cache sizing:** bumped `kache` `max-size` to `4GiB` in `gpui-rs.yml` to prevent mid-build cache evictions.

## [0.4.3] - 2026-12-07

### Added
- **Zotero 10 integrations:** loopback HTTP + Local Web API v3 on `:23119`, WordCraft / LibreOffice TCP server on `:23116`, and headless `--serve` background daemon.
- **Standalone floating citation picker & Document Preferences:** opens in its own compact, dynamically resizing frosted-translucent window (`560×340` → `560×510` on selection; `580×610` for Document Preferences) without lifting the main library window—works when Zinc is open, minimized to tray, or closed with `--serve`.
- **Cross-platform system tray:** `--tray` with Linux `com.canonical.dbusmenu` menu, macOS native `NSStatusBar`, and Windows `Shell_NotifyIconW`.

### Fixed
- **WordCraft & LibreOffice RTF formatting:** emit RTF over `:23116` so `&`, italics, en-dashes, and hanging indents render cleanly instead of raw HTML entities.
- **Quick Format Enter multi-citation:** pressing Enter with a query appends the top match; Enter on an empty box inserts the cluster.
- **Neutral defaults & clean identifiers:** `org.zinc.app` identifiers, neutral default institution (`none`), and Velopack-only cross-platform packaging.

## [0.4.2] - 2026-12-06

### Added
- **Velopack auto-update packaging:** wired opt-in Velopack packaging and auto-updates across Windows, macOS, and Linux release builds.

### Fixed
- **Smooth Linux Wayland touchpad scrolling and kinetic momentum:** removed the hardcoded 3× Wayland continuous-scroll multiplier in vendored `gpui_linux`, buffered `wl_pointer` `Axis` / `AxisSource` / `AxisStop` events cleanly until `Frame`, emitted full `TouchPhase` (`Started` / `Moved` / `Ended`) transitions for elastic overscroll, and added frame-rate-independent kinetic glide after finger lift (cancelled safely on touch-down, click, pointer leave, or modifier changes).
- **Eliminated O(N) per-scroll list rebuilds across all platforms:** cached grouped card rows, table rows, and scrollbar height models in `ItemsPaneView` so scrolling large libraries no longer re-groups all items and recomputes prefix sums on every scroll frame.

## [0.4.1] - 2026-12-06

### Added
- **Institutional access in Settings > Find Full Text:** search built-in university presets or the online SeamlessAccess federation, set an OpenAthens domain, Shibboleth/SAML entity ID, or library proxy (EZproxy) address, and click **Sign in to library…** to log in inside Zinc and keep your library session for Find Full Text.
- **AI Tools (MCP Server) setup in Settings > Integrations:** clearly shows Zinc's local HTTP (`http://127.0.0.1:23120/mcp`) and stdio (`--mcp-stdio`) MCP endpoints, with copyable setup commands/configs and safe JSON config install for Claude Desktop, Claude Code, ChatGPT, Codex, Antigravity, and Pi.

### Changed
- **Updates on Windows restart Zinc sooner:** after "Restart to Update", Zinc is back in about 10 seconds instead of 16. The installer starts PowerShell three times instead of six and no longer scans every running program to find Zinc.
- **Clearer top-bar status badges:** separated the **Local tools** badge (`Local tools` / `Tools off`) from the compact **Sync status** badge (`Connected` only when online Zotero sync is linked, `Local sync`, `Syncing…`, `Sync error`, or `Sync off`), with full sync summaries shown in notifications and hover tooltips instead of expanding the top bar.
- **Responsive layouts across toolbars, cards, reader, settings, and modals:** narrow panes and compact cards adapt cleanly without clipping buttons or controls.

### Fixed
- **Faster citeproc-rs citation previews:** suppressed noisy internal `salsa` INFO logs, reused the open daily log handle without double redaction, and merged plain-text citation and bibliography previews into a single engine pass.
- **Non-blocking citation key refresh with progress:** **Refresh all citation keys** now compiles the formula once, checks collisions in memory, rebuilds search once, and runs in the background with live progress instead of hanging the window.
- **Local and online Zotero sync reliability:** chunked large local sync updates into 200-item transactions, used background reloads on sync completion, and paused background Better BibTeX writes during sync to stop UI freezes; accepted empty `[]` responses on Zotero's `format=versions` endpoints; persisted and auto-recovered online sync mode (`zotero-org`); routed **Sync Now** to local sync when active; and fixed the **Sign in to Zotero** dialog so pasting an API key actually connects your account.
- **Reading View toolbar contrast and uncropped figures:** toolbar controls and accents now match the Light, Sepia, or Dark reading surface regardless of app theme, and figures use layout-aware bounds and aspect-preserving sizing so they are no longer cropped inline or when opened.
- **Unified menu chevrons and card note button:** popup menus now draw a single consistent chevron icon for both Back and submenus (removing duplicate text glyphs), and clicking a card's **1 note** / **N notes** button opens the note directly in the right sidebar instead of toggling the inline child list.
- **Browser edition elastic scrolling and compact cards:** fixed WASM elastic scrollback and prevented bottom action buttons from clipping on compact cards.

## [0.4.0] - 2026-12-06

The Rust app now does everything the earlier Bun-based Zinc did: the remaining features, menus, keys and settings were ported and checked against the old app's tests (about 2,400 tests in all). Search is several times faster, Windows gets a new installer, and the item list has a new look.

Opening a library in 0.4.0 upgrades it to a new version, after saving a backup next to it. Older versions of Zinc cannot open an upgraded library, so update every copy of Zinc that uses it.


### Added
- **Selected tags show above the item list:** when you filter by tags, they appear as chips in a bar under the search box, so the list is clearly filtered. Click × on a chip to drop that tag, or Clear to drop them all. On a narrow list the chips wrap onto a second line, and the rest collapse into "+N more", which opens the Tags pane. In the Tags pane, selected tags now stand out with a tick and a filled background.
- **Update download progress:** Settings → Updates shows how far a download has got ("Downloading Zinc 0.3.2… 42% · 17.0 of 40.0 MB") with a bar under it.
- **About page in Settings:** shows Zinc's version and licence, the software, fonts and icons bundled with it, and every Rust library the app is built from with its licence. A filter box searches the libraries by name or licence, and clicking one opens its project page.
- **A softer, glassier look:** the item list sits on a translucent grey panel; cards are rounded, and a soft glow follows the pointer over cards, table rows, sidebar rows, menu entries and the item pane's section headers. Buttons have a small shadow and look pressed while you click. The selected card shows a thin outline. None of this takes your accent colour; buttons, chips and the Add button still do.
- **Icons beside every field:** every field in the item pane's Info section (DOI, ISBN, journal, publisher, place, language and the rest) and every creator role (author, editor, translator and others) has an icon, and Save buttons show a save icon.
- **Keep citation keys fixed once made:** a new switch in Settings > Better BibTeX pins each new citation key once the item has not changed for 10 minutes, so later edits to the title or authors no longer change it. It is off by default and uses Better BibTeX's own setting, so both apps agree.
- **Zinc reopens where you left it:** the window comes back at the same position and size, on the same screen, and maximized or full screen if it was. If that screen is no longer connected, or the window would end up mostly off screen, it opens centred as before. On Linux with Wayland, only the size is restored, because Wayland decides where windows go.
- **Elastic scrolling:** scrolling past the top or bottom of the item list (cards and table), the sidebar and its tags, the item pane and Settings stretches the content a little with growing resistance, then springs back when you stop. It follows the touchpad the way Edge does: the content starts back as soon as your fingers lift, a fast flick bounces a little further, and a mouse wheel does not stretch the list. The scroll position and scrollbar do not move. Turn it off in Settings > Appearance > Elastic scrolling.
- **Settings > Diagnostics & Maintenance: relink moved files, import from Zotero, save the log:** "Relink moved files" looks in a folder you choose for PDF and EPUB files that moved and reconnects the attachments that lost theirs (a name that matches more than one file is skipped, never guessed). "Import tag colours from Zotero" and "Import saved searches from Zotero" copy them from your Zotero library without changing it; colours and search names you already have are kept. "Save log as zip" saves a report of recent errors and the daily log files for a bug report, with passwords, keys and your user folder removed. Zinc now keeps one log file per day and deletes logs older than 14 days.
- **Citation styles: remove an installed style, and styles in the library folder:** a style you installed has a bin button in Settings > Citations. Built-in styles, the style in use and a style that other installed styles depend on are refused, with the reason. Styles in the `styles` folder next to your library (where the browser connector and Word put them before) now show up too.
- **`zinc-vendor` replaces two Bun scripts:** `zinc-vendor fetch` downloads the pinned Zotero translation code and `zinc-vendor update-translators` refreshes the translators, without Bun. Zinc reads `<ZN_DATA_DIR>/translators` before the translators that ship with it.
- **Item pane: every field of every item type, and a way to change the type:** the Info section now lists all the fields Zotero has for the item's type, in Zotero's order (a book shows ISBN and Number of Pages, a case shows Case Name, and so on), instead of a fixed list. Extra opens a box for several lines. A date shows the year, month and day Zinc found in it. DOI and URL rows have a button that opens the link. The Item Type row opens a list of every type. If the new type has no place for some text you typed, Zinc names those fields and asks before removing them.
- **Item pane: collections, tags and related items:** "Libraries and Collections" has an Add button with a search box and a remove button on each collection, so you can file an item without leaving the pane. The tag box suggests tags already in your library as you type (matching tags first, colored tags with their dot); use the arrow keys, Tab or a click to pick one. "Add Related" now searches your whole library, not just the list on screen.
- **Browser extension: saving from web pages, export, import and emptying the browser library:** the browser edition's library now takes everything the Zinc Connector sends: items, web page snapshots, PDFs and other files, the save popup's Remove and Cancel, and the collection you pick in the popup (it is remembered for the next save). Attachment files are kept in the browser's own storage and are indexed for full-text search after the save, so a long PDF no longer keeps the popup waiting. The library can be exported as one zip (the database plus every attachment folder, with paths that work outside the browser), a Zotero or Zinc data folder can be imported into an empty browser library, and the library can be emptied after it moved into the desktop app.
- **Item right-click menu: the entries the old app had:** Open (the best file, else the link, else the DOI), Locate, References…, Mark as Read / Unread, Show in collection…, Add to collection (a tree with your pinned collections first and ticks for collections the item is already in), Show in / Remove from My Publications, Create Bibliography from Items…, Export Item(s)… and Move to Storage Folder. A submenu replaces the menu and starts with ‹ Back.
- **Locate engines you can change:** Settings > General > Locate lists the search engines of an item's Locate menu. Turn each on or off, move it, remove it, add one from the address of an OpenSearch description, import the engines from Zotero's data folder (read only) or restore the default. Engine addresses can use the item's title, year, author and other fields. The item pane's Locate button shows the same list, with View Online, Library Lookup, Search Google Scholar and Show File first.
- **Keys:** Ctrl+Tab / Ctrl+Shift+Tab (or Ctrl+PageDown / Ctrl+PageUp) switch tabs, Ctrl+1 to Ctrl+8 go to that tab, Ctrl+9 to the last, Ctrl+W closes the tab. Ctrl+F or Ctrl+Shift+K goes to the quick search box, Ctrl+N adds an item, Ctrl+Shift+N adds one by identifier, and Ctrl+Shift+F opens Advanced Search from anywhere in the window. All of them can be changed in Settings > Shortcuts, and the Keyboard Shortcuts list shows the keys now in force.

### Changed
- **Faster search:** the search box waits until you stop typing (about a fifth of a second), then searches in the background with a spinner beside the box, so typing never stutters. "Everything" and "All Fields & Tags" now answer from the search indexes: on a 28,500-item library the first page for a common word takes 27 ms instead of 281 ms, and a name 10 ms instead of 89 ms. Tag searches use a new index, and the match count is exact.

- **Card titles use Manrope** instead of the serif font, and so does the date or group shown beside the scrollbar while you drag it.
- **A quieter citation key row:** the key in the item pane is plain text with a copy button and a pin button that appear when you point at the row; the pin stays visible while the key is pinned and unpins it with a click.
- **New Windows installer:** `Zinc-<version>-win-x64-setup.exe` is now built with cargo-packager, as an NSIS installer (still per user, no administrator rights, with the Word add-in and browser connector as options). Installing it over a copy from the earlier installer removes that copy and keeps your library, attachments and settings. For scripted installs use `/S`, `/COMPONENTS="app,word,connector"`, `/ZNRELAUNCH` and `/D=<folder>`; the earlier `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART` still work, so installed copies can update. The uninstaller is `uninstall.exe` in the install folder (`uninstall.exe /S [/REMOVEDATA]`), and **Apps & features** lists Zinc as `Zinc`.

### Fixed
- **Settings drop-down menus:** an open menu now floats over the page instead of making its row taller, and an option's name no longer runs into its description.
- **Installing over a running Zinc MCP server:** when an AI app such as Claude or Antigravity was using Zinc's MCP server, Setup said "Zinc is running and did not close" and stopped. Setup now stops those windowless copies itself, and still asks an open Zinc window to close so it saves your edits first.

- **Notifications close on their own:** ordinary messages pop up and close without piling up in the notification tray. Only an available update stays until you act on it, and Find Full Text or full-text indexing stays while it runs; its result pops up when it finishes.
- **Clicking a note under an item opens it:** in the card and table views, clicking a child note now opens it in the item pane, expanding and scrolling to the Notes section when it was collapsed or out of view.
- **Unread dots follow the old rule and file:** an item shows the dot only when it was added after Zinc began keeping read marks or you marked it unread, so an existing library no longer starts with a dot on every row. `read-state.json` keeps the old format (`_installedAt`, `items`), the first Zinc format is still read, and Space, M and Mark as Read / Unread save at once.
- **Tag rename and delete reach every item:** child notes and attachments, trashed items and libraries of more than 5,000 items are all included.
- **The library you chose stays the library:** a library set with `ZN_DB`, `ZN_LIBRARY` or Settings is never swapped for another library found in the default folders. If that file is missing, Zinc shows the first-run page instead of opening a different library.
- **Sync reports attachment problems:** when some attachment files could not be uploaded or downloaded, or an attachment step failed, the sync result says so instead of showing a plain success.
- **Word: inserting from a header, footer, text box or comment:** the citation and bibliography commands now stop with a message to move the cursor to the document body, a footnote or an endnote, instead of writing into the wrong place.
- **Uninstall removes only Zinc's own settings and logs:** "Also remove your Zinc settings and logs" deletes the known settings files and logs, never libraries, attachments or other files, and the Word add-in is only unregistered.
- **Arabic and Hebrew are drawn in the right order on Windows again:** Arabic letters join and read from the right, Hebrew is no longer reversed, and a line takes its direction from its first letter. Colored, underlined, struck-through and highlighted Arabic or Hebrew text now keeps its own style on every platform.

## [0.3.1] - 2026-12-03

### Fixed

- **Updates and the version shown in Settings:** Settings > Updates always said "Zinc 0.1.0", and the update check compared releases against 0.1.0. It now shows the installed version, so an installed release is no longer offered itself again as an update. A copy built from source says "development build" and does not update itself.

## [0.3.0] - 2026-12-03

### Added

- **citeproc-rs, a faster citation formatter that is now the default:** Settings > Citations names the three formatters in plain words: citeproc-rs ("Recommended", the default), citeproc-js ("Zotero's formatter", slower) and Hayagriva ("Quick preview", basic). citeproc-rs is a rewrite in Rust of citeproc-js, the formatter Zotero uses. In real Word, 84 of 84 checked citations and reference-list entries came out exactly as Zotero's own formatter makes them, in six styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature), with both citeproc-rs and citeproc-js (`word/sidebar/test/word-e2e-identical.test.ts`). Across all 2,867 official styles, 97.8% of test citations match Zotero's formatter (see Changed below), and the rest are known mistakes in Zotero's formatter that citeproc-rs does not copy; switch to citeproc-js for exactly what Zotero prints. Word fields stay Zotero's, so a document still goes back and forth with Zotero's own Word plug-in.
- **Word and the browser connector use the formatter chosen in Settings:** they follow Settings > Citations instead of a fixed formatter. When Hayagriva is chosen, documents use citeproc-rs instead, so citations in a document keep matching Zotero's.
- **Delayed citation updates in Word:** the Word sidebar has an "Automatically update citations" setting, as Zotero does. When it is off, new or edited citations get a dashed underline until you click Refresh all, and the bibliography says it is out of date. When updates in a document are slow, the sidebar asks whether to turn automatic updates off for that document. The Office.js add-in draws the same underline.
- **Official citation styles:** the built-in styles are now the unmodified official CSL styles, and both formatters use the official locales, so OSCOLA (British English) no longer differs between them. Note styles give "ibid." and short notes as in Zotero.
- **Arabic and Hebrew text, and real bold and italic, in the browser edition and on Linux:** the bundled fonts now include Noto Sans Arabic and Noto Sans Hebrew, plus Bold and Italic faces for the interface fonts (they were drawn in regular weight). Clicking the empty space of a note editor now focuses it.
- **Pure-Rust GPUI desktop app (`gpui-rs/`):** Zinc's desktop app now runs as a single pure-Rust binary (`zinc-gpui`) built directly on Zed's GPUI (`gpui` 1.30), linking the shared Rust core crates in-process with zero Bun or Node runtime. On a 12,454-item library, it reaches a usable library in 0.65 s (vs 16.3 s for Zotero 10) at 261 MB working set (194 MB private RAM, 4.1× lower than the earlier Bun AOT build).
- **Pure-Rust PDF reader and sub-millisecond Reading View:** PDF rasterization, text extraction, and structured Reading View reflow now run in pure Rust on `hayro 0.8` without a PDFium binary (~15.9 ms per 2× HiDPI page, 0.46 ms Reading View reflow).
- **Pure-Rust GPUI browser edition (`zn-gpui-web`):** the same Rust GPUI interface compiles to single-threaded WebAssembly (`gpui_web` + `gpui_wgpu`) backed by `@sqlite.org/sqlite-wasm` with IndexedDB persistence, bundled fonts/icons, in-memory `hayro` PDF rendering, and both standalone web and Chrome/Edge MV3 extension targets.
- **Plugin Install and Uninstall in the Rust app:** Settings > Plugins and the Plugin Manager modal now support installing `.znplugin`/`.zip` archives, `manifest.json` files, or folders and removing plugins with an inline two-step confirmation, powered by the embedded Wasmtime runtime (`zn-wasm-runtime`).
- **Pure-Rust property fuzz suite (`fuzz_rust`):** added 8 deterministic, seed-replayable fuzz targets in `gpui-rs/crates/zn-ui-tests/tests/fuzz_rust.rs` (BibTeX/RIS/NBIB/CSL/EndNote/MODS/RDF importers, SQLite FTS5 query parser, plugin ZIP/manifest installer, PDF/Reading View extractor, CSL formatter, BBT citekeys, and Word tracked-changes payloads), wired into the nightly fuzz workflow.
- **`format_document` MCP tool:** formats a whole document in one call over stdio. Send citation clusters in document order and uncited items; it returns text or HTML with Zotero's numbering, Ibid and 2020a/2020b rules. It is not read-only, because it can download a missing style from zotero.org.
- **MCP formatting uses the formatter chosen in Settings:** over stdio, `format_bibliography` and `format_document` follow Settings > Cite > Formatting mode, read on every call. Before, `format_bibliography` always used citeproc-rs. `format_bibliography` with `format` set to `rtf` still uses citeproc-rs.
- **Setting: Include URLs of paper articles in references:** off by default, as in Zotero, so journal, magazine and newspaper articles with page numbers leave out their web address and access date. Turn it on to print them. It applies to every formatter and to the MCP tools.

### Changed

- **citeproc-rs matches Zotero's formatter character for character:** across all 2,867 official CSL styles (5,728 citations and reference lists), 97% now come out exactly as Zotero's own copy of citeproc-js makes them, up from about two thirds; this includes dashes, spaces, no-break spaces and punctuation, and the reference lists Word receives (RTF) as well as what you see in Zinc. The rest are known mistakes in Zotero's formatter that citeproc-rs does not copy, such as superscript French ordinals in some styles, labels leaking into date ranges, and page numbers that Zotero's current version leaves out of some styles. Names with particles ("van der Berg") are now split the way Zotero splits them, in both formatters.
- **Faster citations in Word:** on a document with 200 citations from 120 items, in a hidden Word on the development machine, with citeproc-rs: opening and refreshing took 4.8 s (was 10.6 s) in APA and 4.7 s (was 8.0 s) in Vancouver. Changing the style to another and back took 19.9 s (was 40.5 s) in APA and 24.3 s (was 37.5 s) in Vancouver. Inserting one citation at the start took 2.7 s (was 5.7 s) in APA and 9.0 s (was 13.7 s) in Vancouver. Zinc's own formatting time is a small part of this (0.2 s of the 4.8 s for APA); the rest is Word. The add-in makes fewer calls into Word and rewrites a field's code and text only when each changed. Times on other machines and documents will differ.
- **Surnames stay whole, as in Zotero:** a name such as "van der Berg" is cited and sorted as one surname ("van der Berg, Pieter", under V) in both formatters, instead of "Berg, Pieter van der".
- **Reference-list entries keep Zotero's trailing spacing:** text and RTF reference lists keep each entry's trailing space, as citeproc-js does.
- **Developer builds and tests:** `gpui-rs/scripts/dev-cranelift.ps1` makes opt-in debug builds with the Cranelift code generator on nightly Rust, in a separate target folder (release, WebAssembly and CI builds are unchanged). All UI tests now run as one test program: `cargo test -p zn-ui-tests --test ui`. In `word/sidebar`, `bun test/run-word-e2e.ts` runs every real-Word test suite one after another. The Word tests now also cover citations in table cells (order, numbering, refresh and Track Changes).
- **MCP citations:** `format_bibliography` in `zinc-gpui --mcp-stdio` now formats citations and reference lists with citeproc-rs by default.
- **Self-contained `gpui-rs/assets/`:** fonts, Lucide icons, demo PDF, app icons, and `sqlite-wasm` assets now live directly under `gpui-rs/assets/`, decoupling the pure-Rust workspace from the legacy `gpui-ui/` directory.
- **Website & live web demo:** updated the project website and `/demo/` to showcase the pure-Rust GPUI benchmarks and mount the live `zn-gpui-web` WebAssembly build with URL query support (`?theme=dark|light&open=demo&view=reading`).

### Fixed

- **No console window on Windows:** the app opens only its own window. Before, a black console window with log messages opened behind it.
- **Word citations shown as "..." after an insert:** in real Word, a citation that had just been inserted could stay unformatted until the next refresh, because the field scan skipped a field that Word had not yet re-read.
- **Journal articles cited with a URL:** a journal, magazine or newspaper article that has page numbers is cited without its URL and access date, as Zotero does by default, so styles no longer print "[Internet] … Available from".
- **Zotero fields edited in Word:** citations and bibliographies made by Zotero are recognised after Word adds its own `\* MERGEFORMAT` switch to a field that was edited or copied.
- **Dependent styles and organisation names:** a dependent style whose parent style is not installed no longer replaces the bundled style of that name, and authors stored as a single organisation name stay whole.
- **WebAssembly narrow layout and HiDPI hit-testing:** auto-collapses the dual-pane layout below 760 px, widens the Settings navigation column so `"Diagnostics & Maintenance"` fits cleanly, and fixes a `1.25×` HiDPI canvas pointer-offset bug after viewport resizes.
- **Word sidebar and website asset bundling:** stubbed `core/src/native.ts` for browser bundles so `word/sidebar/build.ts` and `website/scripts/sync-assets.ts` bundle cleanly without pulling `node:url` into browser code.

### Contributors
- **Andrea Alberti (@alberti42):** updating GitHub Actions workflows to Node.js 24 (#14).

## [0.2.8.1] - 2026-11-26

Smoother, more reliable dragging of the item list's scrollbar.

### Fixed

- **Dragging the scrollbar follows you anywhere in the window:** while you hold the scrollbar thumb, moving the pointer sideways off the narrow strip keeps scrolling, and releasing the button is never missed.
- **Rows appear while you drag:** the list loads the rows you are passing as you drag (about every 45 ms, skipping pages you have already passed) and loads the page you land on when you let go, so no blank placeholder rows are left behind.
- **Position label in Cards and Classic views:** both views, grouped or not, show a small label for where the list is while you drag. It follows the thumb and stays until you let go.

## [0.2.8] - 2026-11-25

Opens large libraries faster, scrolls the item list more smoothly, and shows menus at once. It also fixes several keys and fields in the library.

### Changed

- **Faster default item list:** sorting by year and then date added, the default order, and counting all items now use indexes instead of sorting every time, and an item's fields and authors are read in one pass. The first start after updating adds the index to the library (database migration 6).
- **Smoother list scrolling and scrollbar drags:** the list checks selection and focus per row more cheaply, rows on screen load before the rest, scroll position updates are throttled, less is drawn outside the view, and Classic view rows use the system's hover style. When you let go of the scrollbar, the page you land on loads at once instead of after a short wait, and mouse moves over the scrollbar are handled at most every 16 ms.
- **Menus open at once, and close when you click away:** the right-click menu on an item opens immediately with the details already loaded and fills in the rest. The collection and locate submenus are built when you open them. Menus and popovers close the moment you press the mouse outside them, and that click no longer reaches what is behind them.
- **Author actions in one menu:** in the item pane, one ellipsis button at the end of each author row opens Switch, Move Up, Move Down, Add Creator and Remove Creator. The five buttons used to cover the first-name field.

### Fixed

- **End and Page Down in the item list:** End now reaches a row that is not loaded yet, and Page Down moves one screenful instead of one row.
- **Arrow keys after clicking a sidebar row:** Up and Down move the sidebar selection, instead of the item selection in the list.
- **Choose collection for several items:** clicking the field opens its list of collections. It stayed empty before.
- **Rename and New subcollection:** the name you type is kept. The menu used to take the keys back from the name field.

## [0.2.7.1] - 2026-11-23

Fixes the Windows window layout of 0.2.7.

### Fixed

- **Panes over the top bar (Windows):** in 0.2.7 the panes were drawn about 70 pixels too high, over the menu bar and the tab row, which hid the sidebar toggle, the Library tab and Settings.
- **Moved attachments on macOS:** when an attachment's file moved, its emptied old folder is now removed on macOS too.

## [0.2.7] - 2026-11-22

Draws Arabic and Hebrew text in the right order, fixes many rows and buttons that ignored clicks, keeps what you type in the item pane when the selection moves, and tightens plugin, file and network safety. It also fixes sync, imports and exports, Word citations, the reader and the installers.

### Added

- **Native note editor (experimental, Windows):** with Settings > Experimental > Show notes natively and Edit notes natively on, Edit opens a native editor with a formatting toolbar. It is offered only where Zinc's renderer can draw it, and the switch says so elsewhere.
- **Right-to-left text:** item fields and the native note view choose their direction as Zotero does, and Arabic and Hebrew are drawn in the right order on Windows, including right-to-left words in a line that starts in Latin script.
- **Pane headers:** panes show a header on hover, with minimise, maximise and hide.
- **Experimental settings:** Settings has an Experimental section with a switch per feature. It includes a native note view and a native note editor (both off by default; the editor needs a GPUIX build with rich text).
- **Office.js Word add-in (preview):** a task-pane version of the Word add-in, which talks to Zinc's local API.
- **LibreOffice Writer sidebar (Windows, preview):** the Word sidebar docked in Writer, built and installed by hand as an extension (see `libreoffice/README.md`).

### Changed

- **Faster Settings open:** Settings now defers and scopes section refreshes (`Files`, `Integrations`, `Sync`, `System`) to the visible section instead of querying all backends and Windows subprocesses on every open, batches tab activation, and memoizes section/search queries.
- **Faster PDF viewing and scrolling:** PDF page tile uploads now run concurrently in a single GPUIX batch with a microtask mount fast-path, scroll updates are batched, preview requests track page changes rather than pixel offsets, and academic hover highlights use O(1) selectors.
- **Find Full Text in group libraries:** it saves only into groups whose files you may edit, and it uses open-access sources there. Institutional access is now used for My Library only, as configured.
- **Faster table, imports and exports:** resizing or moving a column no longer rebuilds every cell, exports read tags and attachments in one query each, the EndNote, MODS and Zotero RDF readers use less memory, and references copy in several formats faster.
- **Less memory in the reader:** an inactive tab gives back its page bitmaps and previews, and documents opened for figure previews close when idle.
- **Browser connector helper:** one upload can be at most 512 MiB, and at most 1 GiB is held at once.
- **Plugins:** the manifest is checked more strictly (locale tags and folders are plain names, and `mcp.tools` needs `mcp.expose`), `fs.make-dir` without `parents` no longer creates parents, and memory, time spent sleeping and console output are limited per plugin.
- **Maintenance scripts:** `reindex` and `mcp-smoke` need the library's path on the command line.

### Fixed

- **Syncing `itemType` changes back to Zotero:** changing a regular item's type (such as `blogPost` → `webpage`) no longer fails to write to `zotero.sqlite`; base fields remap cleanly across types (e.g. `blogTitle` → `websiteTitle`), stale fields and invalid creator types are cleaned up before updating `itemTypeID`, and structural conversions to/from notes or attachments remain safely rejected.
- **PDF hover cards and annotation popups clipping under adjacent pages:** citation/figure hover cards and annotation editor popups are now hoisted into deferred `<anchored>` overlays rendered above all pages, with smart flipping and viewport edge clamping.
- **Notes lost the last edit when switching notes:** the Markdown and native note editors now save the last edit to the note it was typed in, keep focus when the pane reloads after a save, and stay open when a save fails.
- **The ink eraser duplicated strokes:** strokes the eraser does not touch are no longer copied on every mouse move.
- **Citations inside Word footnotes and endnotes:** the Word add-in now sees the citation the cursor is in inside a note, and a citation inserted there goes after it, instead of inside it.
- **Replacing a PDF:** the old file is no longer put back when only the temporary backup could not be removed.
- **Sync with Zotero:** items and collections that share a key across libraries keep their own parents, annotations deleted in Zotero are removed here, a write that fails after erasing an attachment keeps its folder, and switching sync mode waits for a running download.
- **Editing through the API:** tags given as plain strings keep the item's tags, renaming and moving a collection at once is all or nothing, attachment fields update the attachment record, and an annotation id of another attachment is refused.
- **Search:** the text of a trashed attachment no longer matches its parent item, and highlights in results sit on the words they match.
- **Imports and exports:** nested collections, collections that contain themselves, Zotero RDF volume and issue numbers, single-library RDF exports, encrypted Mendeley libraries, Mendeley documents in many folders and BibTeX institutions with accents all come through correctly.
- **Citations in Word:** a missing source no longer stops a refresh, removing the last citation clears the bibliography, merging keeps each locator, changing the field type converts existing citations, very large documents keep their citation order, a failed style change can be retried, and a ribbon button acts in the window it was clicked in.
- **Citation styles:** style and locale downloads fail after 60 seconds instead of waiting for ever, and custom citations keep a closing brace.
- **Uninstalling:** the Word add-in's script copes with a missing folder, and the Windows uninstaller keeps an unreadable library setting and the attachments of a library stored in the settings folder.
- **Selecting in the list:** Shift ranges and Select All finish across pages that are still loading and across a refresh, and a later selection wins.
- **Editing in the item pane:** text being typed in the title, abstract, a plain field, an author's name or the year is saved to its own item when the selection moves on (a click, or Open in Zinc from Word or the browser), and a value that a failed save reset can be typed again.
- **Rows that ignored clicks:** rows of a list that was reordered or refreshed, such as the first rows after saving an edit, could stop responding to clicks.
- **Selected items and buttons:** a selected card takes Ctrl+click, double click and drags, the colour swatches in Settings respond, and an author's Remove, Move and Add buttons work.
- **Dates as text:** a date such as "Spring 2020" is shown and edited as text instead of only its year.
- **The item pane after changes elsewhere:** it shows what a sync or an edit made elsewhere in the app changed, and a field saves only what was typed, so an old value is not written back.
- **Typed names and keys:** a citation key or an attachment's name being typed is saved when the selection moves on.
- **Saved searches:** editing the search that is on show updates its results.
- **Keyboard:** F6 and Shift+F6 into the list give it the arrow keys.
- **Read-only groups:** Add from URL is no longer offered there.
- **Item details in the list:** there is one separator between details, not two.
- **Copy and paste:** Copy DOI and Copy bibliography work and report failures, and the clipboard works on macOS and Linux.
- **Dragging:** releasing outside the window, or dragging to another app, no longer files items into a collection or leaves a column following the pointer.
- **Shortcuts, emoji and fonts:** a shortcut that does not apply passes to the next action on the same keys, clipped text does not split emoji, and the system font is right on macOS and Linux.
- **macOS and Linux:** open file, open link and reveal use the system's own opener, and Windows-only installers say that they are.
- **Find Full Text, translation and references:** a file that cannot be written fails instead of waiting, a broken translation worker recovers, self-refreshing pages end, and DOIs containing `?` or `#` resolve.
- **Sign-in browser:** it is not closed under a page load or sign-in that just started, and PDF capture stays on while a sign-in window needs it.
- **Reader:** highlights across pages use each page's size, rotated or edited PDFs get a new structure, a late result of a replaced document is ignored, the document worker recovers from a crash, malformed entities and empty note positions are tolerated, and a drag whose window closes no longer waits for ever.
- **Reader and note saves in the browser:** saves and deletes go out in order, a failed save is retried without bringing back what you deleted, large last-second saves are sent, and citation lookups work in the extension.
- **Browser connector:** a failed page save can be retried, the helper copes with a full pipe, and it does not close the library under a running full-text job.
- **Plugins:** dialogs receive their mount call, a stuck plugin can be stopped and uninstalled, uninstall hooks run once, long downloads keep going while data arrives, toasts and colours go when the plugin stops, clearing a nested option works, and the host stays responsive while plugins compile.
- **Plugin settings and secrets:** writes of several values are checked before any is made, cleared settings are forgotten, and the secrets store keeps the key it has.

### Security

Plugins are experimental and off by default. If you use them, or the browser extension's library page, update.

- **Plugin web views are sandboxed:** plugin pages run in an isolated frame that can load only the plugin's allowed https hosts. Plugins: messaging now also needs `sandbox.scripts`, pages have no storage, and IP and local entries in `allow-hosts` are ignored.
- **Plugin library calls check their keys:** a malformed key or id is refused with `invalid-argument`.
- **Plugin network rules:** one rule now covers `net`, `translate.web` and the risk shown at install. Plugins: `*` is https only, a private destination needs its exact host and port, a public name that resolves to a private address is refused (list intranet hosts by IP, or by a `.local` or `.internal` name), `translate.web` reaches public hosts only, and Zinc's and Zotero's own ports are always refused.
- **Malformed plugin interfaces are contained:** bad drawing or interface data from a plugin can no longer freeze or close Zinc.
- **The browser library page accepts only the requests it needs:** the extension's bridge refuses everything else, including file storage and Find Full Text settings.
- **Files and links:** opening a file that the operating system would run or install asks first on macOS and Linux too, and file names from imports and exported annotations stay inside their folder.
- **Plugins:** file, locale and package paths and per-plugin limits are enforced more tightly, and secure random numbers come from the operating system.
- **Word add-in popup and browser note page:** each accepts only its own page or origin, and the popup's developer tools are off by default.
- **Downloads and updates:** an update download cannot exceed the size in its signed manifest.
- **Temporary files:** print files and the reader's cache are private to the user on shared systems.
- **Local API:** an unexpected failure does not repeat internal details to the caller.
- **Builds:** workflows run with read-only tokens and pinned actions, and release uploads run in separate jobs.

## [0.2.6] - 2026-11-21

Fixes the packaged plugin startup crash, Word citation search on older Windows SQLite builds, PDF reader page-jump crashes, and macOS/Linux system appearance tracking, and introduces an always-available application menubar (native `NSMenu` on macOS, compact top row on Windows and Linux).

### Changed

- **Application menubar:** the File / Edit / View / Go / Tools / Help menubar is now always available (not only when plugins are enabled) — rendered natively in the macOS system menu bar on macOS, and on its own compact top row above the tab strip on Windows and Linux.

### Fixed

- **macOS system appearance tracking (#5, @alberti42):** when Settings > Appearance is set to System on macOS, the app now tracks the OS light/dark preference and live theme switches (contributed by Andrea Alberti, @alberti42).
- **Linux system appearance tracking (#6, @alberti42):** when Settings > Appearance is set to System on Linux, the app now tracks the desktop portal `color-scheme` preference in GNOME/KDE (contributed by Andrea Alberti, @alberti42).
- **Packaged app crashed on startup with plugins enabled:** enabling WASM plugins in Settings caused packaged builds on macOS and Windows to exit immediately with an `ENOENT` error scanning `/$bunfs/root/plugin-host/src/imports` (#2, #4). Plugin handlers are now bundled statically, packaged `zhw` signing/lookup is hardened, and plugin startup failures disable plugins cleanly instead of crashing the app.
- **Word citation search by author or title failed on older Windows SQLite builds:** on Windows builds where `winsqlite3.dll` lacks FTS5, searching by author or title in the Word add-in failed with `no such module: fts5` (#3). The add-in now detects missing FTS5 and falls back to a ranked search across titles, all authors (including co-authors), publication, abstract, DOI, and tags.
- **PDF reader crashed when jumping from bibliography to in-text citation:** rapid page jumps could upload a tile to an image element that had already unmounted (`Unknown element id`, #1). Image pixel uploads now guard against mount/unmount races cleanly.

### Contributors
- **Andrea Alberti (@alberti42):** macOS and Linux system appearance tracking (#5, #6), `CHANGELOG.md` (#7), and Conventional Commits CI checks (#8).

## [0.2.5] - 2026-11-21

The attachment preview in the item pane now shows readable pages.

### Added

- **Attachment preview fits the pane's width:** the PDF preview at the top of the item pane's Attachments section shows pages as wide as the pane, instead of small thumbnails. In a wide pane (for example the item pane docked along the bottom of the window) a page is shown at up to 100% size, centred. The preview stays shorter than the pane, so you can still scroll past it. To go back to small thumbnails, turn off Settings > Reader > Fit attachment preview to width.

## [0.2.4] - 2026-11-19

Word no longer freezes on documents with certain tracked changes.

### Fixed

- **Word froze when inserting a citation:** in some documents with Track Changes, Word's list of tracked changes repeats endlessly (for example, tracked language changes in the bibliography). The refresh after inserting a citation read that list and never finished, so Word stopped responding. The same happened when inserting or editing the bibliography, editing or deleting a citation, changing the citation style, or clicking Refresh. Zinc now reads only as many tracked changes as Word reports, skips any it cannot return, and stops after a few seconds per citation.

Close Word before you install, so the add-in can be replaced.

What's new in 0.2.3: [installing plugins from Settings and single-file plugins](https://github.com/ABorakati/zinc/releases/tag/v0.2.3).

## [0.2.3] - 2026-11-19

Install plugins from Settings, and plugins as a single .wasm file.

### Added

- **Install plugins from Settings:** Settings > Plugins > **Install a plugin** > **Install from file...** installs or updates a plugin. Before any of its code runs you see what it asks for, grouped by risk, with the plugin's reason for each permission. High-risk permissions start unticked, and anything you untick is refused. Plugins must be turned on first (Enable plugins, then restart Zinc).
- **Manage installed plugins:** each plugin in Settings > Plugins has a switch to turn it off and on, a **Remove** button (it asks first, then deletes the plugin with its settings and data; your library is not touched), and **Review permissions...** when an update asks for more.
- **Single-file plugins:** a plugin can now be one `.wasm` file with its manifest and strings inside, as well as a `.zplugin`. Both install the same way and run the same code.
- **Docs:** new user-guide pages for [Layouts](https://aborakati.github.io/zinc/user-guide/layouts/) and [Plugins](https://aborakati.github.io/zinc/user-guide/plugins/), and the agent skills for plugin authors (`zinc-plugin-create`, `zinc-plugin-port`) as downloads on the [website](https://aborakati.github.io/zinc/developer-guide/wasm-plugins/agent-skills/). The skills now cover tools for AI agents (MCP) and can scaffold one.

Plugins are still experimental and off by default.

## [0.2.2] - 2026-11-19

Switches and checkboxes work again.

### Fixed

- **Switches and checkboxes ignored clicks:** clicking a switch (for example Settings > Plugins > Enable plugins, or Settings > System > Check automatically) or a checkbox did nothing. They now turn on and off with the mouse. Turning plugins on still takes effect the next time Zinc starts.
- **Import from PubMed (.nbib) files:** an empty author line no longer adds an author with an empty last name.

## [0.2.1] - 2026-11-19

Clearer dragging when you customize the layout.

### Fixed

- **Dragging panes in Edit layout:** the grip at the left of each pane's header is now a proper handle that drags the pane (in 0.2.0 it was a small icon that did nothing; only the header text could be dragged). Headers are a little taller in edit mode, and show a grab cursor.
- **You can see that a drag has started:** the grip, tab or section title you press is highlighted at once; while you drag, the pane you are moving fades, every place it can go is outlined, and the place under the pointer says what will happen ("Place below My Library", "Stack with Item details as a tab", "Return to the item pane").

## [0.2.0] - 2026-11-19

Arrange the library the way you like, a much faster Word add-in, and a first look at plugins.

### Added

- **Customizable layout:** choose how the library is arranged in Settings > Appearance > Layout: **Standard** (sidebar, item list and item details side by side), **Stacked** (item details below the list, for narrow or portrait screens) or **Triage** (a wide list with Tags and Collections beside it).
- **Edit layout:** Settings > Appearance > Layout > Customize… (or Tools > Edit layout) shows a header on every pane. Drag a pane by its header to put it beside, above or below another pane, or onto another pane to stack the two as tabs. Use its ⋯ menu to move, stack or hide it, and Undo from the notice if you change your mind. Press Done or Escape to finish; Reset layout returns to your chosen default. Outside edit mode the window looks as before.
- **Item pane sections as panes:** drag a section's title (Details, Abstract, Notes, Files, Collections, Tags, Related) out of the item pane to give it a pane of its own, for example Tags beside the list while you sort. It follows the selected item. Drag it back, or use Settings > Appearance > Sidebars > Return to item pane.
- **Keyboard:** F6 and Shift+F6 move between panes; the dividers between panes can be focused with Tab and moved with the arrow keys (Shift for bigger steps).
- **Plugins (preview, off by default):** Zinc can run plugins compiled to WebAssembly in a sandbox, with item pane sections, side panels, tabs, menu entries and toolbar buttons. Turn them on in Settings > Plugins > Enable plugins (experimental); it takes effect the next time Zinc starts. The developer guide explains how to write one.

### Fixed

- **Word add-in no longer slows Word down:** clicking a citation could hang Word for a long time on large documents or documents under review (Track Changes). The add-in now reads only what it needs, refreshes all citations in one pass, and reads tracked changes per citation instead of for the whole document. In a test document with about 1,000 citations, clicking a citation went from about 20 seconds to a tenth of a second, and reading all citations from 17-40 seconds to 6-9.
- **Citations refresh cleanly with Track Changes on:** refreshing no longer leaves tracked deletions inside citation fields, which could make Word show a field's code after accepting changes.

## [0.1.18] - 2026-11-17

Scrollbars you can really drag, a page preview of the selected PDF, and a faster macOS build.

### Added

- **PDF page preview in the item pane:** the selected item's PDF pages appear as thumbnails in a strip above its attachments. Scroll through them; double-click a page to open the PDF in the reader at that page. It shows without starting the full reader, and moving quickly through the list with the arrow keys only loads the item you stop on. Very large PDFs (over about 30 MB) show a "Show preview" button instead.
- **Verifiable downloads:** the files built on GitHub (Linux AppImage, macOS disk image and app zip, Zinc Connector zips, browser edition zip) now come with GitHub build attestations: `gh attestation verify <file> -R ABorakati/zinc` shows the workflow and commit that built it. The Windows installer is built outside GitHub and has none; its SHA-256 is in the `.json` beside it.
- **macOS:** the app is now the ahead-of-time compiled build, as on Windows, which starts faster. (Linux keeps the current build for now: the faster one does not run on machines without a graphics driver.)

### Fixed

- **Scrollbars can be dragged:** in the item list (List and Classic views), in the PDF reader and in the new page preview. Press the scrollbar thumb and drag, or press elsewhere on the scrollbar to jump there. (0.1.17's fix did not reach the real cause: the scrollbar drawn by the app's graphics layer never took the mouse.)

## [0.1.17] - 2026-11-17

Scrollbars you can drag: the item list's again, and the PDF reader now has one.

### Fixed

- **Item list scrollbar:** pressing the scrollbar thumb could go to the item row underneath it instead, so the scrollbar would not drag (a long drag could start dragging the item instead). The rows now stop just short of the scrollbar, in both the List and the Classic view.
- **PDF reader scrollbar:** the page area had no scrollbar. It now has one you can drag, and one for scrolling sideways when you zoom in.

Also in this release, if you are coming from 0.1.15: everything in 0.1.16 (Zotero's keyboard shortcuts, changing any shortcut in Settings > Shortcuts, arrow keys in the sidebar and after clicking an item, Zotero's reader keys).

## [0.1.16] - 2026-11-17

Zotero's keyboard shortcuts, and you can change any of them.

### Added

- **Zotero's shortcuts in the library:** `Ctrl+Shift+O` new note, `Ctrl+Shift+I` Import, `Ctrl+Shift+Alt+I` Import from Clipboard, `Ctrl+Shift+K` or `Ctrl+F` quick search, `Ctrl+Shift+T` show or hide the tag selector, `Ctrl+Shift+L` focus the sidebar. Tabs: `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PageDown` / `Ctrl+PageUp`, `Ctrl+1` to `Ctrl+9`.
- **Coloured tags from the keyboard:** in the item list, `1` to `9` add the tag coloured at that position to the selected items, or remove it when they all have it.
- **Arrow keys in the sidebar:** Up / Down move through My Library, the views, saved searches and collections; Left / Right collapse and expand collections; Home / End; `F2` renames a collection or saved search, `Delete` deletes it.
- **Change any shortcut** in Settings > Shortcuts: Change, then press the new keys. Remove and Reset undo it. If the keys belong to another command, they move over and you are told which. The menus and the Keyboard Shortcuts list (`Ctrl+/`) show your keys.
- **Reader:** Zotero's annotation keys (`Alt+1`/`2`/`3` highlight, underline, note; `Alt+6`/`7` draw, eraser; `Alt+8` next colour; `1`–`8` pick a colour; `Ctrl+Alt+1`/`2` highlight or underline the selected text; `Delete` removes the selected annotation), `Ctrl+Alt+G` page box, `Alt+Up` / `Alt+Down` previous / next page, and `Alt+Right` forward, with a new Forward button.

### Changed

To match Zotero:

- **`Ctrl+Shift+I` is now Import.** Add Item by Identifier has no shortcut by default; give it one in Settings > Shortcuts.
- **`Delete` in a collection** removes the items from that collection; they stay in your library. **`Shift+Delete`** moves items to the Trash without asking (it used to delete them permanently; that is still `Delete` in the Trash).

### Fixed

- **Arrow keys after clicking an item:** clicking an item did not give the item list the keyboard, so Up / Down did nothing until you pressed Tab.

## [0.1.15] - 2026-11-17

"Open in Zinc" from Word opens the item's PDF or snapshot, or shows the item in your library.

### Fixed

- **Open in Zinc in the Word sidebar** now opens the cited item's PDF in Zinc's reader (else its EPUB, else its web snapshot). An item with no file is shown in the library instead: selected and scrolled into view. When it is not in the collection or search you are looking at, Zinc switches to My Library and clears the search first. Before, Zinc only came to the front.

## [0.1.14] - 2026-11-17

"Open in Zinc" from Word brings Zinc to the front again.

### Changed

- **Download page:** how to get past the unsigned-app warnings on Windows (SmartScreen: More info, then Run anyway) and macOS (right-click, Open; on macOS 15 and later, System Settings > Privacy & Security > Open Anyway).

### Fixed

- **Open in Zinc in the Word sidebar** seemed to do nothing. Zinc did select the item, but its window stayed behind Word: the add-in looked for the window of the older app. It now finds the current one and brings it forward.

## [0.1.13] - 2026-11-16

Choose what the sidebars show, and in which order.

### Added

- **Settings > Appearance > Sidebars.** Show, hide and reorder the left sidebar's groups (Library, Saved Searches, Collections, Group Libraries, Tags) and the item pane's sections (Details, Abstract, Notes, Files, Collections, Tags, Related). The item pane's tabs follow the same order. Tags stays at the bottom of the left sidebar, and at least one part stays shown on each side. **Reset** restores the default.

### Changed

- **Saved Searches** is a group of its own in the left sidebar. It used to show only while Library was open.

### Fixed

- **Double-clicking an attachment under an opened item** sometimes did nothing: a refresh of the list turned the attachment rows into placeholders for a moment. They now stay put, and two quick clicks on the same row always open it.
- **After a self-update** the new version could keep using the previous version's PDF library, translators and reader pages until it was restarted (it inherited their paths from the old process). It now uses its own.

## [0.1.12] - 2026-11-16

Attachments and notes open under their item, as in Zotero, and the item list's toolbars fit narrow windows.

### Added

- **Attachments under each item.** Items with attachments or notes have a twisty in both the List and the Classic view. Open it to see every attachment and note as an indented row. Double-click a row (or press Enter) to open it; click it to show it in the item pane. Right opens an item and Left closes it; + opens every item on screen and - closes them all.

### Changed

- **Sidebar.** The selected row's outline is the same thickness all round (it was thicker at the rounded corners), and the section headers show their grey band only when you point at them.
- **Narrow windows.** The search box keeps its room: the List/Classic switch, then Add, show icons only when the list is narrow. The Group/Sort bar drops its labels to icons and shortens long sort names instead of running past the edge. The item pane's buttons keep a gap between wrapped rows.

## [0.1.11] - 2026-11-16

Zinc now updates itself, on Windows, Linux and macOS, and the browser connector tells you when a new version is out.

### Added

- **Automatic updates.** From this version on, Zinc checks this repository for a newer release, verifies its signature and offers to install it (Settings > System > Updates). Versions before 0.1.11 cannot do this, so install this one by hand once.
- **Connector update notice.** An unpacked install of the Zinc Connector checks once a day and tells you when a newer version is released.

Everything else is as in 0.1.10: the Linux AppImage and macOS app, your library in a browser tab with editing, and the fixes listed there.

## [0.1.10] - 2026-11-16

Zinc for Linux and macOS, and your library in a browser tab through the Zinc Connector.

### Added

- **Linux and macOS.** `Zinc-0.1.10-x86_64.AppImage` for Linux (x64) and `Zinc-0.1.10-arm64.dmg` for macOS (Apple Silicon) are attached to this release. Snapshots, EPUBs, the note editor and printing work on both. On Linux they need GTK 4 and WebKitGTK 6. The Word add-in, the browser connector and institution sign-in for Find Full Text are Windows only for now.
- **Your library in the browser.** In the Zinc Connector, **Open Zinc library** (toolbar menu or right-click) opens the full app in a browser tab. You can read PDFs, EPUBs and snapshots there, and edit items, collections, tags and notes. The changes go straight into the library Zinc uses on this computer.
- **Save popup.** It shows what is being saved, under the toolbar button, with Remove, Cancel and Open item.
- **Reading view.** The **Aa** panel previews fonts and themes, with Literata, the system font, or your own fonts.

### Fixed

- **Open Zinc library** in the connector's right-click menu did nothing. It works now, also after the browser has put the extension to sleep.
- The save popup no longer spins for about 6 seconds on pages where there is nothing to save.
- Zinc no longer starts the institution sign-in browser at launch. That saves about 400 MB of memory until you use Find Full Text.
- **Report a problem**: the GitHub issue link is a real link, and **File an issue** copies the report and opens a new issue.

## [0.1.9] - 2026-11-10

Calmer sidebar headers: the section bands from 0.1.8 are now a faded grey, and they line up with the selected row.

### Changed

- **Sidebar section headers are grey, not blue.** Library, Saved Searches, Collections, Group Libraries and Tags each sit on a faded grey band with grey labels, in light and dark mode.
- **The bands line up with the selected row.** A band now has the same left and right edges and the same rounded corners as the highlighted row under it. In the Tags pane, the header and the filter box line up the same way.

## [0.1.8] - 2026-11-10

Easier-to-scan sidebar: each section now has its own coloured header.

### Changed

- **Sidebar section headers stand out.** Library, Saved Searches, Collections, Group Libraries and Tags each sit on a band in a light tint of your accent colour, so the sections no longer blend into their rows. The band follows the accent scheme you choose in Settings, in light and dark mode.
- **The tag filter looks like a text field.** It is now a white (dark grey in dark mode) box with a border and a search icon, instead of a beige box that matched the sidebar.

## [0.1.7] - 2026-11-09

Fixes web snapshots disappearing after minimising, restoring or resizing the window.

### Fixed

- **A web snapshot stayed hidden behind the window after minimise/restore or a resize**, leaving the tab showing "Opening…". Since 0.1.6 the snapshot's web view is no longer owned by the app window (which fixed the freezes), so Zinc raises it over the window itself; Windows refused the plain request to raise it, and now Zinc uses one that Windows allows.

## [0.1.6] - 2026-11-09

Fixes a freeze when opening web snapshots or closing the app, and makes long menus easier to use.

### Changed

- **Long menus are compact and scroll.** Add to collection and other long lists use smaller rows and are capped in height (submenus 420 px, long lists 520 px), every level scrolls including submenus, and very long names end in an ellipsis instead of widening the menu.

### Fixed

- **Opening a web snapshot, or closing the app with one open, could freeze Zinc for several seconds** (Windows showed "Not responding"). The snapshot's web view window was owned by the app window across two threads, and the two could wait on each other. The web view is no longer owned by the app window; Zinc keeps it above the app window and hides it while the app is minimised itself.

## [0.1.5] - 2026-11-09

Better collection menus and more ways to group the item list.

### Changed

- **Add to collection** shows your collections as a tree, like the sidebar: a collection with subcollections opens a submenu that starts with the collection itself, pinned collections come first, and each collection has its sidebar icon and colour. For a single item, the collections it is already in are ticked. No more long "A / B / C" paths.
- **Show in collection…** lists collection names, with the parent path only when two share a name.
- **Group by** has six more options: First author, Date added and Date modified (by month, newest first), Has PDF, Language and Publisher. First author and Has PDF are also new sort options.

## [0.1.4] - 2026-11-09

Safety and security fixes from two independent code reviews, faster Word refreshes, and a faster browser connector.

### Changed

- **Word refreshes.** In author-date styles such as APA, a refresh after an edit now takes tens to a few hundred milliseconds instead of 0.6–3.4 s. The citation engine is kept per document and only the changed citations are reformatted.
- **Browser connector.** A large PDF no longer holds up other saves: a second save during a 20 MB upload answers in 16–32 ms (was 200–400 ms), and the PDF itself saves 2–4× faster. An item's attachments upload side by side. Translators come from your local copy instead of zotero.org, and the connection check no longer writes to disk on every page load.
- Retry when part of a list fails to load; keyboard-usable controls with a focus ring; clearer item-pane labels; read-only group libraries are locked throughout, including the PDF reader; "Add note from annotations" works on the first PDF; search and suggestions follow the selected library.
- Tag selection is now one tag at a time (selecting several only ever filtered by the first).

### Fixed

- Local Zotero sync never sends changes after a failed fetch and does not overwrite items Zotero changed in the meantime. A deletion from another device keeps child notes you have not synced yet. Items that fail to apply are retried.
- zotero.org sync stays linked to one account; switching accounts is an explicit step in Settings. Changed attachment files sync, with a conflict copy when both sides changed.
- Importing from Zotero builds the new library first and only then replaces the old one, and the search index is rebuilt.
- Tags, related items, PDF edits, file moves and duplicate merges respect group libraries and their permissions. Deleting PDF pages and moving their annotations is one operation that can be undone if it fails.
- Word: merging adjacent citations keeps page numbers; split and convert undo themselves on failure; editing a hand-edited citation asks first; group-library citations keep their links.

### Security

- Web pages can no longer call the connector, Word integration or Better BibTeX endpoints on port 23119. Better BibTeX actions that change things need a POST request, and auto-export can only write bibliography files.
- Files saved from the web never keep a program extension, and Zinc asks before opening a program file.
- Imports only copy files from the import's own folder.
- The Word add-in's sidebar can only show its own pages and cannot change the launcher; Word integration sessions time out.

## [0.1.3] - 2026-11-09

Zotero Next is now **Zinc**.

**Upgrading from 0.1.x:**

Run `Zinc-Setup-*.exe`. It upgrades Zotero Next in place: your library, settings, data folders, Word add-in and connector stay where they are, and the old "Zotero Next" shortcuts are replaced by "Zinc" ones. There is no library migration in this release. Close Word first so the add-in can be replaced. The installer is not code-signed, so Windows SmartScreen may ask you to confirm.

The MCP server keeps its id `zotero-next`, so existing MCP client configurations keep working.

### Changed

- **New name.** Zotero is a trademark of the Corporation for Digital Scholarship, so the app has a name of its own. Zn is zinc's chemical symbol, and ZN was already the project's short name. The window titles, Word ribbon and sidebar, browser connector ("Save to Zinc"), installer and messages all say Zinc.
- **New icon.** The red tile now reads Zn.
- **Licence.** Zinc is licensed under the GNU AGPL-3.0 or later, the same licence as Zotero.
- **Side project, no warranty.** Zinc is a personal side project with no warranty and no promise of maintenance. Keep backups of your library. See CONTRIBUTING.md.

Installers and browser zips from this release on are named `Zinc-Setup-*` and `Zinc-Web-*`.

## [0.1.2] - 2026-11-09

Group libraries, and a browser edition of the app.

**Upgrade note:**

The first start migrates your library to the new format (migration 4). The migration only adds data: it adds a `libraries` table and a library column, and your existing items stay in My Library. The app backs up the library first, as before. Earlier versions cannot open the library after this.

If you use the MCP server, restart it after upgrading so it runs the new code.

### Added

- **Group libraries.** Your zotero.org groups appear under My Library in the sidebar, each with its own collections. Items, tags, search, the item pane and the add actions work in the selected group. Groups where you can only read are locked for editing.
- **Group sync through zotero.org.** Each group is pulled and pushed separately, with the group's own permissions and file settings. Read-only groups are never pushed. Settings shows a sync status row for each group. A group you leave is hidden, and its data is kept.
- **Browser edition.** `ZoteroNext-Web-v0.1.2.zip` runs the app in a browser on Linux, macOS or Windows, with the PDF reader, layout analysis and the reading view. It installs as an app (PWA) and works offline. See `README.txt` in the zip.

## [0.1.1] - 2026-11-07

Word add-in fixes on top of 0.1.0. The app itself is unchanged.

### Changed

- **The sidebar and the citation popup follow Word's Office theme** (Colorful/White, Dark Gray, Black, or "Use system setting") instead of the Windows app mode, with Office's own neutral greys. Switching the theme in Word updates them within 2 seconds.

### Fixed

- **Word sidebar and agent server start again.** In 0.1.0 the sidebar stayed blank and the add-in's MCP tools failed with `0x8007139F`, because the citation popup's WebView2 used a different DPI mode from the sidebar and the agent page. Each DPI mode now gets its own WebView2 environment.

## [0.1.0] - 2026-11-07

First release of Zotero Next: a native Windows reference manager that reads and writes your Zotero library.

**Upgrading the library:**

The first start upgrades the library database to schema v3 (it adds the search index). A backup named `library.backup-v2-to-v3-<time>.sqlite` is written next to the library first. Older builds of Zotero Next refuse a v3 library, so update every copy of the app.

**Known limits:**

- Windows 10/11 x64 only.
- No group libraries, no Zotero plugins, no LibreOffice or Google Docs integration.
- Real-world institution sign-in flows are new: report any that fail with the app's **Report a problem** command.

### Added

- Native interface (GPUI), compiled ahead of time with Bun: the window is on screen in about 0.5 s and the library is ready in about 0.7 s, against 1.8 s and 16 s for Zotero 10 on the same library (see the README benchmarks).
- Fast search: toolbar search uses a trigram index (library schema v3), so most searches take a few milliseconds.
- Native PDF reader with annotations, a reflowed reading view with figure, table and reference cards.
- Sync with a local Zotero, or with zotero.org (optionally without attachments).
- Better BibTeX, ZotMoov-style file handling, Zotero's own translators and lookup engines, built in.
- Word add-in with a sidebar and an MCP server for agents; MCP server for the library.
- Drag items out of the window into Word, a browser or an email to drop a formatted reference (Shift for an in-text citation).
- Institution sign-in window (OpenAthens, Shibboleth, library proxy) for Find Full Text; a sign-in from the earlier Electrobun build is carried over.
- Browser connector (native messaging) included in the installer.

[unreleased]: https://github.com/ABorakati/zinc/compare/v0.10.4...HEAD
[0.10.4]: https://github.com/ABorakati/zinc/compare/v0.10.3...v0.10.4
[0.10.3]: https://github.com/ABorakati/zinc/compare/v0.10.2...v0.10.3
[0.10.2]: https://github.com/ABorakati/zinc/compare/v0.10.1...v0.10.2
[0.10.1]: https://github.com/ABorakati/zinc/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/ABorakati/zinc/compare/v0.9.7...v0.10.0
[0.9.7]: https://github.com/ABorakati/zinc/compare/v0.9.6...v0.9.7
[0.9.6]: https://github.com/ABorakati/zinc/compare/v0.9.5...v0.9.6
[0.9.5]: https://github.com/ABorakati/zinc/compare/v0.9.4...v0.9.5
[0.9.4]: https://github.com/ABorakati/zinc/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/ABorakati/zinc/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/ABorakati/zinc/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/ABorakati/zinc/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/ABorakati/zinc/compare/v0.8.1...v0.9.0
[0.8.1]: https://github.com/ABorakati/zinc/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/ABorakati/zinc/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/ABorakati/zinc/compare/v0.6.5...v0.7.0
[0.6.5]: https://github.com/ABorakati/zinc/compare/v0.6.0...v0.6.5
[0.6.0]: https://github.com/ABorakati/zinc/compare/v0.5.5...v0.6.0
[0.5.5]: https://github.com/ABorakati/zinc/compare/v0.5.4...v0.5.5
[0.5.4]: https://github.com/ABorakati/zinc/compare/v0.5.3...v0.5.4
[0.5.3]: https://github.com/ABorakati/zinc/compare/v0.5.2...v0.5.3
[0.5.2]: https://github.com/ABorakati/zinc/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/ABorakati/zinc/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/ABorakati/zinc/compare/v0.4.11...v0.5.0
[0.4.11]: https://github.com/ABorakati/zinc/compare/v0.4.10...v0.4.11
[0.4.10]: https://github.com/ABorakati/zinc/compare/v0.4.9...v0.4.10
[0.4.9]: https://github.com/ABorakati/zinc/compare/v0.4.8...v0.4.9
[0.4.8]: https://github.com/ABorakati/zinc/compare/v0.4.7...v0.4.8
[0.4.7]: https://github.com/ABorakati/zinc/compare/v0.4.6...v0.4.7
[0.4.6]: https://github.com/ABorakati/zinc/compare/v0.4.5...v0.4.6
[0.4.5]: https://github.com/ABorakati/zinc/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/ABorakati/zinc/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/ABorakati/zinc/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/ABorakati/zinc/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/ABorakati/zinc/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/ABorakati/zinc/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/ABorakati/zinc/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/ABorakati/zinc/compare/v0.2.8.1...v0.3.0
[0.2.8.1]: https://github.com/ABorakati/zinc/compare/v0.2.8...v0.2.8.1
[0.2.8]: https://github.com/ABorakati/zinc/compare/v0.2.7.1...v0.2.8
[0.2.7.1]: https://github.com/ABorakati/zinc/compare/v0.2.7...v0.2.7.1
[0.2.7]: https://github.com/ABorakati/zinc/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/ABorakati/zinc/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/ABorakati/zinc/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/ABorakati/zinc/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/ABorakati/zinc/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/ABorakati/zinc/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/ABorakati/zinc/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/ABorakati/zinc/compare/v0.1.18...v0.2.0
[0.1.18]: https://github.com/ABorakati/zinc/compare/v0.1.17...v0.1.18
[0.1.17]: https://github.com/ABorakati/zinc/compare/v0.1.16...v0.1.17
[0.1.16]: https://github.com/ABorakati/zinc/compare/v0.1.15...v0.1.16
[0.1.15]: https://github.com/ABorakati/zinc/compare/v0.1.14...v0.1.15
[0.1.14]: https://github.com/ABorakati/zinc/compare/v0.1.13...v0.1.14
[0.1.13]: https://github.com/ABorakati/zinc/compare/v0.1.12...v0.1.13
[0.1.12]: https://github.com/ABorakati/zinc/compare/v0.1.11...v0.1.12
[0.1.11]: https://github.com/ABorakati/zinc/compare/v0.1.10...v0.1.11
[0.1.10]: https://github.com/ABorakati/zinc/compare/v0.1.9...v0.1.10
[0.1.9]: https://github.com/ABorakati/zinc/compare/v0.1.8...v0.1.9
[0.1.8]: https://github.com/ABorakati/zinc/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/ABorakati/zinc/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/ABorakati/zinc/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/ABorakati/zinc/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/ABorakati/zinc/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/ABorakati/zinc/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/ABorakati/zinc/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/ABorakati/zinc/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/ABorakati/zinc/releases/tag/v0.1.0
