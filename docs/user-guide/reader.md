# The PDF reader

Click **Open PDF** on an item, or choose **Open** from its menu, to open the PDF in a tab of the main window. The reader draws the pages natively, remembers the page, zoom and rotation of each document, and stores annotations in the library so they are shared with Zotero on [sync](sync.md).

![A PDF open in the reader with two highlights and the annotations sidebar](../screenshots/pdf-reader-annotations-light.png)

## The toolbar

| Control | Action |
|---|---|
| Sidebar button | Show or hide the side panel (see below). |
| Back (`Alt+Left`) | Return to where you were before following a link. |
| Page box | Type a page number to jump to it. |
| Zoom out (`Ctrl+-`), Zoom in (`Ctrl+=`) | Change the zoom. `Ctrl` plus the mouse wheel also zooms. |
| Fit width (`Ctrl+0`), Fit page | Set the zoom to fit the window. |
| Rotate left, Rotate right | Rotate the current page in the PDF file (Zinc asks first). The keys `Ctrl+[` and `Ctrl+]` turn the view and leave the file as it is. |
| Page appearance | Tint the pages (see [Page appearance](#page-appearance)). |
| View menu | Page layout, page commands and Print (see below). |
| Print (`Ctrl+P`) | Print the document. |
| **Find in document** | Search the text of every page, including ligatures and words hyphenated across line breaks. In Arabic and Persian text, the two forms of the same letter match each other, and vowel signs are ignored. The matches drop down under the search box, each shown in its sentence with the match in bold; click one to go there. Step through them with the arrows, `Enter` and `Shift+Enter`, `Up` and `Down`, or `F3` and `Shift+F3`; the list button folds the list away. Closing Find (`Esc` or ×) takes its highlights off the pages, and opening it again brings the last search back. On a narrow window the search box drops down from the Find button. |
| Annotation tools | Highlight, underline, note, ink and eraser (see below). |
| **Read aloud** (`Ctrl+Shift+Space`) | Listen to the document in PDF view or Reading view, with live sentence and word/line highlighting (see [Read Aloud](./read-aloud.md)). |
| **Reading view** | Switch to the reflowed view (see below). |

### Navigation and keyboard shortcuts

| Keys | Action |
|---|---|
| `Page Down`, `Page Up`, `Space`, `Shift+Space` | Scroll by most of a screen. |
| `Home`, `End` | First and last page. |
| `Up`, `Down` | Scroll a little. With horizontal scrolling, move to the next or previous page. |
| `Left`, `Right` | Previous and next page (or pan sideways when the page is wider than the window). |
| `Ctrl+F` | Focus the find box. |
| `Up`, `Down` (in the find box) | Previous and next match. |
| `Esc` (in the find box) | Close Find and take its highlights off the pages. |
| `Ctrl+G`, `Ctrl+Shift+G` | Next and previous match. |
| `F3`, `Shift+F3` | Next and previous match. |
| `Ctrl+=`, `Ctrl+-`, `Ctrl+0` | Zoom in, zoom out, fit width. |
| `Ctrl+]`, `Ctrl+[` | Rotate right and left. Add `Shift` to rotate only the current page. |
| `Ctrl+C` | Copy the selected text. |
| `Ctrl+P` | Print. |
| `Alt+Left`, `Alt+Right` | Go back, and forward again, after following an internal link. |
| `Alt+Down`, `Alt+Up` | Next and previous page. |
| `Ctrl+Alt+G` | Type a page number and press `Enter` (or click the page number in the toolbar). |
| `Esc` | Deselect the annotation, clear the text selection, or close an open card or menu. |

These follow Zotero 7's reader, for the tools Zinc has:

| Keys | Action |
|---|---|
| `Alt+1`, `Alt+2`, `Alt+3` | Highlight, underline and note tools (press again to turn the tool off). |
| `Alt+6`, `Alt+7` | Ink and eraser tools (page view). |
| `S` | Back to the select tool (no drawing tool). |
| `Alt+8` | Next annotation colour (`Alt+4` in the reading view). |
| `1` to `5` | Pick a colour while a tool is active. |
| `Ctrl+Alt+1`, `Ctrl+Alt+2` | Highlight or underline the selected text. |
| `Delete`, `Backspace` | Delete the selected annotation. |

Annotation edits (creating, commenting, recolouring, tagging, erasing, and deleting) support **Global Undo & Redo** (`Ctrl+Z` / `Ctrl+Y`). Zotero's text and area tools, hand tool, select-all annotations and arrow-key moving or resizing of annotations have no counterpart in Zinc yet.

Click an internal link in the PDF (contents, cross-references) to jump within the document, or right-click it to preview the destination without losing your place. Click a web link to open it in your browser, or right-click it to inspect or copy its address.

## The side panel

The tabs of the side panel are icons; hover one for its name. The reader has:

- **Pages**: thumbnails. Click to jump. Select pages and right-click for page commands.
- **Outline**: the PDF's table of contents, when it has one.
- The match list button next to the find box shows the matches in the panel.
- **Annotations**: every annotation in document order (see below).
- **Figures & Tables**, **References** and **Supplementary** (see [Cards for figures, references and citations](#cards-for-figures-references-and-citations)).

Whether the panel is open when a PDF opens is set in **Settings > Reader > Side panel on open** (As I left it, Always open, Always closed).

## Rendering, zoom, and open tabs

- **Hardware-accelerated PDF rendering:** PDF vector paths and text render on your graphics card by default, with automatic CPU fallback for complex transparency masks or unsupported hardware. Toggle it under **Settings > Reader > PDF viewer > Hardware-accelerated PDF rendering**.
- **Crisp high-zoom tiled rendering:** zoomed pages render through a 512×512 viewport tile cache (up to 350% zoom) so text and vector graphics stay sharp without blurry upscaling or large whole-page memory spikes.
- **Instant opening and warm tab switching:** the first visible page renders immediately on open before background document analysis runs, and Zinc keeps visible pages warm across up to 8 recently visited open PDF tabs for instant switching.
- **Photo-preserving Dark Mode:** switching page appearance to **Dark** inverts the page background and text while keeping embedded photographs and figures in their natural colours.

## Page layouts

The **View** menu sets the layout for the current document:

| Group | Choices |
|---|---|
| Scrolling | **Vertical Scrolling**, **Horizontal Scrolling**, **Wrapped Scrolling** |
| Spreads | **No Spreads**, **Odd Spreads** (pages 1-2, 3-4 and so on), **Even Spreads** (page 1 alone, then 2-3, 4-5) |

The View menu also holds the page commands and **Print…**. The defaults for PDFs you open for the first time are under **Settings > Reader** (Default zoom, Page appearance, Side panel on open, Scroll mode, Page spreads). **Restore reader defaults** resets them.

### Rotate, delete, and other page tools

The View menu and the right-click menu of a thumbnail offer **Rotate Page Left**, **Rotate Page Right** and **Delete Page…** (with the page count when several thumbnails are selected). They act on the selected thumbnails, or on the current page when none is selected. These commands change the PDF file itself, as Zotero does, and deleting pages also removes any annotations on them and cannot be undone. A PDF always keeps at least one page.

For **extracting pages**, **splitting**, **merging** or **cropping**, use the `pdf_edit` tool through [MCP for AI agents](mcp.md).

### Scanned pages

A scanned page is a picture of a page, so it has no text to select or search. When a PDF has such pages, a bar under the toolbar says how many and offers **Recognise text**. A download stamp or a page number on a scan does not hide the bar. Close the bar with **×**; the command stays in the toolbar's page menu, and Reading view and Read Aloud also offer it where they find no text.

Before it starts, Zinc says what it will do: it adds the text to the PDF file as an invisible layer, and the pages look the same. The work runs in the background and shows the page it is on. **Cancel**, or a failure, leaves the file exactly as it was. Afterwards you can select, search, highlight and read aloud the text, and library search finds it.

Zinc does not change a file that is signed, read-only, or locked against changes, or a file in a read-only library. It then keeps the text for search and for as long as the PDF stays open.

Windows and macOS recognise text themselves. Linux has no recogniser of its own, so the first run downloads one (PP-OCR, about 31 MB) and then carries on. You can also download or remove it in **Settings > Reader**. It reads Latin-script languages, Greek, Chinese and Japanese. It does not read Cyrillic, Arabic, Hebrew, Korean or Indian scripts.

Old blackletter print, such as German Fraktur, comes out with many mistakes. Windows reads only the languages whose language packs are installed, so add the Chinese or Japanese pack in Windows Settings before you recognise such pages.

### Print

**Print…** (`Ctrl+P`) opens the system print dialog and prints the PDF: the Windows print dialog, the standard macOS print panel, or GTK's print dialog with CUPS on Linux. A message reports how many pages were sent to which printer.

### Open PDFs in another app

Zinc opens PDFs in its own reader. To use another app instead, go to **Settings > Reader > Open PDFs with** and choose **Default app**, the app that your computer uses for PDFs, or **Another app**. **Open PDF**, `Enter` and a double-click then use that app.

- The right-click menu of a paper, and of a PDF below it, always offers the other ways: **Open in Zinc** and **Open in Default App**.
- Search results, links to a page in your notes and **References…** still open in Zinc, because they lead to a place in the PDF. So do `zinc://` links.
- Other apps do not show the highlights and notes that you made in Zinc, until you click **Save to PDF** in the Annotations tab of the reader.
- If the app is not there any more, Zinc says so and opens the PDF itself.
- EPUBs, saved web pages and images are not affected. The setting belongs to this computer and does not sync.

### Page appearance

The palette button in the toolbar tints the pages: **Normal**, **Dark** (embedded photographs and figures keep their natural colours) or **Sepia**, or a custom paper colour. **Settings > Reader > Page appearance** sets the default: **Follow the app theme** (dark pages in dark mode), **Normal**, **Dark** (inverted pages) or **Sepia**.

## Annotations

Annotations are stored in the Zotero reader format, so Zotero and the other Zotero readers see the same ones. When written back into the PDF file, Zinc generates standard embedded appearance streams and smooth curved ink strokes so highlights, notes, and ink look consistent in external PDF viewers (Preview, Acrobat, Chrome, Edge, and others), including encrypted PDFs and digital-signature-preserving saves. Saving into the PDF writes only annotations you added or changed. Stamps, shapes and lines stay as they are. In a read-only library, annotations can be read but not changed.

An annotation you delete from a PDF stays hidden on this computer. **Save to PDF** removes it from the file, so it also disappears in other programs and on your other computers.

### Making annotations

Select text to get a small popup with **Copy**, **Cite Quote** (copies or inserts the highlighted quotation paired with its formatted citation and page number), **Ask AI** (when [AI Chat](ai-chat.md) is turned on; adds the quote and its location to the message box without sending), a row of colour swatches, **Highlight**, **Underline**, and a comment button (a highlight with a comment box ready to type in). [Plugins](plugins.md) that may work with the reader can add their own buttons here, for example to translate the selection or look it up. Or pick a tool in the toolbar first:

| Tool | What it does |
|---|---|
| **Highlight text** | Select text to highlight it. |
| **Underline text** | Select text to underline it. |
| **Add note** | Click on the page to place a sticky note. |
| **Draw ink** | Draw freehand strokes. |
| **Eraser (remove ink)** | Rub over ink to remove the parts it touches. |

Click the tool again to switch it off. While a tool other than the eraser is active, a small colour button appears beside the tools. It opens a palette of eight colours (Yellow, Red, Green, Blue, Purple, Magenta, Orange, Grey) and, for ink, a **Thickness** choice of three pen widths.

Image and text-box annotations made in Zotero are shown and listed. The toolbar here does not yet have tools to create them.

### The annotations panel

The **Annotations** tab lists every annotation with its page, the highlighted text, a comment box and any tags. Click an entry to jump to it, and use the bin icon to delete it. A search box (**Search annotations and comments**) and colour and tag filters narrow the list. The panel shows whether changes are "Saved". **Add note from annotations** adds a child note to the item listing the annotations (only the filtered ones when a filter is active); a file with no parent item cannot get one. Right-click an annotation for **Delete**, and for image annotations **Copy Image** and **Export Image…**.

## Reading view

The **Reading view** button reflows the PDF into a single column of text for comfortable reading, keeping figures and tables in place. The structure comes from analysing the PDF's layout, which takes a moment on first use (a progress message shows). Use the **PDF** button to go back to the pages.

![The reading view, with a table from the paper kept in place](../screenshots/reading-view-table.png)

- **Tables:** many tables with a caption and ruled lines are shown with their rows and columns, but not all. Check numbers against the **PDF** view.
- **Hidden text:** some files hold text that you cannot see, such as white letters on white paper. Reading view, [Read Aloud](read-aloud.md) and [AI Chat](ai-chat.md) leave it out. The text of scanned pages is kept.
- **Long documents:** Reading view shows up to 2,000 pages. For a longer document it says which pages are missing.

In the Reading view you can:

- open **Contents** to jump between headings;
- select text to highlight, underline, add a comment/note, click **Ask AI** (when [AI Chat](ai-chat.md) is turned on, to quote the passage in the sidebar without sending), or click **Read** (**Read from here**) to start Read Aloud from that exact spot;
- click **Annotations** to show the side panel;
- follow citations and figure mentions (hover popups stay out of the way while you scroll, and **Back** returns you afterwards);
- switch freely between **PDF** and **Reading view** — including during Read Aloud — without losing your reading position;
- click **Aa** to change the **Font** (Source Serif 4, Literata, Georgia, Palatino Linotype, Cambria, Inter, System or Verdana, each button shown in its own font; **Custom…** takes any font installed on your computer: type its name or pick it from the matching fonts listed), **Text size**, **Line spacing**, **Text width** and **Theme** (Light, Sepia, Dark, each button painted in that theme's colours). **Reset** restores the defaults.

The same options, and **Open PDFs in the reading view by default**, are in **Settings > Reader** under "Reading view". If no readable text is found (a scanned PDF, for example) the view says so and offers **Recognise text**.

![Reader settings](../screenshots/settings-reader-dark.png)

## Translate text on desktop

Select text in a PDF or Reading View and choose **Translate** to send the selection to Google Translate. Choose a language next to **Copy translation** to translate the same text again. You can select up to 4,500 characters at once.

- **Auto** opens the translation panel and sends each new selection automatically. It starts off. Zinc remembers your choice across papers and restarts. To turn it off, use the switch in the panel.
- **Bilingual** in Reading View shows translations below the original paragraphs. Zinc sends uncached paragraphs in and near the visible area to Google Translate as you scroll. Choose **Bilingual** again to stop. It also stops when you leave Reading View.

Only use these controls for text you are comfortable sharing with Google. Changing the language while either view is active can send the text again. The service may limit requests.

Zinc keeps recent selections and their translations in memory while the reader is open. It saves paragraph translations as plain text in the local `reading-translations-v1` cache so you can reopen a paper without translating those paragraphs again. Translations can contain parts of the original text. They do not change the PDF or sync with your library. Removing this folder while Zinc is closed clears the translations and resets the language and Auto preferences.

## Read Aloud

Press `Ctrl+Shift+Space` or click **Read aloud** in the toolbar to listen to a paper in **either PDF view or Reading view**:

- **Live highlighting & auto-scroll**: shades the current sentence, marks the active word or line, and scrolls along automatically as the voice reads.
- **Seamless view switching**: toggle between **PDF** and **Reading view** mid-session without losing your place.
- **Start anywhere**: click a line while the bar is open, or select text and click **Read from here** (shown as **Read** in the Reading view selection toolbar).
- **Written for scientific papers**: verbalises mathematics, chemical formulas and units naturally, and skips running headers, citation markers and the reference list by default.
- **Built-in free system voices everywhere**: uses your system's native voices on **macOS**, **Linux** (`spd-say` / `espeak-ng`), **Windows** (SAPI), and **Zinc Web** (`speechSynthesis`), plus local **Kokoro** ONNX / OpenAI-compatible servers and cloud providers (**OpenAI**, **Azure Speech**, **Speechify**).

See [Read Aloud](./read-aloud.md) for controls, voice setup, pronunciation rules and settings.

## Cards for figures, references and citations

The reader analyses the paper in the background shortly after it opens and links up what it finds. Mentions are shown as blue links on the page, in both the PDF view and the Reading view.

| Mention | What you get |
|---|---|
| In-text citation (`[3]`, `[3, 5-7]`, or author-year such as "Vaswani et al., 2017") | A reference card: the title, details and abstract when available, with buttons such as **Add to library** (or **Open in library** when it is already there), **Open in browser**, **Open PDF** (when an open-access copy is known), **Show in References** and **Jump to reference**. |
| "Figure 2", "Table 3" | A figure card: a cropped picture of the figure or table, its caption and its page, with a **Go to figure** or **Go to table** button. |
| Mention of supplementary material | A card listing the item's attachments that match, so you can open them. |
| An entry in the bibliography | A card showing where the paper cites it, with the surrounding sentences. A click jumps to the first citation. |
| Any other link inside the PDF (a reference to a theorem, lemma, equation, section or footnote, as LaTeX's `hyperref` makes) | Right-click to open a pinned card onto the page it points to: shown at the size you are reading, scrolled to the destination, with a blue mark at the exact spot and, when the PDF has an outline, the section it falls under. Scroll inside the card to read the rest of the page; scroll past the top or bottom, or click **Show page N**, to add the page before or after (for a theorem or definition that a page break cuts). Click a page or **Go to** to jump, or left-click the link itself to follow it straight away (**Back** returns). Works in both PDF view and Reading view when the PDF has native links. |
| A web link or DOI | Right-click to open a pinned card showing its full address, with **Open** and **Copy**. Left-click to open it directly. |

Hover a citation, figure, supplementary or bibliography mention to see its card; click it to pin the card. Right-click an internal or external PDF link to open its preview card (it stays open until you press `Esc`, click `×`, or click elsewhere), or left-click the link to follow it straight away.

The side panels give the same information as lists:

- **Figures & Tables**: thumbnails of each figure and table, grouped; click to jump.
- **References**: the resolved bibliography with a **Filter references** box and a **Refresh** button. The bibliography comes from the library's reference data; when none can be resolved the panel says so.
- **Supplementary**: the item's other attachments.

These features depend on how well the PDF can be analysed. They can miss figures or leave a citation unresolved, and the cards say so ("No match in the resolved bibliography", "No figures or tables were detected in this PDF").

When [AI Chat](ai-chat.md) is turned on, figures, tables and annotations also show an **Ask AI** button that adds the quote or caption and its location to the message box without sending it.

Next: [Notes and web tabs](notes-and-web-tabs.md), [Find Full Text](find-full-text.md).
