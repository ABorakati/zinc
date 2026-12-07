# zotero-next MCP server

Lets agents (Claude Code etc.) search and work with the library. Two transports, same tools.

| Transport | When | Endpoint |
|-----------|------|----------|
| Streamable HTTP | desktop app / core server running | `http://127.0.0.1:23120/mcp` |
| stdio | works with the app closed (opens the SQLite file directly; WAL + busy_timeout let it coexist with the app) | `bun core/scripts/mcp-stdio.ts --db <path>` |

The HTTP endpoint is stateless (JSON responses, POST only), accepts only loopback Host headers, and rejects any browser request whose Origin is not exactly the server's own origin (DNS-rebinding guard).

## Tools

Read-only: `search_library`, `list_items`, `get_item`, `get_fulltext`, `get_annotations`, `list_collections`, `get_file_path`.
Write: `create_collection`, `add_to_collection`, `remove_from_collection`, `add_tags`, `remove_tags`, `update_item`, `restore_item`.
Destructive (annotated `destructiveHint`): `trash_item` (recoverable), `update_item` (overwrites fields).

| Tool | Purpose |
|------|---------|
| `search_library {query, limit?, offset?}` | FTS over metadata, notes and PDF full text; snippets with **bold** matches, `matchedIn` |
| `list_items {collection?, tag?, unfiled?, trash?, q?, sort?, dir?, limit?, offset?}` | Browse top-level items with totals |
| `get_item {key}` | Metadata, tags, collection names, attachments (path, hasFile) and notes as plain text |
| `get_fulltext {key, maxChars?, offset?}` | Extracted text of an attachment, or a parent's best attachment; paged |
| `get_annotations {key}` | Highlights/notes: text, comment, page label, colour |
| `list_collections {}` | Collection tree with keys and counts |
| `create_collection {name, parentKey?}` | New collection |
| `add_to_collection` / `remove_from_collection {collectionKey, itemKeys[]}` | Membership |
| `add_tags` / `remove_tags {itemKey, tags[]}` | Tags (search re-indexed) |
| `update_item {key, fields}` | PATCH Zotero fields; key, itemType, tags, collections, trash state are refused |
| `trash_item` / `restore_item {key}` | Trash and restore |
| `get_file_path {key}` | Absolute path of the attachment file (best PDF for a parent key) |

## Plugin tools

WASM plugins can contribute tools (`docs/developer-guide/wasm-plugins/mcp.md`). Core stays independent of the plugin host: the app registers a
`PluginToolProvider` (`src/mcp/plugin-tools.ts`, `setPluginToolProvider(provider | undefined)`) when plugins start and clears it when they stop.
`createMcpServer(db, { pluginTools })` and the HTTP endpoint (`http.ts`, which reads the global provider) then add the tools; **stdio never has a provider**.

- Name `<plugin-short-name>__<tool>` (`[a-z0-9_-]`, at most 64 characters, unique, never a library tool: a clash gets `_2`), description `[<plugin name>] ...`.
- `tools/list` and `tools/call` ask the provider every time (stateless). The provider lists only running plugins with `mcp.expose` whose per-plugin switch is on.
- Arguments are validated against the plugin's JSON Schema (Ajv, through the SDK) before `provider.call`; an output schema makes the result `structuredContent` and is enforced.
- Plugin errors, timeouts (120 s cap in core; the supervisor's own limit is shorter) and invalid arguments are tool errors (`isError`). A provider that throws leaves the library tools working.
- Annotations `readOnlyHint`, `destructiveHint`, `idempotentHint` come from the plugin; `openWorldHint` is false.
- `notifications/tools/list_changed`: sent to long-lived connections (in-memory, SSE) when `provider.onChange` fires. The HTTP endpoint is POST-only and stateless, so a client re-lists instead.
- Tests: `bun test test/mcp/plugin-tools.test.ts` (fake provider). The SDK keeps its tools handlers in a private map; `attachPluginTools` wraps them and throws at start-up if an SDK upgrade moves it.

## Claude Code setup

stdio (works with the app closed):

```
claude mcp add zotero-next --scope user -- C:\Users\<user>\.bun\bin\bun.exe C:\Users\<user>\zotero-next\core\scripts\mcp-stdio.ts --db C:\Users\<user>\zotero-next\data\library.sqlite
```

HTTP (app/core server must be running):

```
claude mcp add --transport http zotero-next-http --scope user http://127.0.0.1:23120/mcp
```

Use one of the two (or register them under different names), not both under the same name.

## Run / test

```
bun core/src/server.ts --db data/library.sqlite     # serves /api and /mcp
cd core && bun test test/mcp                        # MCP tests
```
