# Better BibTeX

Zinc has Better BibTeX (BBT) and direct `.bib` file support built in. It gives every item a stable citation key, adds Better BibTeX and Better BibLaTeX export formats, opens standalone `.bib` files directly without touching your main library, supports two-way linked `.bib` collections with a loss-minimizing round-trip engine, keeps automatic exports up to date, and answers the local HTTP endpoints that Pandoc filters and editor plug-ins already know how to talk to. There is nothing to install.

**Credit and scope.** This is a re-implementation of the behaviour of [Better BibTeX for Zotero](https://github.com/retorquere/zotero-better-bibtex) by Emiliano Heyns (MIT licence), written from its documented behaviour. No BBT source was copied; the attribution is in `core/src/bbt/NOTICE`. Some things are not ported: eta templates, Juris-M fields, jieba/kuromoji/pinyin transliteration, TeXstudio push, the BBT JSON (jzon) debug format and group libraries. The Unicode-to-LaTeX tables are a small hand-written subset, so unusual characters may be exported differently from the original plug-in.

## Citation keys

Every regular item (not notes, attachments or annotations) has a citation key, generated from a formula. You can see it:

- in the **Citation Key** row at the top of an item's Info section, with **Pin**, **Unpin** and **Refresh** buttons;
- as a **Citation Key** column in the table view.

To copy it, right-click an item and choose **Copy Citation Key**. What is copied depends on the **Copy citation key format** setting (LaTeX `\cite{key}`, Pandoc `[@key]`, bare `@key`, and so on).

### The formula

The default formula is:

```
auth.lower + shorttitle(3,3) + year
```

For *Attention Is All You Need* (Vaswani et al., 2017) this gives something like `vaswani_attention_2017`-style keys, depending on the title and skip words. A formula is built from:

- **Functions** that start with a lower-case letter and produce text: for example `auth`, `authors`, `shorttitle`, `veryshorttitle`, `title`, `year`, `shortyear`, `month`, `journal`, `firstpage`, `lastpage`, `keyword`, `zotero`.
- **Field access** with an upper-case name, such as `Title` or `DOI`.
- **Filters** chained with a dot: for example `.lower`, `.clean`, `.condense("-")`, `.abbr`, `.default("text")`.
- `+` to join parts, quoted text for literals, and `|` or `;` to separate alternatives (the first alternative that yields text wins).

The formula follows BBT's documented syntax, so most formulas you already use should work. In **Settings > Better BibTeX** the formula box checks what you type as you type: it shows a preview of the key for the item you have selected (or a sample item), or an error with the character position. **Save formula** is only enabled for a formula that is valid and changed. An invalid formula is never saved.

### Duplicates, pinning and refreshing

- If two items would get the same key, the later one gets a postfix. The **Duplicate postfix** setting controls it: `%(a)s` gives a, b, c..., `%(A)s` gives A, B, C..., `%(n)s` gives 1, 2, 3....
- **Pin** fixes an item's key so the formula no longer changes it. Editing the key in the item pane and pressing Enter pins the value you typed. **Unpin** regenerates it from the formula straight away. A pinned key is stored on the item (Zotero's own Citation Key field, or a `Citation Key:` line in Extra), so it syncs with the item.
- Generated keys are kept in a local table and are not synced. Each key is only regenerated when something that affects it changes. After you change the formula, the settings page tells you how many keys are out of date; **Refresh all citation keys** regenerates every key that is not pinned.

## Exports

Four Better formats are available wherever you export (see [Import and export](import-export.md)):

| Format | Extension | Notes |
| --- | --- | --- |
| Better BibTeX | `.bib` | ASCII LaTeX output by default |
| Better BibLaTeX | `.bib` | Keeps Unicode by default |
| Better CSL JSON | `.json` | Citation keys as ids |
| Better CSL YAML | `.yml` | Citation keys as ids |

Export items from the item right-click menu (**Export Item...**), a collection from its menu (**Export Collection...**), or the whole library, and pick one of the Better formats in the dialog.

## Direct `.bib` file mode (Standalone `.bib` library)

You can open any `.bib` file directly in Zinc — like a dedicated BibTeX editor — without importing it into or modifying your main `library.sqlite`:

- **From the app**: choose **File > Open .bib File…** and pick any `.bib` file.
- **From the command line**: run `zinc-gpui refs.bib` or `zinc-gpui --bib refs.bib`.

Zinc loads the file into an isolated in-memory workspace and shows a live `.bib` sync banner across the top of the library with the file name, sync status, **Save**, and **Return to Library**:

- **Live external reload**: edits made outside Zinc (for example in VS Code, Neovim, JabRef, or an Overleaf/git pull) are detected automatically and reloaded into the view.
- **Save and flush on exit**: click **Save** to write immediately, or let Zinc flush your edits back to the `.bib` file automatically when you click **Return to Library** or quit.
- **Your main library stays untouched**: nothing in your regular `library.sqlite` is read or altered while you work in a standalone `.bib` file.

## Automatic exports and two-way linked `.bib` collections

An automatic export keeps a file on disk in step with the library. It is rewritten whenever relevant items change, and only when the text actually differs. The file is written atomically (to a temporary file in the same folder, then renamed), so a tool reading it never sees a half-written file.

To add one, go to **Settings > Better BibTeX > Automatic exports**:

1. Choose the format (Better BibTeX, Better BibLaTeX, Better CSL JSON or Better CSL YAML).
2. Choose the scope: **Whole library**, or one collection (its sub-collections are included).
3. Choose the trigger: **On change** or **When idle**.
4. For Better BibTeX and Better BibLaTeX exports, optionally turn on **Two-way sync** to turn the export into a two-way linked `.bib` collection (you can also toggle **Two-way sync** on any existing `.bib` automatic export row).
5. Type the full path of the file to write, or click **Choose folder...** to pick a folder and get a suggested file name.
6. Click **Add**. The export runs once immediately.

Each entry in the list shows its path, format, scope, trigger, status ("Up to date", "Waiting to export", "Exporting..." or an error), when it last ran and how many items it wrote. **Export now** runs it at once; **Remove** deletes the entry (the file on disk is left alone).

With **Two-way sync** enabled on a `.bib` automatic export, Zinc both writes your Zinc changes out to the `.bib` file and polls for external edits made to that `.bib` file (from LaTeX editors, git pulls, or collaborators), ingesting additions, edits and updates back into the linked collection.

- Turning on two-way sync keeps what your file already says. Zinc changes a value only after you change it in Zinc.
- Only what you change in the file is copied into Zinc.
- While the file is empty or has an unfinished entry, sync pauses: Zinc does not remove or write anything, and tells you.
- If more than five entries disappear at once, Zinc keeps the items and tells you.

On change waits for the **Auto-export delay (seconds)** after the last edit; When idle waits for **Auto-export idle time (seconds)** of quiet. Auto-exports and two-way polling run while Desktop Zinc is running.

### Loss-minimizing round-trip engine

Both standalone `.bib` mode and two-way linked `.bib` collections use Zinc's loss-minimizing BibTeX round-trip engine when writing changes back to disk:

- **Preserves file structure**: `@preamble` directives, `@string` macro definitions, and `%` comments stay intact.
- **Byte-identical untouched entries**: entries you did not modify in Zinc are kept byte-for-byte identical, keeping git diffs minimal.
- **Preserves unknown and custom fields**: tool-specific and custom BibTeX fields that Zinc does not map natively (such as `bdsk-url-1`, `file`, `groups`, or custom LaTeX/JabRef/BibDesk fields) are preserved when you edit other fields on an entry. A field that Zinc wrote and you later clear in Zinc is also removed from the file. Other fields in the file are kept.

## HTTP endpoints

For tools built for BBT (Pandoc filters, citation pickers in Obsidian, VS Code, Emacs and vim, zotxt-style tools), Zinc serves BBT's endpoints on the Zotero-compatible port **23119** on `127.0.0.1`. If Zotero is already open, Zotero answers while it runs and Zinc takes over automatically within a second once Zotero closes. To keep these endpoints answering after you close the Zinc window, turn on **Background daemon** or **System tray** under **Settings > Integrations** (see [Existing Zotero plugins & tools](zotero-plugins.md)). Browsers are refused (a request with a web `Origin`, or a non-local `Host`, gets HTTP 403); command-line tools and editors, which send no `Origin`, work.

| Path | What it does |
| --- | --- |
| `/better-bibtex/cayw` | Cite as you write. `?probe` answers `ready`. `?items=key1,key2` (or `citekeys=`) formats those citation keys or item keys; `?selected=1` uses the items currently selected in the app. `format=` picks the output (see below). `clipboard=1` also copies the result. |
| `/better-bibtex/json-rpc` | JSON-RPC 2.0, by POST (or GET with the request in the query). |
| `/better-bibtex/export/library?/0/library.bibtex` | Whole library; the extension picks the format. Also available as `/better-bibtex/library`. |
| `/better-bibtex/export/collection?/0/<collection path>.bibtex` | One collection, by path or key. Also `/better-bibtex/collection`. |
| `/better-bibtex/export/selected?bibtex` | The items selected in the app. Also `/better-bibtex/select`. |
| `/better-bibtex/export/item?citationKeys=a,b&translator=biblatex` | Specific items by citation key; add `&pandocFilterData=true` for the JSON that the Pandoc filter expects. |
| `/better-bibtex/export?/library;id:1/My%20Library.bibtex` | The URL form BBT shows for "Download Better BibTeX export". |

The export extensions understood are `bibtex`, `biblatex`, `bib`, `json`, `csljson`, `yaml`, `yml` and `cslyaml`. Add `exportNotes=true` to include child notes.

`format=` values for CAYW: `cite` (the default; also `latex`, `natbib`, `citep`, `citet`), `biblatex`, `key`, `pandoc`, `mmd`, `textcite`, `asciidoctor-bibtex`, `typst`, `org-mode`, `jupyter`, and the data formats (`json` and formatted output). Use `command=` to change the LaTeX command and `brackets=1` for Pandoc brackets.

JSON-RPC methods: `api.ready`, `user.groups`, `item.search`, `item.citationkey`, `item.attachments`, `item.collections`, `item.notes`, `item.bibliography`, `item.regenerate_key`, `item.export`, `item.pandoc_filter`, `collection.scanAUX` and `autoexport.add`. The `item.*` methods are also reachable as `items.*`. Zinc has a single library, so the library arguments accept "My Library", `0`, `1` or `*`; groups do not exist.

`autoexport.add`, `collection.scanAUX` and `item.regenerate_key` change something, so Zinc asks you each time a program calls one of them, and says what it wants to do. If you refuse, or do not answer within a minute, the program gets a JSON-RPC error and nothing is changed. The other methods only read and never ask.

Example, with the app running and Zotero closed:

```
curl "http://127.0.0.1:23119/better-bibtex/export/library?/0/library.bibtex"
curl "http://127.0.0.1:23119/better-bibtex/cayw?selected=1&format=pandoc&brackets=1"
```

**Limitation.** The interactive cite-as-you-write picker (a pop-up search window) is not available in this app yet. Without `items=` or `selected=1`, `/better-bibtex/cayw` returns HTTP 503 with a message saying so. Select the items in the app and use `selected=1`, or pass the keys.

The same data is also served by the core's own API under `/api/bbt/...`, on port 23120; see [HTTP API](../developer-guide/http-api.md).

## Settings

The **Better BibTeX** page in [Settings](settings.md#better-bibtex) holds:

- Citation key formula, Refresh all citation keys, Transliterate keys to ASCII, Keys differing only in case are duplicates, Skip words, Duplicate postfix, Characters removed from keys;
- export options: Better BibTeX: ASCII output, Better BibLaTeX: ASCII output, Protect capitalisation in titles, DOI and URL, Export child notes, Export Extra as note;
- Copy citation key format and LaTeX cite command;
- the auto-export timings and the Automatic exports list (including the **Two-way sync** toggle on `.bib` exports).

Better BibTeX settings are stored in the library database on this machine only; they are not synced.
