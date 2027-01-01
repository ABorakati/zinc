# Plugins

Plugins add features to Zinc: menu commands, item list columns, item pane sections, settings panes, and reader buttons. Zinc plugins are not Zotero XPI plugins. They are WebAssembly components targeting the `zinc:plugin@0.1.0` interface, hosted directly inside Zinc's embedded **Wasmtime** runtime with only the permissions you grant them. An existing in-app Zotero XPI plugin has to be ported first (see [Writing a Zinc plugin](../developer-guide/wasm-plugins/writing-a-plugin.md) and the [agent skills for plugin authors](../developer-guide/wasm-plugins/agent-skills.md)).

> **Looking for external Zotero plugins and tools?** Browser extensions (the official Zotero Connector), word-processor plugins (the official LibreOffice Zotero plugin and WordCraft), Better BibTeX clients, and Zotero 10 Local API tools (Obsidian, `pyzotero`, Raycast) work with Zinc unchanged over Zotero's standard local ports (`23119` and `23116`). See [Existing Zotero plugins & tools](zotero-plugins.md).

![The Plugins section of Settings: install a plugin from a file or folder, and see what is installed](../screenshots/settings-plugins-light.png)

## Install a plugin

Zinc supports installing plugins from any of these sources:

- **`.znplugin` / `.zplugin` / `.zip` archive**: a zip package containing `manifest.json` (the plugin's ID, name, version, description, and requested permissions), `plugin.wasm` (its WebAssembly component), and optional strings and icons.
- **Plugin folder or `manifest.json`**: an unpacked directory containing `manifest.json` and `plugin.wasm` (handy during development or when installing local builds).

You can install plugins directly from **Settings > Plugins** or from the **Plugin Manager** modal — no restart is required:

1. Open **Settings** (**Ctrl+,**) > **Plugins**, or open the **Plugin Manager** modal from the app menu / command palette.
2. Click **`+ Install Plugin…`**.
3. Pick a `.znplugin`, `.zplugin`, or `.zip` package, a `manifest.json` file, or a plugin folder in the native file picker (*"Select a Zinc plugin package (.znplugin, .zip) or plugin folder"*).
4. Zinc validates the manifest and WebAssembly component before loading it, copies it into your plugins folder, compiles and caches it for fast startup, and enables it immediately. A toast confirms installation, and any menus, columns, sections or panes it registers appear right away.

Installing a newer version of an already-installed plugin updates it in place while keeping its settings and stored data.

## Managing and uninstalling plugins

Both **Settings > Plugins** and the **Plugin Manager** modal list every installed plugin with its name, version badge, verification/install status, description, and declared permissions. Each plugin card provides:

- **Enable / disable toggle**: turning a plugin off stops and unloads it immediately (freeing its memory and removing any UI contributions) and keeps it off across restarts. Turning it back on reloads it without restarting Zinc.
- **Two-step Uninstall**: click **Uninstall**, then click **Confirm Uninstall** (or **Cancel** to keep it). Confirming stops the plugin and cleanly removes its installed files, preferences, permission grants, tool switches, cached artifacts, and plugin data directory. Your library database and attachments are never touched.

A plugin that defines its own settings pane appears in Settings with its controls.

Plugins can also add fields to the item list: as columns in the Classic view and in the line of extra fields on the cards of the List view. The **Customise** panel lists them under **From plugins**, and the column menu of the Classic view under **Plugin Columns** (see [Library basics](library.md#list-and-classic-views)).

## Permissions

A plugin can only perform actions its granted permissions allow. Registering menus, columns, item pane sections, settings panes, dialogs and notifications requires no data permission. Accessing or modifying your library, files, network or AI agent tools does:

| Permission | Risk | Lets the plugin |
| --- | --- | --- |
| `library.read` | Low | Read items, collections and tags, and see which items are selected. |
| `library.write` | Medium | Change items, add tags and notes. |
| `library.trash`, `library.erase` | Medium, High | Move items to the trash; delete them permanently. |
| `library.files.read` | Medium | Read attachment files. |
| `library.files.write` | High | Rename attachment files, and change a title that is only the name of the file (files Zinc leaves alone, such as those in Zotero's own folder, keep their names). |
| `reader.ui` | Low | Add buttons and menu entries to the PDF reader, also to the popup over selected text. |
| `mcp.expose` | Medium | Offer tools to AI agents, once you turn on a switch for it (see below). |
| web addresses | Shown by name | Connect to the listed hosts, and only those. |

Every host call from a WebAssembly component is checked by the embedded Wasmtime runtime (`zn-wasm-runtime`). If a plugin crashes or traps, it is isolated inside its Wasmtime store and cannot corrupt the library or bring down Zinc.

## Tools for AI agents

A plugin can bring tools for AI agents and ask for the `mcp.expose` permission. The permission alone gives nobody anything. You choose who may use the tools in **Settings > AI > Tools from plugins**, with two switches for each plugin. Both are off at first:

- **Offer in AI Chat**: the assistant in [AI Chat](ai-chat.md#tools-from-plugins) can ask to use them. Zinc asks you before every use.
- **Offer to other AI apps**: AI apps you [connected to Zinc](mcp.md#tools-from-plugins) can use the tools the plugin has when you turn this on. Zinc does not ask you before a use. If an update adds a tool or changes one, other apps do not get it until you choose **Offer these too**.

Uninstalling a plugin removes its switches. If you install it again, they are off.

## Prompts for AI Chat

A plugin can bring ready-made prompts for [AI Chat](ai-chat.md#ready-made-prompts). It needs no permission for this: a prompt is only text that you add to your message yourself.

## Plugins that open more file types

Some plugins let Zinc's reader open file types it cannot open on its own — for example, the community [DjVu Reader](https://github.com/ashutoshjangle/zinc-djvu-reader) plugin. Once a document-format plugin is installed and switched on, matching attachments open in a reader tab just like a PDF: zoom, rotate, page colours, thumbnails, find, the outline, links, selecting and copying text, highlights, underlines, notes, Reading View and Read Aloud all work. Finding and selecting text needs the file to have a text layer (scanned books usually have one from OCR). Your highlights and notes are saved in your library, as for a PDF; the file itself is never changed, so changing pages or saving annotations into the file stays PDF-only. The item pane shows the file type declared by the plugin. Switch the plugin off and such files open in your computer's default app again.

## Language packs

You can also install UI translations as data-only `.znplugin` language packs through **Settings > Plugins** or **Plugin Manager**. A language pack contains only a manifest and a JSON catalogue—no WebAssembly code and no permissions—so Zinc rejects any language pack that includes a `.wasm` file or asks for permissions. Once installed, the language appears immediately under **Settings > Appearance > Language**. See [Languages](languages.md) and [Translating Zinc](../developer-guide/translating-zinc.md).

## Web extractors and optional Zotero translators

Under **Settings > Plugins > Web Extractors & Site Translators**, you can manage both sandboxed WASM site extractors and optional user-synced Zotero translators:

- **WASM web extractors (`zinc:plugin/web-extractor@0.1.0`)**: Lightweight, data-only `.znplugin` components targeting the `plugin-extractor` world. They receive a page's URL and HTML, return Zotero-compatible item JSON and candidate PDF URLs, require **zero** filesystem/network/library permissions, and run inside Wasmtime with strict timeouts and trap isolation. See the sample Apache-2.0 extractor in [`plugin-api/samples/youtube-extractor/`](https://github.com/ABorakati/zinc/tree/main/plugin-api/samples/youtube-extractor).
- **Optional Zotero site translators (AGPL-3.0, not bundled)**: Zinc is licensed under `Apache-2.0` and does not bundle Zotero's translators. For bespoke websites that publish no standard scholarly metadata (such as retail book stores, museum archives, legal portals, and library OPACs), click **Download Zotero Translators** (or **Update Translators**) to fetch the latest upstream `zotero/translators` archive directly into your local data folder (`<data_dir>/translators`), **Open Folder** to inspect or add custom `.js` files, or **Remove** to delete the synced copy at any time.
- **Prefer installed Zotero site translators**: Off by default (Zinc's fast built-in Rust extractor handles scholarly pages first and uses installed Zotero translators on sparse/bespoke pages). Turn it **on** to let installed site translators take precedence over built-in HTML extraction for maximum Zotero item-type parity, while still sitting behind dedicated WASM web-extractor plugins and falling back cleanly to Rust if a translator declines.

## Where plugins live

Installed plugins, their preferences, permission grants and AOT compilation caches live inside Zinc's per-OS application data directory:

| System | Folder |
| --- | --- |
| Windows | `%APPDATA%\Zinc\plugins` (migrated setups may still use `plugins` in the old settings folder) |
| macOS | `~/Library/Application Support/Zinc/plugins` |
| Linux | `$XDG_DATA_HOME/Zinc/plugins`, else `~/.local/share/Zinc/plugins` |

Set `ZN_PLUGINS_DIR` to point Zinc at a custom plugins folder (useful for testing). Inside the plugins folder:

| Path | Holds |
| --- | --- |
| `installed/<id>/` | Each installed plugin's manifest, `plugin.wasm`, and assets |
| `data/<id>/` | The plugin's private sandboxed data files |
| `prefs/<id>.json` | The plugin's saved settings |
| `cache/` | Pre-compiled Wasmtime artifacts for fast startup; safe to delete, rebuilt automatically |
| `state.json`, `grants.json` | Installed/enabled state and granted permissions |

Plugins cannot browse your filesystem directly: a plugin only accesses its own `data/<id>/` directory, a scratch directory, and files you explicitly pick or drop on it.

## Writing and porting plugins

- [WASM plugins for Zinc](../developer-guide/wasm-plugins/README.md) — architecture and `zinc:plugin@0.1.0` WIT reference.
- [Writing a Zinc plugin](../developer-guide/wasm-plugins/writing-a-plugin.md) — build, package (`.znplugin`), and test a plugin from scratch.
- [Agent skills for plugin authors](../developer-guide/wasm-plugins/agent-skills.md) — create new plugins or port existing Zotero XPI plugins with an AI coding agent.
