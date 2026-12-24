# Browser library: the extension contract

Moved here from `gpui-ui/web/browser-db/CONTRACT.md` (the old TypeScript browser edition) and trimmed to what the Rust build
(`gpui-rs/crates/zn-gpui-web`) does. Design background: `docs/design/browser-edition.md`. Change this file only together with
everyone who depends on it: the library page (`../extension-bridge.js`), the offscreen document and worker in this folder, and the
in-repo MV3 browser extension (`extension/`).

## What is in `gpui-rs/dist/extension`

Built by `gpui-rs/scripts/build-wasm-app.{ps1,sh}` with `-Target extension`. The extension bundler packs the folder into `library/`
(`bun extension/build.ts --library gpui-rs/dist/extension`).

| File | From | Role |
| --- | --- | --- |
| `library.html`, `bootstrap.js`, `extension-bridge.js`, `citeproc-web.js`, `pkg/`, `sqlite/` | `crates/zn-gpui-web`, `assets/sqlite-wasm` | The library tab: the Zinc app (WebAssembly) and its SQLite |
| `offscreen.html`, `offscreen.js` | `extension/` here | The offscreen document: the one door to the database worker |
| `db-worker.js`, `core-wasm/` | `extension/` here, `core/native/crates/zn-core-wasm` | The database owner: SQLite on OPFS and the Rust core |
| `reader/` | `extension/dist/reader` + `extension/zn-bridge.js` | Clean-room reader for EPUBs and web snapshots, a page of its own (`reader/index.html?attachment=<key>&host=<name>`) |

`extension/test-background.js` is a reference for the service-worker half (below). `extension/dnr-rules.json` is the
declarativeNetRequest rule for zotero.org sync (strips `Zotero-API-Key` from every request except those to `api.zotero.org`); nothing
loads it yet. Neither file is copied into the bundle.

The extension needs the manifest permissions `offscreen` and `unlimitedStorage`, and `script-src 'self' 'wasm-unsafe-eval'` in the
extension-page content security policy (the app, the Rust core and SQLite are WebAssembly). Pages run no inline script.

## Transport: the native host's frames over an extension port

The browser library speaks the same protocol as the native host (`core/native/crates/zn-connector-host`), so the library tab and the
connector only change how they connect:

- Native host: `chrome.runtime.connectNative("org.zinc.connector_host")`
- Browser library: `chrome.runtime.connect({ name: "zinc-db" })`, answered by the offscreen document

Frames are unchanged (JSON, base64 body chunks):

- `{t:"req", id, method, http, path?, query?, headers, body}`, then `{t:"up", uid, seq, last, data}` for a large body
  (`body: {kind: "upload", uid}`)
- back: `{t:"res", id, status, headers, n}`, then `n` x `{t:"rc", id, seq, data}`
- `{t:"hello", id}` is answered `{t:"hello", id, version, db, pid: 0, proto: 2}`
- the offscreen document sends `{t:"changed", dataVersion}` unprompted (no `id`) to every connected port after a write commits. Uploads
  belong to the port that sent them.

### Served now (`db-worker.js`)

- `api`: the library's `/api/*`, routed by the Rust core (`wasm_route_api`: schema, libraries, collections, tags, searches, changes,
  duplicates, search). Every route is refused with 403 when it is `/api/integrations/*` or the local Zotero sync `/api/sync/*`. Paths
  that are not `/api/...` or contain `.`/`..` segments get 400. A route the core does not know answers 404.
- `GET /api/browser/state`: `{mode: "browser", items, topLevelItems, collections, dataVersion}` (the connector's "is there a library to
  move" check, and the library tab's change counter).
- `ping`, `getClientHostnames`, `proxies`, `delaySync` and the rest of the connector methods: see "Connector saves" below.
- `getTranslators`, `getTranslatorCode`, `revealInApp` and unknown methods: 404 (the connector has its own translator source in
  browser mode, and there is no app to reveal an item in).

### Connector saves (`wasm_connector_request`, `zn-core-wasm/src/browser_library.rs`)

The worker runs the connector's own Rust code (`zn-connector`: `handlers`, `session`, `sessions`, `targets`) over the library, with
attachment files in the durable file store (below). The same request shapes as the native host's: `{method: "<name>", http, query,
headers, body}` with `body` a `text`, `b64`, `upload` or `form` body (a form is built into a multipart body in the worker; the Rust
handler parses it). Methods served: `ping`, `getClientHostnames`, `proxies`, `delaySync`, `getSelectedCollection`, `saveItems`,
`saveSnapshot`, `saveSingleFile`, `saveAttachment`, `saveStandaloneAttachment`, `saveAttachmentFromResolver`, `getRecognizedItem`,
`hasAttachmentResolvers`, `updateSession`, `import`, `installStyle`, and the save popup's `sessionItems`, `trashSession`,
`cancelSession`. What differs from the native host:

- Sessions live in memory and are also written to the library's `meta` table (`browserSessions`, those younger than 30 minutes) after
  every call that changes one; a call naming a session the worker does not know (the offscreen document was recreated) reads the saved
  copy first. A cancelled session (`cancelSession`) is refused with 409 `SESSION_CANCELLED` for as long as the worker lives, and what
  it had created goes to the Trash.
- Save target: the collection the library tab has open wins while it is open (`POST /api/ui/selection`, answered by the same module);
  otherwise the target last chosen in the popup (`updateSession` writes it to `meta` `browserLastTarget`: `C<key>` or `L1`); otherwise
  My Library.
- No outbound network: a `saveSingleFile` without page content, `getRecognizedItem` lookups, `saveAttachmentFromResolver` and the
  find-full-text fallback answer as the host does when it is offline. The connector sends the page content itself.
- Full-text indexing of a saved PDF (`hayro`) or HTML page runs after the answer went out: the worker drains the queue one file per
  turn of the event loop (`wasm_extract_next`, `wasm_pending_extractions`), so a long PDF never delays the save popup. A file that
  cannot be read is skipped; the save already succeeded.
- The wall clock is `Date.now()` of the worker, passed in with every call (`wasm32` has no system clock).

### Browser-only routes (`/api/browser/*`)

- `GET /api/browser/state`: as above.
- `GET /api/browser/export` (`wasm_browser_export`): one zip with `library.sqlite`, `storage/<KEY>/<file>` for every attachment folder
  in the file store, and a `README.txt`; header `X-Zinc-Export` carries `{items, collections, attachments, files, fileBytes,
  databaseBytes}`. In the zip's copy of the database the attachment paths read `attachments:storage/<KEY>/<name>` (Zinc's relative
  form): the rewrite is made inside a transaction that is rolled back as soon as the bytes were taken, so the live library keeps its
  paths. A file store from before names kept their case is written with the case the attachment rows use.
- `PUT /api/browser/import/file?path=<zotero|zinc>/<relative path>`: the tab sends the picked data folder file by file into
  `/opfs/zinc/import/`. Large bodies travel as `up` frames. A path with an empty, `.` or `..` segment, a backslash or a NUL is
  refused (400).
- `POST /api/browser/import/run {kind: "zotero" | "zinc"}` (`wasm_browser_api`): only into an empty library (409 otherwise).
  `zotero` reads `zotero/zotero.sqlite` with the core's Zotero importer into a scratch in-memory database, `zinc` reads
  `zinc/library.sqlite`; the rows of the user's tables (collections, items, collection items, tags, attachments, annotations, full
  text, saved searches, duplicate exclusions, Better BibTeX keys, group libraries, `tagColors` and `zotero_import_at`) are then copied
  into the library in one transaction with the sync triggers held off, the attachment folders move to `/opfs/zinc/storage/<KEY>/`,
  the attachment rows are pointed there, the search indexes are rebuilt and the temporary copy is deleted. A WAL-mode
  `zotero.sqlite` is read from its main file alone (the worker marks it as a rollback-journal database in memory): changes still
  in Zotero's `-wal` file are not seen, so close Zotero first. Answers `{kind, items, topLevelItems, collections, attachments,
  annotations, fileFolders, missingFiles, linkedFiles, warnings}`.
- `GET /api/browser/import/status`: `{running: false, phase: "idle" | "done" | "failed", result?, error?}`. The import runs in one
  call (the worker is single-threaded), so there is no progress between `idle` and `done`.
- `DELETE /api/browser/import`: throw the temporary copy away (a cancelled import).
- `POST /api/browser/empty {confirm: true}`: after the library moved into the app. Every item, collection, tag, note, annotation and
  full-text row goes, with the attachment files and the search indexes; the sync triggers are held off and the outbox cleared, so
  nothing is sent to zotero.org, and the zotero.org sync mode is set to `off`. Without `confirm: true`: 400. Answers
  `{ok, items, collections, files, signedOut: false}`: the zotero.org API key is not touched here (sync is not ported, below).

### Not ported yet

- zotero.org sync in the browser: the key in `chrome.storage.local` `zincZoteroApiKey` through the offscreen storage proxy
  (`{t:"storage"}` frames and `{zincStorage}` messages), `/api/websync/*`, the declarativeNetRequest rule.
- The library tab itself still keeps its own copy of the library (an IndexedDB snapshot, `bootstrap.js`). It does not read through
  the port yet, so `?mode=browser` connects and syncs state but shows the page's own library. `{t:"changed"}` has no listener in the page.
- First-run welcome screen, "Move your browser library into Zinc" in the library tab and popup (it is on the extension's settings
  page only), Export library in Settings, the update notice's producer: the routes they call (above) are served, the screens are not
  built.

## `{zincEnsureDb: true}`: getting the database owner started

Whoever needs the database (the library tab with `?mode=browser`, the connector's save code) first sends
`chrome.runtime.sendMessage({zincEnsureDb: true})`. The extension's service worker answers it:

- if there is no offscreen document, it creates one: `chrome.offscreen.createDocument({url: "library/offscreen.html", reasons:
  ["WORKERS"], justification: "Zinc library database"})`. An "already exists" / "only a single offscreen document" error means it is
  there: not a failure. Concurrent messages share one `createDocument` call.
- it replies `{ok: true}` once the document is listening for `zinc-db` ports (the database inside may still be opening: requests
  sent on the port wait for it), or `{ok: false, error}`. "Listening" is not "exists": `hasDocument()` turns true as soon as
  `createDocument` starts, about 20 ms before the page runs any script, so a second message, or a service worker that restarted
  during creation, must not answer from `hasDocument()` alone. The service worker sends `{zincDbPing: true}` to the
  extension's pages until one answers `{ok: true}` (a rejection, or no answer, means the page is not there yet), and gives up with
  `{ok: false, error}` after 10 s.
- `offscreen.js` answers `{zincDbPing: true}` with `{ok: true}`, and registers that listener after its `chrome.runtime.onConnect`
  listener, so a ping reply means a connect works.

Then connect `chrome.runtime.connect({name: "zinc-db"})`. If the port disconnects (the browser closed the offscreen document), send
`{zincEnsureDb: true}` again and reconnect. `test-background.js` is a reference implementation.

`library/offscreen.html` does not assume it is a top-level offscreen document. Chrome allows one offscreen document per extension, so
in the real extension the connector's own offscreen page loads it as a hidden iframe (`<iframe src="library/offscreen.html">`); it
listens with `chrome.runtime.onConnect` and starts its worker from there, and works the same either way. In that case the service
worker's `{zincEnsureDb}` handler creates the connector's offscreen document, which must contain the iframe.

## One library per computer, and moving the browser library into the app

Decided 2026-11-12 (design note, section 6). The connector (`nativeHost.js`) looks the target up; there is no stored choice.

- **Target.** The app's native host is registered (it answers `ping`): the app. Chrome answers "Specified native messaging host not
  found": the browser library. The host is registered but fails (exits, forbidden, crashes, does not answer): still the app, and the
  call fails with the host's message; nothing goes to the browser library (the popup offers **Try again**). The target is looked up
  when the browser starts and before each save (`refreshTarget`), and reused for 30 s by other calls. A save session keeps the library
  its first call went to. `extension-bridge.js` follows the same rule for the library tab (`initExtensionBridge`).
- **Move** (the extension's settings page, `extension/src/move_library.ts`): `hello` to the native host, then
  `GET /api/browser/export` on the browser library, then the host method `importBrowserLibrary` (`zn-connector-host`,
  `import_browser.rs`) with the zip as `up` frames. Only after its 200 does the page offer to delete the browser copy:
  `POST /api/browser/empty` with `{"confirm": true}`, refused by the page when the browser library changed after the export.
  All three are served: see "Browser-only routes" above.

## Storage (OPFS, extension origin)

- Database: `@sqlite.org/sqlite-wasm`, VFS `opfs-sahpool` (pool directory `.zinc-sahpool`, no SharedArrayBuffer), database name
  `/zinc/library.sqlite`. The pool belongs to one context at a time: right after a reload the previous owner may still hold it, so the
  worker retries for a few seconds.
- Settings that are not in the library: `chrome.storage.local`, key `zincBrowserLibrary`, holds `{firstRunDone: boolean}` (the welcome
  screen, not ported). Key `zincBrowserLibraryCreated` (boolean) says the browser library has been used on this browser; the
  connector reads it to decide whether to look for a library to move into the app. The zotero.org API key is
  `chrome.storage.local` key `zincZoteroApiKey`, read only in the offscreen document or worker, never sent to a tab.
- Attachment files and the import folder: a second database in the same pool, `/zinc/files.sqlite`, with tables `files(path, data, mtime,
  name)` and `dirs(path, name)`, written by `db-worker.js` (`globalThis.js_fs_*`) for the Rust core (`JsFsBackend` in `zn-core-wasm`).
  `path` is the lower-cased lookup key (the store is case-insensitive, as on Windows and macOS), `name` the path in the case it was
  first written with; listings and the export use `name`. A store from before `name` existed gets the column added on open.
  Layout: `/opfs/zinc/storage/<KEY>/<file>` (one folder per attachment: the file, a snapshot's assets, full-text caches) and, only
  while an import runs, `/opfs/zinc/import/<zotero|zinc>/...`. The core is told the library is `/opfs/zinc/library.sqlite`, so its
  own storage folder is `/opfs/zinc/storage`. Attachment rows keep these absolute paths; the export rewrites them in its copy.
  The pool holds both databases and their journals: `reserveMinimumCapacity(16)`.
