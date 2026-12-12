# Zinc Connector host (`zinc-host`)

Native-messaging host for the **Zinc Connector** browser extension (`extension/`). It lets the extension save web pages, PDFs and references straight into the
Zinc library **while neither Zinc nor Zotero is running**.

Chrome starts `zinc-host.exe` (or `zinc-host` on macOS/Linux) when the extension connects (`chrome.runtime.connectNative`) and closes it with
the connection. The host maps each extension call onto the same Zotero-7 connector handlers the app serves on port
23119 (`core/native/crates/zn-connector/src/connector/handlers.rs`), against the same database, so everything the app's own Connector port would
create is created: items, `storage/<KEY>/` files, collections, tags, notes, and the `sync_outbox` rows that the next
Zinc sync pushes to Zotero.

## Install

```powershell
cargo build --release --manifest-path core/native/Cargo.toml -p zn-connector-host --bin zinc-host
powershell -File .\connector-host\install.ps1 -HostExe .\core\native\target\release\zinc-host.exe
```

`install.ps1` writes `%LOCALAPPDATA%\zinc-connector-host\org.zinc.connector_host.json` and the registry
value `HKCU\Software\Google\Chrome\NativeMessagingHosts\org.zinc.connector_host` (and the same under `Microsoft\Edge`)
pointing at it (`allowed_origins` = the extension id `pakgagonakcalfbmckaolkpidcojacaf`). Nothing else is touched. Remove with
`uninstall.ps1`. Then load the unpacked extension from `extension/dist`.

Both scripts take optional `-ManifestDir <folder>` (where the manifest goes; with it `uninstall.ps1` removes only the manifest file),
`-HostName <name>` (registry key and manifest name; default `org.zinc.connector_host`) and, for `install.ps1`, `-HostExe <path>` and
`-ExtensionId`. The Windows installer (`gpui-rs/packaging/nsis/installer.nsi`, component "Browser connector") calls them with `-ManifestDir <app>\connector` and
the installed exe, and ships the built extension next to it; with the defaults nothing changes from the dev setup above. Do not run the dev
`install.ps1` and the installed component at once: they use the same registry keys, and the last one run wins.

Rebuild the exe after changing the Rust crates it embeds (`core/native/crates/zn-connector`, `zn-db` and `zn-connector-host`);
re-running `install.ps1` is not needed, the path stays the same. Close Chrome (or reload the extension) so the old
host process exits.

## Protocol

Frames: 4-byte little-endian length + UTF-8 JSON, both directions (`src/frames.ts`).

| Direction | Message |
|---|---|
| extension to host | `{t:"req", id, method, http, query, headers, body}`, `body`: `{kind:"text",text}`, `{kind:"b64",data}`, `{kind:"upload",uid}` or `{kind:"form",fields}` |
| extension to host | `{t:"up", uid, seq, last, data}`: upload chunk (base64, 4 MiB raw each); Chrome allows 64 MB per message |
| extension to host | `{t:"hello", id}` answered with `{t:"hello", id, version, db, pid}` |
| host to extension | `{t:"res", id, status, headers, n}` then `n` x `{t:"rc", id, seq, data}` (base64, under 1 MB per frame: Chrome's host-to-browser limit) |

`method` is the connector endpoint name (`saveItems`, `saveAttachment`, ...). One method is Zinc's own: `revealInApp` with
body `{"key": "<item key>"}` asks the running app to show that item (`POST /api/ui/reveal` on `ZN_PORT`, default 23120), starting
the app first when its API does not answer (`ZN_LAUNCHER`, else `%LOCALAPPDATA%\Programs\Zinc\zinc-gpui.exe`), and answers
`{ok, started, error?}` (`src/reveal.ts`; design: `docs/design/web-connector-wasm.md`). Unknown methods (`getTranslators`,
`getTranslatorCode`, `document/*`) answer 404, which makes the extension use Zotero's translator repository and show
no word-processor integration.

`method: "api"` carries the library page's and the reader tab's own `/api/*` requests (`path`, `http`, `body`); the host answers them with the
core's `handleApi` against the library file (`src/api.ts`). It is deny by default: only the (method, route) pairs in `ROUTES` are passed on, each
one a call the pages make, with the query parameters that route takes. Everything else is refused (403; 405 for a listed path with another method;
400 for a malformed path). Closed on purpose: sync, web sync, integrations, Find Full Text settings and sign-in, the desktop app's file storage
(`/api/files/`), opening a URL, file or folder, Mendeley, Better BibTeX auto-exports, change log and batch. The path is split and decoded once
(an empty segment, trailing slash, dot segment, encoded or raw slash or backslash, NUL or a bad escape is refused) and the core is handed the
request rebuilt from what was matched, with the body bytes that were parsed. A write whose JSON (any depth) or multipart body has a `path`,
`basePath`, `dir` (or similar) field or `linked_file` mode is refused, as is a body that does not parse: the page uploads bytes or takes text instead.

The host formats no citations. A `method: "api"` request for `/api/cite/*` or `/api/translate/*` answers 501 ("this route requires the desktop app"), and `document/*` answers 404 as above. The Word add-ins and other document tools format through the running app, which uses the engine chosen in Settings > Citations (citeproc-rs by default).

## Library, writes and state

* Database: the app's own rule (`core/native/crates/zn-db`): `ZN_DB` or `ZN_LIBRARY`, else the library path the app saved, else the default Zinc library (falling back to earlier library locations so existing libraries still open). If none
  exists every call answers 500 "library not found".
* Opened with `openDb()` like the app: WAL, `busy_timeout = 5000`, the sync-outbox triggers. A save is short
  transactions, so it interleaves safely with the running app's writes (tested against the app's local server in
  `gpui-rs/crates/zn-services/tests/host_concurrency.rs`).
* `connector-host-state.json` next to the database holds (a) `lastTarget`, the collection last chosen in the
  extension's progress window, and (b) in-flight save sessions (so a host restart between `saveItems` and
  `saveAttachment` loses nothing). Several hosts (browser profiles) share it safely (atomic rename, merge).
* Selected collection: if the app is running (`http://127.0.0.1:23120/api/ui/selection`, or `ZN_PORT`) its UI selection
  is used; otherwise `lastTarget`; otherwise My Library. `ZNH_APP_PORT=0` turns the app lookup off.
* Full-text: HTML and PDFs are indexed natively in pure Rust (`zn-pdf`).

## Tests

```powershell
cargo test --manifest-path core/native/Cargo.toml -p zn-connector-host
bun test extension/test/native_host_contract.test.ts extension/test/e2e_modes_contract.test.ts
```

The extension contract tests spawn the compiled `zinc-host` binary and exercise framed stdio saves (`hello`, collections, `saveItems`, `sessionItems`, `POST /api/add/url`, and `/api/translators/status`) against an isolated temp library. Saving while the app's local server writes
the same database is a Rust test: `cargo test --manifest-path gpui-rs/Cargo.toml -p zn-services --test host_concurrency`
(25 saves on each side, then integrity and foreign-key checks).
