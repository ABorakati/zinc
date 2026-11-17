# Zotero plugins in Zinc

Runs existing Zotero 7+ plugins (`.xpi` with `bootstrap.js`) inside Zinc as plain JavaScript. There is no WebAssembly and plugins are not compiled. A `Zotero.*` compatibility layer sits over Zinc's core. Plugin UI is built through a small DOM that draws onto GPUIX. Zotero's official plugin APIs are mapped onto Zinc's extension points (`src/registry.ts`, `src/reader/plugins.ts`).

Support is partial. Plugins that patch Zotero internals, use XPCOM in depth, or depend on Firefox-only behaviour (real XUL layout, `Services.wm` windows, the PDF.js reader iframe) will fail or degrade. Each folder records what it does not do.

`contract.ts` holds the shared types and constants. It contains no logic. Each part implements the signatures marked "implemented in `<folder>/`" and imports the other parts only through these types until integration.

## Layout

| Folder      | Owns                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Implements                                                                    |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------- |
| `loader/`   | `.xpi` unpack (zip) into `os.tmpdir()/zn-plugins/unpacked/<id>`; `manifest.json` (`applications.zotero` or `browser_specific_settings.zotero`: id, `strict_min_version`/`strict_max_version` against `ZOTERO_VERSION`); `prefs.js` defaults; the host (`PluginHostServices`: prefs store, Fluent `.ftl` registration, URI resolution, log); `bootstrap.js` evaluated in a `node:vm` context with the globals plugins expect (`Zotero`, `Services`, `ChromeUtils`, `Components`/`Cc`/`Ci` stubs, `IOUtils`, `PathUtils`, `console`; no `fetch` except through `Zotero.HTTP`); lifecycle `install`/`startup`/`onMainWindowLoad`/`onMainWindowUnload`/`shutdown`/`uninstall` with `{ id, version, rootURI }` and `BOOTSTRAP_REASON`; `Services.scriptloader.loadSubScript(rootURI + "x.js")`; chrome registration (`chrome.manifest`, `aomStartup.registerChrome`) as a URI mapping only. | `CreatePluginHost`, `LoadPlugin`, `RunLifecycle`                              |
| `zotero/`   | The `Zotero` object over the core's HTTP API (`host.request`): `Items`/`Item`, `Collections`, a `Search` subset, `Prefs` (over `host.prefs`), `Notifier`, `HTTP` (over `host.fetch`), `File`, `Utilities`, `Promise` helpers, `initializationPromise`/`uiReadyPromise`, `getMainWindow(s)`, `debug`/`log`, `Zotero.ftl`. Also the hidden `ZoteroInternals` the managers use (sync `Zotero.Item` from a list row, notifier firing).                                                                                                                         | `CreateZoteroGlobal`, `GetZoteroInternals`                                    |
| `dom/`      | A minimal `Document`/`Element`/`Node`/`Event` tree (HTML + XUL subset), the `window` object, an HTML/XHTML parser (`innerHTML`, `DOMParser`, pref-pane markup), `document.l10n` over `host.l10n`, and the Solid component that renders such a tree onto GPUIX host elements (`div`/`text`/`img`/`svg`/`input`, styles via `tw()`/`textStyle()` from `src/theme.ts`) and re-renders on `onMutation`.                                                                                                                                                       | `CreatePluginDocument`, `CreatePluginWindow`, `ParsePluginMarkup`, `RenderPluginDom` |
| `managers/` | `Zotero.ItemTreeManager` (columns), `Zotero.ItemPaneManager` (sections, info rows), `Zotero.MenuManager`, `Zotero.Reader.registerEventListener`, `Zotero.PreferencePanes`, mapped onto the registry. Adds the `RegistryExtensions` functions to `src/registry.ts` (item-list columns, item-pane sections, info rows, and `unregister*` for the existing points) and drops a plugin's registrations on shutdown.                                                                                                                                                | `InstallManagers`, `RegistryExtensions`                                      |

Integration (this folder's top level) puts the four together:

| File | What |
| --- | --- |
| `system.ts` | `createPluginSystem`: host, Zotero object, managers, DOM hooks, the main window, then load / start / stop / uninstall. Used by the app and by `scripts/shot-plugins.tsx`. |
| `window.ts` | `ZoteroPane`, `Zotero_Tabs`, `ZoteroContextPane` stand-ins on the main window, over `PluginUiHooks`. |
| `menus.ts` | Menu entries plugins put into the main window's DOM (`menu_ToolsPopup`, `zotero-itemmenu`, ...) turned into registry actions. |
| `extras.ts` | `Zotero.Plugins`, `Localization`, `Zotero.Notes` / `UIProperties` stubs, and the modules `zotero.mjs`, `concurrentCaller.mjs`, `filePicker.mjs`. |
| `app.tsx` (`app.web.tsx`) | Settings > Plugins (experimental) and the start of installed plugins from `src/start.tsx`, after the features. |
| `appHooks.ts` | `PluginUiHooks` over Zinc's store. |

The table shows `itemColumns()` (ids start with `PLUGIN_COLUMN_PREFIX`), the item pane shows `itemPaneSections()` through `renderPluginDom` and `infoRows()` in the Info section. `docs/developer-guide/zotero-plugins.md` has the state of each plugin of the test corpus.

## Startup order

```ts
const host = createPluginHost({ request, ui }); // loader/
const zotero = createZoteroGlobal(host); // zotero/
installManagers(zotero, host); // managers/
// the main window exists first, and Zotero's promises resolve: Zinc is already up when plugins start
setMainWindow(host, createPluginWindow(createPluginDocument({ kind: "xul" }), { Zotero: zotero, ZoteroPane /* ... */ }));
zoteroInternals(zotero).markReady("init");
zoteroInternals(zotero).markReady("ui"); // resolves Zotero.uiReadyPromise
for (const xpi of installed) {
	const p = await loadPlugin(xpi, { host, zotero }); // loader/: state "loaded" or "incompatible"
	if (p.state === "loaded") await runLifecycle(p, "startup", BOOTSTRAP_REASON.APP_STARTUP);
}
```

`startup` does not also run `onMainWindowLoad`: as in Zotero, that hook is for windows opened later, and plugins add themselves to the
windows already open from `startup` (make-it-red's `addToAllWindows`, the toolkit template's `getMainWindows().map(onMainWindowLoad)`).
`shutdown` runs `onMainWindowUnload` first only when Zinc quits (`APP_SHUTDOWN`).

Each folder exports its functions from `<folder>/index.ts`, named as the contract type in lowerCamelCase: `createPluginHost`, `loadPlugin`, `runLifecycle` (loader); `createZoteroGlobal`, `zoteroInternals` (zotero); `createPluginDocument`, `createPluginWindow`, `parsePluginMarkup`, `renderPluginDom` (dom); `installManagers` (managers). Declare them as `export const loadPlugin: LoadPlugin = ...` so the contract checks the signature.

One `Zotero` object and one host are shared by all plugins, as in Zotero. Each plugin gets its own sandbox.

## Rules

- Plugin code is third-party. Load it only from `os.tmpdir()/zn-plugin-corpus` (tests) or the app's installed-plugins folder. Run it only inside the sandbox globals: never expose `Bun`, `process`, `require` or `import()` to it, and never use the corpus folder as the working directory.
- Tests use only the library copy at `os.tmpdir()/zn-plugins/library.sqlite` and an in-process core on `TEST_CORE_PORT`. Never touch the user's real library, `~/Zotero`, or ports 23119/23120.
- Headless only: `createTestRoot` from `@gpuix/solid/testing`, as `scripts/shot-*.tsx` do.
- Bun only. Typecheck with `bun check` in `gpui-ui`. Format with `bun fmt <files>` from the worktree root.
