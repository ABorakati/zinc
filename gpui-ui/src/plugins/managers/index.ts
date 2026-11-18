// Zotero's official plugin APIs mapped onto Zinc's extension points (src/registry.ts, src/reader/plugins.ts). Partial: each file's header
// lists what its manager does not do. See ../README.md for the startup order.
import type { InstallManagers, ZoteroGlobal } from "../contract";
import { createItemPaneManager } from "./itemPane";
import { createItemTreeManager } from "./itemTree";
import { createMenuManager } from "./menu";
import { createPreferencePanes } from "./prefs";
import { createReaderEvents } from "./reader";
import { isObject, Registrations } from "./util";

export { setDomLayer, setInternalsAccessor } from "./bridge";

/** Put a manager on the Zotero object, merging into an object the zotero layer may already have made (Zotero.Reader, PreferencePanes). */
function attach(zotero: ZoteroGlobal, name: string, api: Record<string, unknown>) {
	if (isObject(zotero[name])) Object.assign(zotero[name], api);
	else zotero[name] = api;
}

export const installManagers: InstallManagers = (zotero, host) => {
	const regs = new Registrations();
	host.onPluginShutdown((pluginId) => regs.drop(pluginId));

	attach(zotero, "ItemTreeManager", createItemTreeManager(zotero, host, regs));
	attach(zotero, "ItemPaneManager", createItemPaneManager(zotero, host, regs));
	attach(zotero, "MenuManager", createMenuManager(zotero, host, regs));
	attach(zotero, "PreferencePanes", createPreferencePanes(host, regs));
	const events = createReaderEvents(zotero, host, regs);
	attach(zotero, "Reader", {
		registerEventListener: events.registerEventListener,
		unregisterEventListener: events.unregisterEventListener,
	});
	// Zinc's open readers. Accessors whose setter ignores writes: system.ts assigns the empty readerExtras() over Zotero.Reader after
	// the managers are installed, and that must not replace these.
	const reader = zotero.Reader as object;
	Object.defineProperty(reader, "_readers", { get: events.open, set() {}, enumerable: true, configurable: true });
	Object.defineProperty(reader, "getByTabID", { get: () => events.getByTabID, set() {}, enumerable: true, configurable: true });
};
