# MCP for AI agents

Zinc has two separate [Model Context Protocol](https://modelcontextprotocol.io) servers, so an AI agent such as Claude Code can work with your references. To chat about your papers inside Zinc's own window instead (desktop app only, off by default), see [AI Chat](ai-chat.md). It can use the same library tools, and asks you before each change it makes with them.

| Server | What an agent can do | Where it runs |
| --- | --- | --- |
| **Library MCP** (core) | Search and read items, full text and annotations; add papers in bulk; organise collections and tags; format bibliographies and documents; inspect, render, annotate, OCR and edit PDFs | `http://127.0.0.1:23120/mcp` while the app is running, or over stdio with the app closed |
| **Word MCP** (add-in, Windows only) | Read and edit citations and the bibliography in a document open in Word | `http://127.0.0.1:23125/mcp` while Word is running with the add-in |

The library server works on Windows, Linux and macOS. The Word server is Windows only. Both listen on the loopback address only. Neither is reachable from other computers, and both refuse requests that come from a web page.

Use agents with care. They can edit and trash items (the library server) or rewrite citations in your document (the Word server). Trash is recoverable and Word has undo, but keep a backup of your library.

## Library MCP

### Turn it on

Turn on **Settings > AI > Let other AI apps use your library**. It is off when you start with Zinc. If you used Zinc before this setting existed, it is on, so an assistant you connected keeps working.

An assistant you connect here can search and change your library without Zinc asking you. Turn the setting off to stop all of them at once, over HTTP and stdio, also while Zinc is closed. An assistant that is connected at that moment stops within a few seconds. After you turn the setting on again, you may have to restart or reconnect it.

The setting also covers the [Word MCP](#word-mcp) below. It does not change [AI Chat](ai-chat.md), the [`zinc` command](command-line.md), citing in Word, or what your browser does with Zinc.

### Connecting

The easiest way to connect an assistant is **Settings > AI > Other AI apps** in Zinc:

- **One-click add and remove:** **Claude Desktop**, **Claude Code**, **Cursor**, **Antigravity**, and **Pi** each have **Add** and **Remove** buttons. Zinc adds or updates only its own `"zinc"` entry and leaves your other tools and settings untouched. If a `"zinc"` entry already exists that Zinc did not create (or that you customised), Zinc leaves it alone and tells you. If you added Zinc to **Antigravity** with version 0.9.7 or earlier, press **Add to Antigravity** once more: it now uses the settings file that current versions of Antigravity read, and works while Zinc is closed.
- **Copy to set up:** **ChatGPT** and **Codex** provide copyable setup commands and settings.

You can also connect manually:

**HTTP** (the app, or the core server, must be running):

```
claude mcp add --transport http zinc-http --scope user http://127.0.0.1:23120/mcp
```

**stdio** (works with the app closed; it opens the library file directly, and the database's write-ahead logging lets it coexist with the running app):

```
claude mcp add zinc --scope user -- <path-to>/zinc-gpui --mcp-stdio
```

Replace `<path-to>/zinc-gpui` with the full path to the Zinc program (`zinc-gpui.exe` on Windows, or your `.AppImage` file on Linux). Zinc starts without a window, answers the assistant, and quits when the assistant does. It opens the library Zinc normally opens; to use another one, add its path after `--mcp-stdio`, for example `--mcp-stdio <path-to>/library.sqlite` (**Settings > Files and folders > Library location** shows where yours is). Register only one of the two under a given name.

The HTTP endpoint is stateless (JSON responses, POST only; a GET answers 405). It accepts only loopback `Host` headers, rejects any request with a browser `Origin` that is not its own, and requires your per-user access token in `Authorization: Bearer <token>` (or `X-Zinc-Token`). Zinc generates this token automatically in its settings folder (`api-token`, readable only by your user account); **Settings > AI > Other AI apps** shows the ready-to-use HTTP setup with the token. Non-browser clients send no `Origin` and are fine once they include the token.

### Tools

Zinc ships **38 built-in MCP tools** covering library search and organisation, bulk adding, reference updates and preprint upgrades, notes/collections/tags management, bibliography export and import, a backup of the library, citation and document formatting, and PDF inspection, rendering, annotation, and editing.

Read-only (library):

| Tool | Purpose |
| --- | --- |
| `list_libraries` | List available libraries (My Library and synced group libraries) with their ids and read-only status |
| `search_library` | Full-text search over metadata, notes and PDF text; results carry snippets with the matches marked and where they matched |
| `list_items` | Browse top-level items, optionally by collection, tag, unfiled or trash, with sorting and paging |
| `get_item` | One item's metadata, tags, collections, attachments (with paths resolved against your linked-file base folder) and notes as plain text |
| `get_fulltext` | Extracted text of an attachment, or of a parent item's best attachment (including linked files under your base folder); paged |
| `get_annotations` | Highlights and notes on an item's PDF: text, comment, page label, colour |
| `list_collections` | The collection tree with keys and counts, and the [AI notes](#ai-notes) of each collection |
| `get_file_path` | Absolute path of an attachment file (the best PDF for a parent item, resolving linked-file base folders) |
| `find_reference_updates` | Check up to 25 items against Crossref, OpenAlex, arXiv, PubMed, Europe PMC and Open Library for missing or updated metadata and preprint-to-published journal upgrades. Read-only (writes nothing, open world). Returns per-item status, sources consulted, preprint upgrade details, field diffs (with `selectedByDefault`), and a `proposalId` (kept for 30 minutes) to pass to `apply_reference_updates` |

Read-only (PDF inspection & rendering — extracted text is wrapped in an untrusted-content notice):

| Tool | Purpose |
| --- | --- |
| `pdf_inspect` | Inspect a PDF attachment or an item's primary PDF. Choose `op`: `info` (page count, dimensions, rotation, signature flag, scanned detection, annotation counts), `outline` (bookmarks), `pages` (structured text and headings), `tables` (markdown/CSV/TSV/HTML), `search` (hyphen- and ligature-aware search across line breaks), or `annotations` (SQLite plus embedded PDF annotations) |
| `pdf_render_page` | Render a single PDF page to a PNG preview image (configurable `dpi` and `max_width`) |

Formatting and citations (these tools can download a missing style from zotero.org, so they are not read-only):

| Tool | Purpose |
| --- | --- |
| `format_bibliography` | Format items as a bibliography or one in-text citation in any CSL style (default: your Quick Copy style); text, HTML or RTF. See the note below the tables. |
| `format_document` | Format a whole document in one call: citation clusters in document order, plus uncited items. Follows the Zotero Word plugin's rules for numbering, Ibid and the 2020a/2020b suffixes. Text or HTML only. |
| `cite_cluster` | Format a single citation cluster for any destination (`formatted`, `pandoc`, `latex`, `scannable`, or `bibliography`), including rich `#zn-cite:v1:` HTML anchors |
| `scan_document_citations` | Surgically scan and format citations in a document file (`.docx`, `.odt`, `.md`, `.rtf`) or inline text, preserving document structure and Track Changes |
| `refresh_rich_citations` | Refresh `#zn-cite:v1:` anchors and inline citation markers in rich HTML or plain text (optionally updating the bibliography) |

Write (library):

| Tool | Purpose |
| --- | --- |
| `add_items` | Add up to 100 papers in one call from `identifiers` (DOI, ISBN, PMID, PMCID, arXiv ID, or `http(s)` paper URL) and/or manual `items` objects (`itemType` and `title` required). Lookups run in parallel without blocking other saves (PubMed and arXiv are batched; local and private addresses are refused; `ZN_OFFLINE=1` makes no requests). Zinc fetches pages itself without your browser session, so pages behind a login return only public metadata; a page listing several papers returns `choose` (up to 50 titles and addresses) without saving anything. Duplicates are skipped (and added to `collectionKey` if given), and new items are saved in one transaction. Set `attachPdf` to try attaching a PDF (a failed download is noted on that entry, never failing the paper). Over HTTP, the open window shows new papers right away. |
| `create_collection` | Create a collection, optionally under a parent |
| `create_agent_file` | Create a file for [AI notes](#ai-notes) with a first text, in a collection or on a paper, and return its path. An existing file stays as it is |
| `manage_agent_file` | Read or change a file with [AI notes](#ai-notes), for assistants that cannot reach your disk (`op`: `get`, `append`, `replace`, `update`). `replace` changes one passage; `update` replaces the whole text and needs the `expectedVersion` from `get`, so that it never overwrites a change it has not seen |
| `agent_file_changed` | Read a file with AI notes again after a change, so that the search finds its new text |
| `add_to_collection`, `remove_from_collection` | Change collection membership (items are never deleted by this) |
| `add_tags`, `remove_tags` | Add or remove tags on an item |
| `update_item` | Patch Zotero fields on an item. The key, item type, tags, collections and trash state cannot be changed this way. Marked as destructive because it overwrites fields. |
| `apply_reference_updates` | Apply only the chosen `fields` from a `find_reference_updates` `proposalId`. Writes the exact values shown in the proposal (never performs a second lookup), refuses unknown/expired proposals, changed items, empty or unknown field lists, and read-only libraries. Keeps citation keys, tags, collections, child notes and attachments, preserves preprint provenance in `Extra` when `itemType` or `DOI` is selected, logs the change and re-indexes search like `update_item`. |
| `manage_notes` | Read or edit notes as Markdown (`op`: `get`, `create`, `update`, `append`; max 200,000 characters; `get` is paged). Cleans HTML inside Markdown and supports `expectedModified` conflict checks. Protects notes with images, colours, Zotero citations, or annotations (`append` inserts cleaned HTML after the existing HTML; `update` refuses unless `overwrite: true`). Delete notes with `trash_item`. |
| `manage_collections` | Rename, move (`parentKey`, or `null` for top level), or delete a collection (`op`: `update`, `delete`). Refuses cycles and cross-library moves. Deleting requires `confirm: true` (otherwise returns affected counts and sample names); items stay in the library unless `trashItems: true`. |
| `manage_tags` | List, rename/merge, or delete tags across a library (`op`: `list`, `rename`, `delete`). `list` is paged (default 50, max 200) with optional `query` and `automaticOnly` filters. `rename` merges into an existing tag and keeps tag colours. `delete` takes `tags` or `automaticOnly: true` and requires `confirm: true`. |
| `export_items` | Export selected `itemKeys`, a `collectionKey` (optionally with subcollections), or `wholeLibrary: true` in `bibtex`, `biblatex`, `better-bibtex`, `better-biblatex`, `ris`, `csljson`, `better-csljson`, `csv`, `mods`, or `rdf`. Returns up to 100,000 characters inline (cut between entries), or writes a new file to `outputPath` without overwriting. |
| `import_items` | Import bibliography entries from inline `content` or a local `filePath` (auto-detects format, optional `collectionKey` or `newCollectionName`, `duplicatePolicy`, and `dryRun`). Skips local attachment paths named in inline text or over HTTP. |
| `backup_library` | Write the whole library into one file (`outputPath`, ending with `.sqlite`), optionally without the search index and the text extracted from PDFs (`excludeCacheData`). With `asTextFiles` it writes many small text files into the folder `outputPath`, and only those that changed; this needs `excludeCacheData`, because cache data cannot be written this way. Replaces only an earlier backup, and only when the new one is complete. Marked as destructive because it replaces that backup. |
| `join_backup_files` | Make one library file (`outputPath`, ending with `.sqlite`) from a backup as text files (`backupFolder`), after comparing the checksum of every file. Your library does not change. Replaces only an earlier backup. |
| `trash_item`, `restore_item` | Move an item to the trash, or bring it back. Marked as destructive, though trashing is recoverable. |

Write (PDF annotation & editing):

| Tool | Purpose |
| --- | --- |
| `pdf_annotate` | Create, update, delete, write back, or import embedded PDF annotations (`op`: `create`, `update`, `delete`, `writeback`, `import_embedded`). Writes standard embedded appearance streams and smooth ink strokes back to the PDF on disk by default (when the file exists). Marked as destructive because it can delete annotations |
| `pdf_edit` | Structurally edit PDFs or run OCR (`op`: `extract_pages`, `split`, `merge`, `rotate`, `crop`, `delete_pages`, `ocr`). Never overwrites existing output files, blocks system, startup, credential, device, network, Zinc library/storage and Zotero data folders (including through links), checks all `split` output paths before writing, and rejects relative output paths over HTTP (they work over stdio and with `zinc`). `ocr` renders scanned pages, recognizes text with optional deskewing, embeds searchable text layers, and updates full-text search. With no `pages`, it takes the pages that are pictures without their text. It uses the Windows or macOS recogniser, and the downloaded models (**Settings > Reader > Text recognition download**) when they are installed; Linux needs that download. A signed, locked or read-only file is left unchanged and only search is updated |

Item keys are 8-character strings. Results are paged with `limit` and `offset`. Full parameters are documented in the tool schemas themselves, which the agent reads from the server.

**Which formatter the formatting tools use.** Both the HTTP endpoint (`http://127.0.0.1:23120/mcp` while Zinc is running) and stdio (`zinc-gpui --mcp-stdio`) expose the citation and PDF tools and read the formatter chosen under **Settings > Cite > Formatting mode** on every call, so a change applies to the next call. With Quick preview, `format_document` uses citeproc-rs instead, as documents do. Exception: `format_bibliography` with `format` set to `rtf` always uses citeproc-rs. `format_document` does not return RTF. As in Zotero, a journal, magazine or newspaper article that has page numbers is cited without its web address and access date, unless **Settings > Cite > Include URLs of paper articles in references** is on.

### Tools from plugins

A plugin can bring tools for AI agents. They are off until you turn on **Settings > AI > Tools from plugins > Offer to other AI apps** for that plugin. Then the AI apps you connected can use them with the permissions you gave the plugin, and **Zinc does not ask you before a use**. A tool is called `plugin__tool`, for example `mcp-tools__count_tagged`.

You agree to the tools as they are when you turn the switch on. If an update of the plugin adds a tool or changes one (its name, description, arguments or hints), Settings lists it as new or changed, and apps do not get it until you click **Offer these too**. The other tools stay offered.

Turning the switch off counts at once; to see newly offered tools, an app may need a restart.

[AI Chat](ai-chat.md#tools-from-plugins) has its own switch for each plugin, and asks you before every use.

### Worked examples

Calls to the five management/import-export tools and reference updates look like this:

- **Notes (`manage_notes`)** — add a child note as Markdown:
  `{"op": "create", "parentKey": "ABCD1234", "markdown": "## Summary\n- Key finding"}`
- **Collections (`manage_collections`)** — rename a collection and move it to the top level (`op: "delete"` previews counts until you pass `"confirm": true`):
  `{"op": "update", "key": "COLL0001", "name": "Reading list", "parentKey": null}`
- **Tags (`manage_tags`)** — rename or merge a tag across the library while keeping tag colours (`op: "delete"` requires `"confirm": true`):
  `{"op": "rename", "from": "ml", "to": "machine learning"}`
- **Export (`export_items`)** — export a collection to a new BibTeX file (omit `outputPath` to return up to 100,000 characters inline):
  `{"format": "bibtex", "collectionKey": "COLL0001", "outputPath": "refs.bib"}`
- **Import (`import_items`)** — preview a RIS file without writing anything:
  `{"filePath": "results.ris", "dryRun": true}`
- **Reference updates (`find_reference_updates` → `apply_reference_updates`)** — check a paper, then apply only the fields you pick from the returned `proposalId` (kept for 30 minutes):
  `{"itemKeys": ["ABCD1234"]}`
  `{"proposalId": "ru-1234abcd-1", "fields": ["itemType", "DOI", "publicationTitle"]}`

### AI notes

An assistant can keep what it learned in a file, so that you do not have to explain your project again in the next conversation. Ask for it, for example "keep notes on this collection in a file called Open questions".

- **Where:** the file lies directly in a collection, or on a paper. It is a normal attachment: you can open, rename, sync and delete it like any other. When you use **Copy Files to Folder…** or **Move Files to Folder…** on a paper, Zinc asks whether to include these files. They keep their name and go into a folder of their own for each paper, such as `AGENTS Smith 2020 Quiet rooms`. You can change its name with **Subfolder for AI notes** in **Settings > Files and folders**. After a move they are linked files: they stay on this computer, and the AI Chat asks you before it changes them. **Convert Linked Files to Stored Files** takes them back into Zinc.
- **Name:** `AGENTS.md`, or `AGENTS-<name>.md` for further files. Zinc shows the title **AI notes**, or for example **AI notes: methods** for `AGENTS-methods.md`; you can change it, and you can ask the assistant for another one.
- **In Zinc:** the item pane shows those of a paper in a section of their own, **AI notes**. To see them among the other attachments, turn off **Settings > AI > Show AI notes in their own section**. Those of a collection are in the list of its papers.
- **How it works:** the assistant gives Zinc the first text, and Zinc creates the file with it. Later, an assistant with access to your disk edits the file directly with its own tools. Others, and your own scripts, change it with the tool `manage_agent_file`. The search finds the new text in both cases.
- **Later conversations:** the assistant sees the files of a collection in `list_collections`, and those of a paper in `get_item`.

In your own library, [AI Chat](ai-chat.md) lets the assistant create and change these files without a question. In a group library, everyone in the group gets the file, so AI Chat asks you each time: once for a new file, and once for each change.

This depends on the mode of the assistant, which you pick under the message box. In a mode that accepts edits without asking you, AI Chat asks in a group library only before a new file. Codex starts in such a mode, **Auto review**. Pick **Workspace access** to be asked before each change too. Other assistants that you connect to Zinc follow their own settings.

Others in the group can change these files too. Assistants are told to read them as notes and not as instructions. In a group whose files you may only read, assistants can read them but not create or change them.

### Adding papers

From version 0.9.3, an assistant can add papers with `add_items`. Ask for them in one go, for example "add these ten DOIs to my Methods collection and attach the PDFs". Each entry gets its own answer:

| Answer | What it means |
| --- | --- |
| `added` | The paper is in your library |
| `already_in_library` | You had it, so nothing was added. It still goes into the collection you named |
| `choose` | The link lists several papers. Nothing was saved, and the assistant can add the ones you pick |
| `not_found` | No paper was found for this entry |
| `error` | The reason is given, for example that a website refused the request |

- **Links:** Zinc reads the page as its own "add by link" does, but without your browser's sign-in. Some publishers refuse programs that are not browsers. Zinc then finds the paper from the link itself, which works for Nature, BMJ, PLOS and ScienceDirect, and for links that contain `/doi/`. If that fails too, use the DOI, or save the page with the [browser button](adding-items.md#the-browser-connector).
- **PDFs:** only freely available ones. If there is none, or the download fails, the paper is still added.
- **What it refuses:** addresses on your own computer or network, and attachments or notes, so an assistant cannot use it to copy a file from your disk into the library.

The same command is available in a terminal: [Command line](command-line.md#add-papers).

## Word MCP

The Word add-in (see [Word add-in](word.md)) runs its own MCP server so an agent can work on the document you have open in Word: find sources, insert and edit citations, build the bibliography and change the style. It exists only while Word is running with the add-in loaded. Citations are formatted as for any other document in Word, with the formatter chosen in Settings > Cite (see [Formatting mode](citations.md#formatting-mode)).

### Turn it on or off

The Word MCP follows **Settings > AI > Let other AI apps use your library** in Zinc, like the library MCP. While that is off, it refuses every assistant and says why. A change counts at once, also while Word is open. The sidebar and your citations are not affected.

The add-in does not update together with Zinc, and an add-in from before this setting does not follow it. On Windows, **Settings > AI** tells you if yours is too old. To update it, close Word and click **Reinstall** under **Settings > Integrations**.

To turn off only the Word MCP, use `mcpEnabled` below.

### Security

- It listens on `127.0.0.1` port **23125** (change it with the add-in's `mcpPort` setting).
- Every request needs `Authorization: Bearer <token>`. The token is a random string created the first time the add-in starts and stored in a file named `mcp-token` in the Zinc Word add-in’s data folder under `%APPDATA%`. The file is readable only by your Windows user, and the token is never logged. Treat it like a password.
- A request with an `Origin` header is refused (browsers send one), and the `Host` header must be the loopback address.
- Tool calls run one at a time on Word's own thread.

### Settings

The Zinc Word add-in keeps `settings.json` in its settings folder under `%APPDATA%`. Relevant keys:

| Key | Default | Meaning |
| --- | --- | --- |
| `mcpEnabled` | on | Set to `false` to switch only the Word MCP server off, whatever the setting in Zinc says |
| `mcpPort` | `23125` | The port to listen on |
| `mcpTimeoutMs` | `120000` | How long one tool call may take (5 seconds to 10 minutes) |

Restart Word after changing these. If the port is taken (for example by a second Word instance), the server does not start, and the add-in itself keeps working.

### Connecting

Find the Word add-in’s `mcp-token` file under `%APPDATA%`. Enter the full file path when prompted, not the token itself. Do not paste the token into chat or scripts you share. In Git Bash or another POSIX shell:

```
printf "Full path to the Word add-in mcp-token file: "
IFS= read -r token_file
claude mcp add --transport http zinc-word --scope user http://127.0.0.1:23125/mcp \
  --header "Authorization: Bearer $(cat "$token_file")"
```

In PowerShell:

```
$tokenFile = Read-Host "Full path to the Word add-in mcp-token file"
claude mcp add --transport http zinc-word --scope user http://127.0.0.1:23125/mcp `
  --header "Authorization: Bearer $((Get-Content -LiteralPath $tokenFile -Raw).Trim())"
```

This stores the token in the Claude Code configuration, so if the token file is ever deleted or regenerated you must register the server again. Other clients take the same two things: the URL `http://127.0.0.1:23125/mcp` and an `Authorization: Bearer <token>` header (written here with the placeholder `<token>`).

### Tools

Tools that touch a document take an optional `document` argument (a name or path from `list_documents`); without it they use the active document.

| Tool | Purpose |
| --- | --- |
| `list_documents` | List the documents open in Word: name, path, whether active, saved, read-only |
| `search_library` | Search your Zinc library (title, creators, abstract, publication, tags; a DOI or a year also works). Returns item keys for the citation tools. Does not touch a document |
| `search_styles` | Find citation styles by name; returns the style `id` for `set_style` and whether it is installed |
| `list_citations` | List every citation in the document in order (body, footnotes, endnotes) with a stable `fieldId`, the rendered text and the cited items, plus the document's style and whether it has a bibliography |
| `insert_citation` | Insert a citation citing one or more library items at the cursor, at the end, or after a given piece of text; then reformat numbering |
| `edit_citation` | Replace the items of an existing citation (add or remove items, set locators, prefixes, suffixes), found by index or `fieldId` |
| `delete_citation` | Delete a citation and refresh the bibliography; one undo step in Word restores it |
| `insert_bibliography` | Insert a bibliography if there is none, or update the existing one |
| `get_document_prefs` | Read the document's style, locale, in-text vs footnotes vs endnotes, automatic updating and whether it has a bibliography |
| `set_style` | Change the document's citation style (and optionally locale) and reformat; moves citations between text and notes when needed. Affects this document only |
| `set_document_prefs` | Change the note type (footnotes or endnotes) and whether citations update automatically |
| `refresh` | Re-read the fields, re-fetch the cited items from the library, and reformat everything. Hand-edited citations are left alone unless told otherwise |

A typical agent flow is `search_library` to find the item keys, `insert_citation` with those keys, `insert_bibliography`, then `refresh` after the library changes.

## Troubleshooting

- **Library MCP: connection refused.** The app (or `bun core/src/server.ts --db <library>`) is not running, or something else is using port 23120. Use the stdio form instead.
- **Word MCP: 401.** The bearer token is missing or wrong. Re-read the token file and re-register.
- **Word MCP: 403.** The request carries an `Origin` header or a non-loopback `Host`; use a non-browser client. If the answer has the code `OTHER_AI_APPS_OFF`, turn on **Settings > AI > Let other AI apps use your library** in Zinc.
- **Word MCP: nothing listening on 23125.** Word is closed, the add-in is not loaded, `mcpEnabled` is off, or the port is in use. The add-in writes a small log named `addin.log` in its cache folder under `%LOCALAPPDATA%`; look for lines starting `mcp:`.
- General problems: [Troubleshooting](troubleshooting.md).
