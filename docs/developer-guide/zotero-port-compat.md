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
| Port settings, login autostart & handoff helpers | `gpui-rs/crates/zn-services/src/zotero_compat.rs` | `ZoteroCompatSettings`, `zotero-compat.json`, `ZoteroPortState`, OS login registration, daemon spawn/handoff and dialog wake/relay |
| HTTP server (`23119` and `23120`) | `gpui-rs/crates/zn-services/src/connector_server.rs` | `ConnectorServerHandle`, Zotero connector routes, BBT routes, Local API dispatch, `/api/internal/{role,handoff}` |
| Security gate & retry loop | `gpui-rs/crates/zn-services/src/connector_server/native_impl/connector_security.rs`, `core/native/crates/zn-zport/src/index.rs` | Loopback `Host` check, `Origin` / `Sec-Fetch-Site` gate, CORS headers, 250 ms preferred-port retry thread |
| Zotero 10 Local Web API v3 | `gpui-rs/crates/zn-services/src/api_routes/zotero_local_api.rs` | Read-only `/api/users/:uid/*` and `/api/groups*` endpoints, envelopes, filtering, pagination and export formats |
| Word-processor TCP server (`23116`) | `gpui-rs/crates/zn-services/src/word_processor_server.rs` | Binary-framed TCP server for LibreOffice & WordCraft, `IntegrationState` bridge, 500 ms preferred-port retry thread |
| Native integration dialogs | `gpui-rs/crates/zn-ui-chrome/src/overlays/integration_dialog.rs` | GPUI **Add Citation** and **Document Preferences** modals driven by the integration dialog queue |
| Settings > Integrations UI | `gpui-rs/crates/zn-ui-settings/src/zotero_port_section.rs` | Live port badges, toggles, close-behavior selector, login autostart toggle and Local API URL copy |
| Daemon, tray & CLI entrypoint | `gpui-rs/crates/zn-gpui-app/src/main.rs`, `tray.rs`, `app.rs` | `--serve`, `--tray`, `--focus-dialog`, close-to-daemon/tray behavior, cross-platform tray backends |

## Port 23119: Zotero HTTP server

`ConnectorServerHandle` binds `127.0.0.1:23119` (`DEFAULT_CONNECTOR_PORT`) when `zotero_port_enabled` is true.

### Live port tracking & fallback

If another process (typically Zotero) already holds `127.0.0.1:23119`:

1. `ConnectorServerHandle` binds an ephemeral loopback port (`127.0.0.1:0`) instead of failing startup.
2. `classify_port_state()` reports `ZoteroPortState::BusyByOther` (shown as **Port 23119 busy** in Settings).
3. `retry_connector_port()` polls `127.0.0.1:23119` every **250 ms**. Once Zotero releases the port, Zinc binds `23119`, atomically updates `live_port` (`AtomicU16`), and starts serving on `23119` with no app restart.

### Zotero 10 headers & security gate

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
- **Read-only:** Only `GET` and `HEAD` are permitted; any other HTTP method returns `405 {"error": "Local API is read-only"}`.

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
| `zinc-gpui --tray` | Starts Zinc with its system tray icon active and window hidden until opened from the tray or triggered by a dialog. |
| `zinc-gpui --focus-dialog` | Internal wake flag spawned by `--serve` when a word processor requests an interactive dialog; brings up the dialog UI and relays the result back to the daemon. |

### Daemon ↔ GUI handoff protocol

Two loopback-only internal routes on port `23120` coordinate handoff between `--serve` and the interactive GUI. Both reject any request carrying an `Origin` header or `Sec-Fetch-Site: cross-site` / `same-site`:

- **`GET /api/internal/role`** — returns `{"role": "daemon"}` from `--serve` and `{"role": "app"}` from the interactive GUI.
- **`POST /api/internal/handoff`** — returns `200` on `--serve` (signalling the daemon to yield its ports and exit) and `409` on an interactive GUI process (never killing another interactive window).

Before the daemon exits on handoff, it checks `has_active_integration_transaction()` and waits up to **5 minutes** for any in-flight word-processor transaction to finish (plus a **150 ms** grace window for the final `Document_complete` frame) so an active citation insert or refresh is never dropped mid-flight.

When `--serve` is running and a word processor requests a citation picker or Document Preferences dialog, on port 23116 or over HTTP, `tick_dialog` (`api_routes/integration.rs`) spawns `zinc-gpui --focus-dialog` through `set_on_dialog_wake`. It opens a window only when none is showing the dialog, starting, or still lingering after an answer. When the spawn fails, or no window polls within 20 seconds, the command ends with an alert in the document and the next command can start. The woken GUI polls the Zinc dialog queue on the daemon, displays the native dialog, and posts the user's response back to the daemon so the open TCP transaction on port `23116` completes seamlessly.

### Persisted settings & start-at-login

Port and background preferences live in `<settings_dir>/zotero-compat.json`:

```json
{
  "zoteroPortEnabled": true,
  "zoteroLocalApiEnabled": true,
  "wordProcessorPortEnabled": true,
  "backgroundMode": "off",
  "startAtLogin": false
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
