# Zotero port compatibility & background daemon

Zinc implements Zotero 10's local loopback interfaces directly inside `zn-services` and `zn-gpui-app`, allowing existing external Zotero plugins, connectors, scripts and word processors to work against Zinc with no client-side changes.

This page documents the ports, HTTP/TCP protocols, security rules, background daemon (`--serve`), system tray (`--tray`) and GUI handoff lifecycle. For the user-facing guide, see [Existing Zotero plugins & tools](../user-guide/zotero-plugins.md).

## Overview

```mermaid
flowchart LR
  conn["Zotero Connector / BBT / Obsidian / pyzotero"] -->|"HTTP 127.0.0.1:23119"| p23119
  lo["LibreOffice Zotero plugin / WordCraft"] -->|"Framed TCP 127.0.0.1:23116"| p23116
  word["Zinc Word add-in / MCP clients"] -->|"HTTP 127.0.0.1:23120"| p23120

  subgraph svc["zinc-gpui (interactive window or --serve headless daemon)"]
    p23119["ConnectorServerHandle :23119\n/connector/*, /better-bibtex/*, /api/users/*, /api/groups/*"]
    p23116["WordProcessorServerHandle :23116\n4B txid + 4B len + JSON RPC"]
    p23120["ConnectorServerHandle :23120\n/api/*, /mcp, /api/internal/*"]
    state["Shared UiSelectionState + IntegrationState + CiteRuntime"]
    p23119 --- state
    p23116 --- state
    p23120 --- state
  end

  state -->|"on_dialog_wake (--serve)"| wake["Spawn zinc-gpui --focus-dialog\nrelay via the Zinc dialog queue"]
  wake -->|"POST /api/internal/handoff\n(when user opens GUI)"| p23120
```

Key crates and files:

| Component | Location | Responsibility |
| --- | --- | --- |
| Port settings, login autostart & handoff helpers | `gpui-rs/crates/zn-engine-ctl/src/zotero_compat.rs` | `ZoteroCompatSettings`, `zotero-compat.json`, `ZoteroPortState`, OS login registration, daemon spawn/handoff and dialog wake/relay |
| HTTP server (`23119` and `23120`) | `gpui-rs/crates/zn-services/src/connector_server.rs` | `ConnectorServerHandle`, Zotero connector routes, BBT routes, Local API dispatch, `/api/internal/{role,handoff}` |
| Security gate & retry loop | `gpui-rs/crates/zn-services/src/connector_server/native_impl/connector_security.rs`, `core/native/crates/zn-zport/src/index.rs` | Loopback `Host` check, `Origin` / `Sec-Fetch-Site` gate, CORS headers, 250 ms preferred-port retry thread |
| Zotero 10 Local Web API v3 | `gpui-rs/crates/zn-services/src/api_routes/zotero_local_api.rs` | `/api/users/:uid/*` and `/api/groups*` endpoints, reads, writes with a key, envelopes, filtering, pagination and export formats |
| Word-processor TCP server (`23116`) | `gpui-rs/crates/zn-services/src/word_processor_server.rs` | Binary-framed TCP server for LibreOffice & WordCraft, `IntegrationState` bridge, 500 ms preferred-port retry thread |
| Native integration dialogs | `gpui-rs/crates/zn-ui-chrome/src/overlays/integration_dialog.rs` | GPUI **Add Citation** and **Document Preferences** modals driven by the integration dialog queue |
| Settings > Integrations UI | `gpui-rs/crates/zn-ui-settings/src/zotero_port_section.rs` | Live port badges, toggles, close-behavior selector, login autostart toggle and Local API URL copy |
| Daemon, tray & CLI entrypoint | `gpui-rs/crates/zn-gpui-app/src/desktop.rs`, `tray.rs`, `app.rs` | `--serve`, `--tray`, `--focus-dialog`, close-to-daemon/tray behavior, cross-platform tray backends |

## Port 23119: Zotero HTTP server

`ConnectorServerHandle` binds `127.0.0.1:23119` (`DEFAULT_CONNECTOR_PORT`) when `zotero_port_enabled` is true.

### Live port tracking & fallback

If another process (typically Zotero) already holds `127.0.0.1:23119`:

1. `ConnectorServerHandle` binds an ephemeral loopback port (`127.0.0.1:0`) instead of failing startup.
2. `classify_port_state()` reports `ZoteroPortState::BusyByOther` (shown as **Port 23119 busy** in Settings).
3. `retry_connector_port()` polls `127.0.0.1:23119` every **250 ms**. Once Zotero releases the port, Zinc binds `23119`, atomically updates `live_port` (`AtomicU16`), and starts serving on `23119` with no app restart.

### Zotero 10 headers & security gate

- **Better BibTeX changes:** `autoexport.add`, `collection.scanAUX` and `item.regenerate_key` over `/better-bibtex/json-rpc` ask the person each time (`library_changes.rs`). A refusal is a JSON-RPC error with code `-32000`, for every call of a batch.
- **Version headers:** Zotero-compatible responses advertise `X-Zotero-Version: 10.0.0` (`ZOTERO_COMPAT_VERSION`). Local Web API v3 responses also include `Zotero-API-Version: 3`, `Last-Modified-Version`, and (for list endpoints) `Total-Results`.
- **Host validation:** Requests with a `Host` header outside `127.0.0.1`, `localhost`, or `[::1]` receive HTTP `403` (DNS rebinding protection).
- **Origin & CORS (`zn-zport::index::gate`):**
  - Non-browser clients (no `Origin` header, e.g. `curl`, `pyzotero`, Obsidian desktop, Pandoc) are allowed.
  - Browser extension origins (`chrome-extension://`, `moz-extension://`, `safari-web-extension://`, `ms-browser-extension://`) are allowed and receive matching CORS headers.
  - Integration origins (`https://zotero.github.io`, `https://docs.google.com`, `https://script.google.com`, `https://*-script.googleusercontent.com`, plus any comma-separated extra origins in `ZINC_INTEGRATION_ORIGINS`) are allowed for connector integration routes.
  - Other cross-site web origins (`Origin` or `Sec-Fetch-Site: cross-site` / `same-site`) are rejected with HTTP `403`.

## Zotero 10 Local Web API v3

Implemented in `gpui-rs/crates/zn-services/src/api_routes/zotero_local_api.rs` and served on both port `23119` and port `23120` when `zotero_local_api_enabled` is true.

- **Disabled state:** Returns `403 text/plain` (`Local API is not enabled`) with `X-Zotero-Version: 10.0.0` and `Zotero-API-Version: 3`.
- **Server ID:** every answer has `Zotero-Server-ID`, 12 characters kept in the library's `meta` table, so it belongs to the library as in Zotero. A request that names another one gets `412`; a write without one gets `428`.
- **Writes** (`POST`, `PUT`, `PATCH`, `DELETE` on items, collections, tags and settings) need a key in `Zotero-API-Key`, `?key=` or `Authorization: Bearer`, in that order. Without a key the answer is `401` with `WWW-Authenticate`, with a wrong one `401`. Zinc's own access token is not a key, and a key opens nothing else.
- **`POST /api/local/authorize`** with `{"appName": "..."}` asks the person (`connector_server/library_changes.rs`): `200 {"key", "remember"}`, `403 {"denied": true}` for a no, for no answer and when no question could be shown (then with an `error`), `429` with `Retry-After` while another question is open or after five questions in a minute. Two refusals in a row pause the questions for one minute, then two, and so on up to an hour.
- **Keys** (`zn-engine-ctl/src/local_api_keys.rs`): 128 random bits. A key for one change stays in memory; the first write that brings it uses it up, whatever becomes of the write. A lasting key is saved as a SHA-256 hash in `<settings_dir>/local-api-keys.json`, which every write reads again, so **Remove** counts at once.
- **Differences from Zotero:** `403` instead of a dropped connection for browsers, `415` instead of `400` for a body that is not JSON, any user ID is accepted, errors of the endpoints themselves are JSON, there is no `Zotero-Schema-Version`, and browser extensions are not refused.

### Endpoints

All user-scoped paths accept any numeric `:uid` (commonly `0`); group-scoped paths match synced group libraries by Zotero `group_id` (or local library `id`).

| Path | Description |
| --- | --- |
| `GET /api/users/:uid/items` | All non-deleted items in the library |
| `GET /api/users/:uid/items/top` | Top-level items (excluding child attachments, notes and annotations) |
| `GET /api/users/:uid/items/trash` | Items currently in Trash |
| `GET /api/users/:uid/items/tags` | Tags used by items in the library |
| `GET /api/users/:uid/items/:key` | Single item envelope (or formatted export) |
| `GET /api/users/:uid/items/:key/children` | Child items (attachments, notes, annotations) of `:key` |
| `GET /api/users/:uid/items/:key/tags` | Tags on a single item |
| `GET /api/users/:uid/items/:key/file` | Attachment file bytes with HTTP `Range` support |
| `GET /api/users/:uid/items/:key/fulltext` | Extracted full text for an attachment item |
| `GET /api/users/:uid/collections` | All collections in the library |
| `GET /api/users/:uid/collections/top` | Top-level collections |
| `GET /api/users/:uid/collections/:key` | Single collection envelope |
| `GET /api/users/:uid/collections/:key/collections` | Direct child sub-collections |
| `GET /api/users/:uid/collections/:key/items` | Items in collection `:key` |
| `GET /api/users/:uid/collections/:key/items/top` | Top-level items in collection `:key` |
| `GET /api/users/:uid/collections/:key/tags` | Tags on items in collection `:key` |
| `GET /api/users/:uid/tags` | Library tag list with item counts |
| `GET /api/users/:uid/searches` | Saved searches |
| `GET /api/users/:uid/searches/:key` | Single saved search |
| `GET /api/users/:uid/deleted` | Deleted object keys envelope |
| `GET /api/users/:uid/settings` | Library settings object |
| `GET /api/users/:uid/publications/items` | Items in My Publications |
| `GET /api/groups`, `GET /api/users/:uid/groups` | Synced group libraries list |
| `GET /api/groups/:gid/...` | Same item, collection, tag and search sub-routes scoped to group `:gid` |

### Query parameters

| Parameter | Values / behavior |
| --- | --- |
| `start`, `limit` | Zero-based pagination (`limit` defaults to `100`, capped at `500`) |
| `format` | `json` (default Zotero Web API v3 envelope with `key`, `version`, `library`, `links`, `meta`, `data`), `keys` (newline-separated keys), `versions` (`{key: version}` map), `csljson`, `bibtex`, `biblatex` |
| `include` | Comma-separated extra sections on JSON envelopes (e.g. `data`, `citation`, `bib`, `csljson`) |
| `style`, `locale` | CSL style ID and locale when `include` requests formatted `citation` or `bib` output |
| `itemType` | Filter by item type (supports Zotero boolean syntax such as `-attachment`, `journalArticle \|\| book`) |
| `q`, `qmode` | Search query and mode (`titleCreatorYear`, `everything`) |
| `tag` | Filter by tag |
| `sort`, `direction` | Sort field and `asc` / `desc` |
| `since` | Filter to objects modified after version `since` |

## Port 23116: Word Processor TCP server

`WordProcessorServerHandle` (`gpui-rs/crates/zn-services/src/word_processor_server.rs`) listens on `127.0.0.1:23116` (`DEFAULT_WORD_PROCESSOR_PORT`) when `word_processor_port_enabled` is true. It speaks the local binary-framed JSON-RPC protocol used by both the official **LibreOffice Zotero extension** (`zotero-libreoffice-integration`) and **WordCraft**.

If port `23116` is occupied by Zotero, the server falls back to an ephemeral port, reports `ZoteroPortState::BusyByOther`, and retries binding `127.0.0.1:23116` every **500 ms**.

### Wire framing

Every frame in both directions has an 8-byte header followed by a UTF-8 payload:

```text
+------------------+------------------+-----------------------------+
| txid (u32 BE)    | len (u32 BE)     | UTF-8 JSON (len bytes)      |
| 4 bytes          | 4 bytes          | max 32 MiB                  |
+------------------+------------------+-----------------------------+
```

1. **Client initiates (`txid == 0`):** The word processor connects to `127.0.0.1:23116` and sends an initial command frame — either a JSON object (`{"command":"addEditCitation","templateVersion":1}`) or a plain JSON string (`"addEditCitation"`).
2. **Supported commands:** `addEditCitation`, `addEditBibliography`, `addNote`, `refresh`, `removeCodes`, and `setDocPrefs` (with `setDocumentPreferences` normalized to `setDocPrefs`).
3. **Server drives RPC (`txid = 1, 2, 3, ...`):** Zinc sends `["Method_name", [args...]]` frames to read and update document fields/bookmarks (such as `Document_getDocumentData`, `Document_setDocumentData`, `Document_getFields`, `Document_insertField`, `Field_setCode`, `Field_setText`, `Document_complete`) and reads each matching `txid` response (or `ERR:<message>` on client failure). It sends only calls Zotero sends: never `Document_cleanup`, and one `Field_convert` per field instead of `Document_convert`, because the clients do not know the others.
4. **Shared formatting & dialogs:** The TCP handler shares the same `IntegrationState`, dialog queue, and `CiteRuntime` as Zinc's HTTP servers, so citations use the CSL engine chosen in **Settings > Cite** and trigger Zinc's native GPUI **Add Citation** and **Document Preferences** dialogs (`zn-ui-chrome/src/overlays/integration_dialog.rs`).

## Headless daemon, system tray & GUI handoff

### CLI flags

| Flag | Behavior |
| --- | --- |
| `zinc-gpui --serve [--db <library.sqlite>]` | Starts only the headless background services (`23119`, `23116`, `23120`) with no GPUI window. Exits cleanly when an interactive Zinc window requests handoff. |
| `zinc-gpui --serve --on-demand [--db <library.sqlite>]` | The same engine, started by a request: takes the listening sockets systemd or launchd passes, and exits after 15 minutes without activity (`ZN_ENGINE_IDLE_SECS` overrides this in tests). |
| `zinc-gpui --tray` | Starts Zinc with its system tray icon active and window hidden until opened from the tray or triggered by a dialog. |
| `zinc-gpui --confirm-prompt` | Internal: the headless engine's question window (access for a program, opening a file that can run code). Needs the key the engine passes in `ZN_PROMPT_KEY`. |
| `zinc-gpui --focus-dialog` | Internal wake flag spawned by `--serve` when a word processor requests an interactive dialog; brings up the dialog UI and relays the result back to the daemon. |

`--serve` exits with 0 when it is done and also when another Zinc process already serves the ports, with 2 for bad arguments or when there is no library, and with 1 for any other failure. The Word add-in relies on this.

### Daemon ↔ GUI handoff protocol

Two loopback-only internal routes on port `23120` coordinate handoff between `--serve` and the interactive GUI. Both reject any request carrying an `Origin` header or `Sec-Fetch-Site: cross-site` / `same-site`:

- **`GET /api/internal/role`** — returns `{"role": "daemon"}` from `--serve` and `{"role": "app"}` from the interactive GUI. `leaving` is `true` once a daemon was asked to hand over.
- **`POST /api/internal/handoff`** — returns `200` on `--serve` (signalling the daemon to yield its ports and exit) and `409` on an interactive GUI process (never killing another interactive window).

Before the daemon exits on handoff, it checks `has_active_integration_transaction()` and waits up to **5 minutes** for any in-flight word-processor transaction to finish so an active citation insert or refresh is never dropped mid-flight. It then stops accepting connections, closes the ports, and answers every request it had already accepted before it exits (`ServicesManager::close_ports`).

When `--serve` is running and a word processor requests a citation picker or Document Preferences dialog, on port 23116 or over HTTP, `tick_dialog` (`api_routes/integration.rs`) spawns `zinc-gpui --focus-dialog` through `set_on_dialog_wake`. It opens a window only when none is showing the dialog, starting, or still lingering after an answer. When the spawn fails, or no window polls within 20 seconds, the command ends with an alert in the document and the next command can start. The woken GUI polls the Zinc dialog queue on the daemon, displays the native dialog, and posts the user's response back to the daemon so the open TCP transaction on port `23116` completes seamlessly.

### Starting the engine on request

`zotero_compat/on_demand.rs` registers the engine with the OS for the current user:

| OS | Registration |
| --- | --- |
| **Linux** | `~/.config/systemd/user/zinc-engine.socket` (enabled under `sockets.target`) and `zinc-engine.service` |
| **macOS** | `~/Library/LaunchAgents/org.zinc.app.engine.plist` with a `Sockets` entry |
| **Windows**, Linux without systemd user services | None: `--serve` is registered to start at login instead, and closing the Zinc window hands over to it |

While no Zinc process runs, the OS holds the listening sockets. A connection starts `--serve --on-demand`, which takes the sockets over (`listen_sockets.rs`), matching each to its server by port. The connection that started it waits in the socket's queue and is the first one served.

**Idle exit.** Every HTTP request and every word-processor connection holds `EngineActivity` until it is answered. An open transaction or dialog, and a picker or dialog window the engine started, also count as activity. Another module keeps the engine running with `services.activity().hold()`. After 15 minutes without any of these, `ServicesManager::park_ports` stops accepting connections without closing the sockets, finishes what was already accepted, and the process exits. Clients that connect in the meantime stay in the queue, and the OS starts the next engine for them. If a transaction began in the last moment, the engine starts serving again on the same sockets.

**Questions only the person may answer.** `POST /api/auth/pair`, a program that wants to change the library, the `zinc` command run by AI Chat's assistant (`POST /api/internal/allow-command`, `zn-engine-ctl/src/assistant_command.rs`) and opening an attachment that can run code ask first (`connector_server/prompts.rs`). The window and the engine draw them with the same view (`zn-ui-chrome/src/question.rs`). The desktop app shows the question in its own window. The engine starts `zinc-gpui --confirm-prompt` for it and passes a random key in the environment; only a request with that key can read or answer the question, so a program with the access token cannot approve itself. One question is open at a time; others wait for it or are refused with 429 or 409. After a refusal, a timeout or a window that did not come, the engine opens no window for one minute, then two, four and so on up to an hour, until a question is approved. Only a press of the approving button approves: Enter does not, and the button is inactive for the first 0.8 seconds. The origin checks run before any of this.

**Windows opened by the engine.** systemd starts the engine with what the desktop had told it by then, which can lack the display. The engine then asks `systemctl --user show-environment`, or looks for a Wayland or X11 socket, and passes what it finds to the window (`missing_desktop_env`).

**Who has the ports.** Only one process can listen, so every change of owner has a fixed order:

1. **The window or a plain `--serve` starts.** It first makes the OS stop listening (`systemctl --user stop zinc-engine.socket`). A running engine keeps its own handles, so nothing is cut off, and no new engine can start. Only then does it ask a running engine to hand over, wait for the port to close and bind all ports at once. Clients that connect from then on wait until its servers are ready. On macOS unloading the agent would end its engine, so there the engine hands over first.
2. **It ends, in whatever way.** At step 1 it leaves a small `sh` process behind that waits on a pipe. The kernel closes the pipe when the process quits, crashes or is killed, and the helper then makes the OS listen again. It tries for five seconds, so another open Zinc window can take the ports first.
3. **It ends because another Zinc process takes over** (**When Zinc closes: Background daemon**, or a handoff). It tells the helper to do nothing, and the next process repeats step 1.

Two short gaps remain in which a connection is refused: between the engine closing the ports and the window binding them, and for about half a second after a window closes. If the helper is killed together with Zinc, for example when the whole session runs out of memory, the OS listens again at the next login or after the next Zinc window closes.

**One engine at a time.** Port 23120 decides. A `--serve` that was not started by the OS binds it first. If another engine or the window answers there, it exits with 0; if that engine is leaving, it waits. An engine the OS started leaves the helper of step 2 behind when it stops for lack of use, in case a process that gave way to it had already made the OS stop listening.

**Watched documents.** No app asks for a watched document or note folder, so while one is watched the engine starts at login (`on_demand::set_watching_documents`, then the usual start-at-login code) and an on-demand engine does not stop. Closing the window with "Quit completely" hands over to an engine; **Quit** does not. When nothing is watched any more, the entry goes, unless `startAtLogin` is on. If nothing else asks for Zinc in the background (`startAtLogin`, `backgroundMode` and `engineOnDemand` are all off), such an engine opens only port 23120 (`on_demand::engine_settings`), so Zotero keeps its own.

**Windows updates.** Velopack's `Update.exe` waits for the app to quit, unpacks the new version, stops every process whose program is in the install folder, and renames `current`. It tries the rename for 10 seconds. A process started from `current` in that time makes the update fail, and the old version starts again. So the app writes `updating` into its settings folder before it starts the updater (`update_marker.rs`). `--serve` exits with 0 while that file is there, and the Word add-in starts nothing. The new version's `--veloapp-updated` hook and the next start of the window remove it, and it is ignored after 5 minutes.

**The setting.** `engineOnDemand` is absent until the user decides. Until then the engine is registered only when Zotero is neither installed nor set up, because holding 23116 and 23119 would keep Zotero from using them. The window applies this at startup and on every change of the setting (`sync_registration`). Debug builds do not change the registration at startup.

### Persisted settings & start-at-login

Port and background preferences live in `<settings_dir>/zotero-compat.json`:

```json
{
  "zoteroPortEnabled": true,
  "zoteroLocalApiEnabled": true,
  "wordProcessorPortEnabled": true,
  "backgroundMode": "off",
  "startAtLogin": false,
  "engineOnDemand": true
}
```

`backgroundMode` is `"off"`, `"headless_daemon"`, or `"system_tray"`.

When `startAtLogin` is enabled, `apply_start_at_login()` registers Zinc with `--tray` (if `backgroundMode == "system_tray"`) or `--serve` (otherwise):

| OS | Registration location |
| --- | --- |
| **Windows** | Registry `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `ZincBackgroundService` |
| **macOS** | `~/Library/LaunchAgents/org.zinc.app.service.plist` (`Label: org.zinc.app.service`, `RunAtLoad: true`, `KeepAlive: false`) |
| **Linux** | `$XDG_CONFIG_HOME/autostart/org.zinc.app.service.desktop` (or `~/.config/autostart/org.zinc.app.service.desktop`) |

### System tray backends

`gpui-rs/crates/zn-gpui-app/src/tray.rs` runs a dedicated non-blocking tray thread per OS and queues `TrayCommand` (`ShowWindow`, `OpenSettings`, `Quit`) into GPUI:

- **Windows:** Win32 `Shell_NotifyIconW` with a hidden message-only window and native popup menu.
- **macOS:** Native AppKit `NSStatusBar` / `NSStatusItem` / `NSMenu` via `objc2-app-kit`.
- **Linux:** Freedesktop / KDE / COSMIC `org.kde.StatusNotifierItem` (`Id: org.zinc.app`) paired with `com.canonical.dbusmenu` over session D-Bus (`zbus`).
