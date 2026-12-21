# Import and export

Zinc reads and writes the common reference formats itself, and can use Zotero's own translators for many more. This page lists what is supported and where to find it in the app.

Importing your existing Zotero library when you first start the app is a separate, one-off step; see [First run](first-run.md). To keep a library in step with Zotero continuously, see [Sync](sync.md).

> **Working directly with a `.bib` file?** You do not have to import a `.bib` file just to browse or edit it. Use **File > Open .bib File…** (or run `zinc-gpui refs.bib` / `zinc-gpui --bib refs.bib`) to open any `.bib` file in an isolated in-memory workspace without touching your main `library.sqlite`, with automatic reload on external editor changes, a **Save** / **Return to Library** banner, and loss-minimizing round-trip writes (`@preamble`, `@string`, `%` comments, untouched entries byte-for-byte, and custom fields like `bdsk-url-1`, `file` and `groups`). To link a collection inside your main library two-way with a `.bib` file on disk, turn on **Two-way sync** on a Better BibTeX automatic export. See [Better BibTeX](better-bibtex.md#direct-bib-file-mode-standalone-bib-library).

## Import

Open the **Tools** menu (the wrench button in the toolbar) and choose:

| Command | What it does |
| --- | --- |
| **Import...** (`Ctrl+Shift+I`) | Pick one or more files. Each file is imported into a new collection named after the file. |
| **Import from Clipboard** (`Cmd+Option+Shift+I` on Mac) | Imports whatever reference data is on the clipboard into a new collection named "Clipboard import <date>". On Windows and Linux it has no key by default; you can set one in Settings > Shortcuts. |
| **Import from Mendeley Desktop...** | Lists the Mendeley Desktop libraries found on this computer and imports the one you choose. |

The format is detected automatically from the text, so you do not choose one. If a collection was selected in the format itself (Zotero RDF carries its own collection tree), the collections from the file are created instead of one new collection.

### Formats read natively

| Format | Typical file | Notes |
| --- | --- | --- |
| BibTeX / BibLaTeX | `.bib` | Includes JabRef (`file`, `groups`, `jabref-meta`), Mendeley (`mendeley-groups`), and BibDesk (`Local-Url`, `Bdsk-File-N`, static groups) |
| RIS | `.ris` | EndNote, Mendeley, ReadCube Papers, Bookends, and most databases (including `L1` local PDF links) |
| CSL JSON | `.json` | Standard & Better CSL JSON |
| EndNote XML | `.xml` | Includes `<pdf-urls>` (`internal-pdf://` resolved against sibling `.Data/PDF/`) |
| Refer / EndNote Tagged | `.enw` | Standard `%0`/`%T`/`%A`/`%>` tagged format |
| CSV | `.csv` | Zotero, ReadCube Papers, and standard bibliographic CSV exports |
| PubMed (nbib / MEDLINE) | `.nbib` | Includes MeSH & author keywords |
| Zotero RDF | `.rdf` | Items, notes, nested collections, and attachment files |
| MODS | `.xml` | Library catalogue format |

### Direct reference manager library imports

| Reference Manager | Files accepted | What is imported |
| --- | --- | --- |
| **Zotero 7 / 10** | `zotero.sqlite` + `storage/` | Items, nested collections, tags + colors, notes, stored & linked PDFs, PDF/EPUB annotations |
| **Mendeley Desktop** (≤1.19.8) | `*.sqlite` (unencrypted & AES-256-OFB encrypted) | Items, folders, tags/keywords, notes, PDFs, and PDF highlights & sticky notes |
| **EndNote 20 / 21 / 25** | `.enl` + `.Data/`, `sdb.eni`, or `.enlx` archive | Items, Custom Groups & Group Sets, notes, tags, PDFs (embedded PDF annotations read automatically). EndNote ≤X9 users should export **EndNote XML** alongside `.Data/PDF/`. |
| **Citavi 5 / 6 / 7** | `.ctv6` / `.ctv5`, project folder, or `.ctv6bak` ZIP backup | Items, hierarchical categories & groups, keywords, PDFs (`Citavi Attachments/`), knowledge items (notes), and PDF highlight annotations |
| **Papers 3 (legacy)** | `.papers3` bundle or `Database.papersdb` | Publications, nested collections, keywords, PDFs (`Files/`), notes, and reader annotations |

*ReadCube Papers* and *Mendeley Reference Manager* are cloud-only products: export RIS/BibTeX (plus exported annotated PDFs from ReadCube, or bridge Mendeley Reference Manager via Zotero) to import into Zinc.

### More formats through optional Zotero translators

If none of the native readers recognises a text file (or they find nothing in it), Zinc can hand it to optional user-installed Zotero import translators (configured in **Settings > Plugins > Web Extractors & Site Translators**; see [Translators](../developer-guide/translators.md)).

### What happens on import

- Items whose **DOI** or **ISBN** is already in the library are skipped by default, and the summary reports how many duplicates were skipped.
- Attachments mentioned in the file (Zotero RDF, BibTeX/JabRef/BibDesk, RIS `L1`, EndNote XML `internal-pdf://`) are copied or linked when present on disk.
- If **Automatically tag items with keywords and subject headings** is on in Settings > General, tags are added from keywords and subject headings in the file. If **Automatically attach associated PDFs when adding items** is on, a Find Full Text run starts for the new items. Both are on by default. See [Settings](settings.md#general) and [Find Full Text](find-full-text.md).

### Mendeley Desktop

The Mendeley import reads both unencrypted and AES-256-OFB encrypted **Mendeley Desktop** SQLite library files directly in pure Rust (copying before reading so the original is never modified). It brings in references, folders, tags/keywords, notes, PDFs, and PDF highlights/sticky notes, and reports any files missing on disk. The cloud-only Mendeley Reference Manager is a separate product.

## Export

There are two places to start an export:

- Right-click one or more items and choose **Export Item...** (or **Export N Items...** for several). It is hidden for attachments and notes.
- Right-click a collection in the sidebar and choose **Export Collection...** (the collection and its subcollections).

The Export dialog lists the formats, an **Include notes** checkbox, and then asks you for a folder to save into. There is no separate command to export the whole library from the app; select all items (or use the library view and select all) and export them, or use an automatic export from [Better BibTeX](better-bibtex.md).

### Built-in export formats

| Format | File | Notes |
| --- | --- | --- |
| BibTeX | `.bib` | For LaTeX |
| BibLaTeX | `.bib` | For biblatex |
| RIS | `.ris` | EndNote, Mendeley, Zotero |
| CSL JSON | `.json` | For citation processors |
| CSV | `.csv` | Spreadsheet columns as Zotero writes them; notes go into a Notes column as plain text |
| Zotero RDF | `.rdf` | Items, notes and attachment files; the folder also gets the files in `files/1`, `files/2` and so on, the way Zotero writes them |
| MODS | `.xml` | |
| Better BibTeX | `.bib` | With stable citation keys; see [Better BibTeX](better-bibtex.md) |
| Better BibLaTeX | `.bib` | |
| Better CSL JSON | `.json` | Citation keys as ids |
| Better CSL YAML | `.yml` | Citation keys as ids |

Below these, if the translators are available, a **More formats (Zotero translators)** list shows the other export formats Zotero's translators provide. The formats that are already built in are hidden from that list. Their output is saved to a folder the same way.

The last format and the notes choice are remembered. You can set the defaults in **Settings > Export**: **Default export format** and **Include notes**. See the [settings reference](settings.md#export).

## Formatted citations and bibliographies

Those are not an export format. To copy or save formatted references in a citation style, see [Citations and bibliographies](citations.md).

## Other ways to bring references in

- **Add by identifier** (DOI, ISBN, PMID, arXiv id) and **Add from URL**: see [Adding items](adding-items.md).
- The browser connector saves from web pages: see [Adding items](adding-items.md).
