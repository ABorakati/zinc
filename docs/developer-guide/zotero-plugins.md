# Zotero plugins in Zinc (experimental)

Zinc can load Zotero 7+ plugins (`.xpi` files with a `bootstrap.js`) and run them as plain JavaScript. Nothing is compiled and there is no WebAssembly. A compatibility layer stands in for the parts of Zotero and Firefox that plugins call. It maps Zotero's official plugin APIs onto Zinc's own extension points. Plugin UI is built in a small DOM and drawn natively by GPUIX.

Support is partial. Of the six real plugins in the test corpus, five start and one fails during startup. Every plugin that starts shows some UI in Zinc, and none works completely. The [per-plugin table](#the-test-corpus) has the details.

The feature is behind Settings > Plugins, which is labelled experimental. Zinc does not import any plugin code until a plugin is installed.

## Architecture

```
src/start.tsx ──(after the features registered)──> src/plugins/app.tsx: Settings > Plugins, start the installed plugins
                                                     │
                                         src/plugins/system.ts  createPluginSystem()
   ┌──────────────┬─────────────────┬────────────────┼────────────────────┬──────────────────────┐
 loader/       zotero/           managers/          dom/                window.ts, menus.ts, extras.ts
 host, .xpi    the Zotero object  ItemTreeManager    Document/Element/   ZoteroPane, Zotero_Tabs;
 unpack,       over the core's    ItemPaneManager    Event, parser, CSS, DOM menu entries -> registry;
 node:vm       HTTP API           MenuManager        Fluent, renderer    Zotero.Plugins, Localization,
 sandbox,      (Items, Search,    Reader events      onto GPUIX          modules (zotero.mjs, ...)
 Services,     Prefs, Notifier,   PreferencePanes
 ChromeUtils   HTTP, File, ...)       │
                                      └──> src/registry.ts (item/collection/app actions, columns, item-pane sections,
                                           Info rows, settings sections) and src/reader/plugins.ts
```

The code is in `gpui-ui/src/plugins/`. `contract.ts` holds the shared types, and `README.md` there describes each folder.

- **loader/** unpacks the `.xpi` into a scratch folder. It reads `manifest.json` and checks the Zotero version range against `10.0.0`. It loads the `prefs.js` defaults and registers every `locale/*/*.ftl` file. It then evaluates `bootstrap.js` in its own `node:vm` context.
  - That context gets `Zotero`, `Services`, `ChromeUtils`, `Components`/`Cc`/`Ci`/`Cu`, `IOUtils`, `PathUtils`, `console`, timers and the `Localization` class.
  - It also runs the lifecycle hooks with Firefox's reason codes.
  - `Services.scriptloader.loadSubScript(url, target)` follows Firefox's target-object rules.
  - `chrome://` and `resource://` URLs are mapped to the plugin's folder through `aomStartup.registerChrome`.
- **zotero/** provides the `Zotero` object over the core's HTTP API: `Items`/`Item` (read, save, trash), `Collections`, a `Search` subset, `Prefs`, `Notifier`, `HTTP`, `File`, `Utilities`, `Date`, `Promise`, the schema tables, and the init and UI-ready promises.
- **managers/** implements Zotero's official plugin APIs on top of Zinc's registry. These are `ItemTreeManager`, `ItemPaneManager`, `MenuManager`, `Reader.registerEventListener` and `PreferencePanes`. When a plugin shuts down, everything it registered is removed.
- **dom/** is a small HTML and XUL DOM.
  - It has elements, events, selectors, an HTML/XHTML parser, a CSS subset, `document.l10n` and custom elements (including `XULElementBase` and upgrading elements that were created before their definition).
  - It also has a `MutationObserver` and a renderer that draws a tree as GPUIX elements and redraws on mutations.
  - The main window is a "xul" document with the ids plugins look up (`menu_ToolsPopup`, `zotero-itemmenu`, `zotero-view-item` and others).
- **Integration (top level of the folder):**
  - `system.ts` builds the host, the Zotero object, the managers, the main window (with the `window.ts` stand-ins), the `menus.ts` bridge and the `extras.ts` pieces. It then loads, starts, stops and uninstalls plugins.
  - `app.tsx` contains Settings > Plugins and starts the installed plugins.

### Startup and lifecycle

Zinc is already running when plugins start, so they are in the same position as a plugin enabled while Zotero runs. The steps are:

1. The main window exists before any plugin starts.
2. `Zotero.initializationPromise` and `Zotero.uiReadyPromise` resolve.
3. `startup(data, APP_STARTUP)` runs for each enabled plugin.

Zinc does not also call `onMainWindowLoad` after `startup`. As in Zotero, that hook is for windows opened later. Plugins add their UI to the windows that are already open from `startup`: make-it-red uses `addToAllWindows`, and the zotero-plugin-toolkit template uses `getMainWindows().map(onMainWindowLoad)`. Calling the hook as well would add the UI twice.

Disabling or uninstalling a plugin calls `shutdown`, and the plugin removes its own UI. `onMainWindowUnload` runs first only when Zinc quits. After any shutdown, Zinc removes what the plugin registered through the official APIs, its timers and its chrome registrations. Zinc also removes the entries of a plugin whose `startup` threw.

zotero-plugin-toolkit files some registrations under its own default id (`zotero-plugin-toolkit@windingwind.com`). The managers file those under the plugin whose sandbox created the handler or options object (`managers/util.ts` `ownerId`).

Installed plugins live in `%APPDATA%\zotero-next-gpui\plugins\<id>\` as the `.xpi`. Which plugins are enabled is stored in `plugins\state.json`. Prefs and scratch folders are in `plugin-data\`. Set `ZN_PLUGINS=0` to skip starting plugins, or `ZN_PLUGINS_DIR` to use another folder.

### Isolation: what the sandbox is and is not

Each plugin has its own `node:vm` context. Its globals are only the ones listed above: there is no `Bun`, `process`, `require`, `import()` or `fetch`. Network access goes through `Zotero.HTTP`, which refuses Zinc's and Zotero's own ports 23119 and 23120. File access goes through `IOUtils`/`Zotero.File`, which are limited to the plugin-data folder and the plugin's own folder.

**This is not a security boundary.** A `node:vm` context shares the process with Zinc. Objects Zinc passes in, such as the `Zotero` object and DOM nodes, come from Zinc's realm. Their `constructor.constructor` is Zinc's `Function`, which reaches `process`. Treat an installed plugin like any other code you run, as Zotero itself does. Settings > Plugins says so.

## What works

| API | State |
| --- | --- |
| `bootstrap.js` lifecycle, `prefs.js`, Fluent `.ftl`, `loadSubScript`, `registerChrome` | works |
| `Zotero.ItemTreeManager.registerColumn(s)` | works: the column is in the Classic table and the column picker, and `dataProvider` runs per cell. Plugin columns cannot be sorted (the server sorts). `renderCell` is not supported. |
| `Zotero.ItemPaneManager.registerSection` | works: shown as a pane section and tab. The body is part of the main window's DOM (`#zotero-view-item`), so the plugin's custom elements work there. A section that calls `setEnabled(false)` shows as an empty section; in Zotero it is hidden. Header buttons and the sidenav are not supported. |
| `Zotero.ItemPaneManager.registerInfoRow` | works (start / afterCreators / end; editable rows save through `onSetData`) |
| `Zotero.MenuManager.registerMenu` | `main/library/item`, `main/library/collection`, `main/menubar/tools`, `main/library/addNote`/`addAttachment`. Other targets are refused with a warning. |
| Menu items added to the main window's DOM (`menu_ToolsPopup`, `menu_viewPopup`, `zotero-itemmenu`, `zotero-collectionmenu`) | mapped to Zinc's Tools, item and collection menus. `popupshowing` runs before the item menu opens, and selecting an entry runs the plugin's `command` handler. |
| `Zotero.PreferencePanes.register` | works: shown as a Settings section. Controls bound with `preference="..."` read and write prefs. The pane's `scripts` run in the plugin's sandbox with the pane's own window. |
| `Zotero.Reader.registerEventListener` | `renderToolbar` and `renderTextSelectionPopup` only. Other event types are accepted and never called. |
| `Zotero.Notifier`, `Zotero.Prefs`, `Zotero.HTTP`, `Zotero.Items`/`Item`, `Zotero.Collections`, `Zotero.Search` (subset), `Zotero.File`, `Zotero.Utilities` | see `src/plugins/zotero/index.ts` for the exact subset |
| `Zotero.Plugins.addObserver`, `Localization`, `Zotero.ftl`, `ConcurrentCaller`, `FilePicker` (always "cancel") | works / stub as noted |

## The test corpus

Six real plugins live, unpacked and read-only, in `%TEMP%\zn-plugin-corpus` (`INVENTORY.md` there lists the APIs each one uses). `scripts/shot-plugins.tsx` runs each of them in a headless Zinc and records the following:

- what the plugin registered;
- what it shows: item context menu, Classic table columns, item pane sections and Info rows, Settings pane;
- every property it read from `Zotero` or the window that Zinc lacks;
- what the shutdown left behind.

Results of the last run (2026-11-17):

| Plugin | Loads | Starts | What shows in Zinc | Missing / blocking |
| --- | --- | --- | --- | --- |
| **make-it-red** 2.0 (official sample) | yes. Its manifest allows Zotero 7.1 at most, so it is marked incompatible; the test loads it anyway. | yes | Tools > "View: Make It Green Instead" (a checkbox `menuitem` added to `menu_viewPopup`). Choosing an entry like this runs the plugin's `command` handler; `system.test.ts` checks that with a fixture plugin, but the corpus run does not click this one. A "Make It Red" Settings section, which reads "Cannot find …preferences.xhtml" because the sample ships without that file. | The stylesheet `style.css` is linked into the main window, but Zinc's own UI is not plugin DOM, so it cannot turn Zinc red. Shutdown is clean. |
| **linter** 4.0.6 | yes | yes | An "Abbr" column in the Classic table (real values, e.g. "npj Digit. Med."). 20 item-menu and 20 collection-menu entries under "Linter". A complete Settings pane (checkboxes, inputs, sections) bound to its prefs. | `itemPane/info/row` menu target. Rich-text title toolbar: Zotero's item-pane title editor is not plugin DOM, so it is inert. `ZoteroContextPane.context`. Lint actions need `Zotero.Translate` and `Zotero.Duplicates`, which are not present. |
| **pdf-translate** 2.4.8 | yes | yes | A "Title Translation" column (empty until something is translated). "Translate Title" and "Translate Abstract" in the item menu. A "Title Translation" Info row. A "Translate" item-pane section: its custom element renders, but the plugin disables it outside reader tabs. A full Settings pane. | The reader events `renderSidebarAnnotationHeader` and others. The translate section is meant for reader tabs, and Zinc's reader shows no plugin item-pane sections. It patches `Zotero.Item.prototype.getField`, and Zinc allows that. |
| **reference** 1.8.17 | yes | yes | A "References" item-pane section (the body fills from the network). A full Settings pane (API source, colours, buttons). | `ChromeUtils.registerWindowActor` (CNKI) is ignored. Its `HiddenBrowser`/`RemoteTranslate` modules are not present. Shutdown leaves zotero-plugin-toolkit's prompt DOM (`#zotero-plugin-toolkit-prompt`) in the main window. |
| **actions-tags** 2.6.3 | yes | yes | "Trigger Action" in the collection and Tools menus ("No actions" until actions are set up), one item-menu entry (hidden by its own `onShowing`), a reader plugin, and an "Actions & Tags" Settings section. | The Settings pane is empty: its action table is Zotero's React `VirtualizedTable` (`window.require`). Install, disable, enable and uninstall through Settings > Plugins all work. |
| **better-notes** 3.3.5 | yes | **fails** in startup | Before the failure it registers three item-pane sections ("Relation Graph", "Inbound Links", "Outbound Links"), seven Tools and + menu entries, an export entry in the collection menu, and a Settings section. These stay until the plugin is disabled. | `window.require("chrome://zotero/content/collectionTree.js")`: better-notes builds on Zotero's React components and on its note editor (`note-editor`, `Zotero.Notes` internals, `Zotero_Tabs`, `ZoteroContextPane`). Zinc has none of these. Five MenuManager targets are refused (`main/menubar/file` and `help`, `notesPane/*`, `main/tab`). |

Screenshots are in `%TEMP%\zn-plugins\shots\` (`<plugin>-table.png`, `-itemmenu.png`, `-itempane.png`, `-settings.png`, `app-settings-plugins.png`). The full record is in `report.json`.

## Known blockers

- **Zotero's own UI code.** Plugins that use Zotero's React components (`window.require("react")`, `components/virtualized-table`, `collectionTree.js`), the note editor (`note-editor`, `Zotero.Notes` internals) or `Zotero_Tabs`/`ZoteroContextPane` in depth cannot run. Zinc's UI is native GPUIX, not Zotero's DOM. better-notes is the main example.
- **Zinc's own UI is not plugin DOM.** A plugin can style or extend its own elements but not Zinc's item list, item pane fields or reader.
- **Reader.** Only `renderToolbar` and `renderTextSelectionPopup` are mapped. The PDF.js iframe (`reader._iframeWindow`), annotation sidebar hooks and reader context menus are missing.
- **Translation framework.** `Zotero.Translate`, `Zotero.Attachments`, `Zotero.Fulltext` and `HiddenBrowser` are not present. Lookups and retrieval features in the corpus plugins stop there.
- **No SQL.** `Zotero.DB.queryAsync` rejects, because Zinc's database is not Zotero's schema.
- **Notifier.** It only sees changes made through the plugin layer and Zinc's UI hooks, not sync or other clients.
- **Layout.** The DOM's CSS is a subset (flex, box model, colours, fonts). `calc()`, transforms, shadows, SVG, canvas, popups and iframes are not drawn.
- **Not isolated.** See [Isolation](#isolation-what-the-sandbox-is-and-is-not).

## Running the test

```
# once: a COPY of a library (never the real one) and the corpus
#   %TEMP%\zn-plugins\library.sqlite      %TEMP%\zn-plugin-corpus\<plugin>\
cd gpui-ui
bun test src/plugins                     # unit tests of the four layers and the assembled system
bun scripts/shot-plugins.tsx             # every corpus plugin, headless; or: bun scripts/shot-plugins.tsx linter
```

`shot-plugins.tsx` starts an in-process core on the library copy (port 23187, or a free one). It boots `<App/>` headlessly and runs each plugin through load, startup, exercising its UI, and shutdown. It prints one line per plugin and then the checks of the Settings > Plugins flow (install, disable, enable, uninstall).

## Next steps

1. Hide a section after the plugin calls `setEnabled(false)`, as Zotero does. This needs an `enabled` signal on `ItemPaneSection` and a way to keep calling `onItemChange` while the section is hidden.
2. Make `zotero://` links work: the protocol extensions plugins register (better-notes' `zotero://note`) are already collected in `Services.io.getProtocolHandler("zotero")`.
3. More reader events, through hooks in Zinc's reader: the sidebar annotation header and body, and annotation context menus.
4. More `MenuManager` targets: the other menubar menus (File, Help) and the reader and item-pane menus.
5. A file dialog for plugins (`FilePicker`) through Zinc's native dialog.
6. Real isolation if Zinc ever accepts plugins from unknown sources: a separate process or a ShadowRealm-style boundary, with the API proxied.
7. A stand-in for `VirtualizedTable` (a plain table over the DOM layer) would give actions-tags its Settings pane and help other toolkit-based plugins.
