// Zotero.ItemTreeManager: plugin columns in the item list. A column's dataProvider(item, dataKey) runs per painted cell on a
// Zotero.Item built from the list row, so it must stay cheap and synchronous (an async provider shows an empty cell).
// Not supported: renderCell (custom cell DOM), sorting (the server sorts), per-tree enable/disable lists, column-picker submenus.
import { registerItemColumn, unregisterItemColumn } from "../../registry";
import { PLUGIN_COLUMN_PREFIX, type PluginHostServices, type ZoteroGlobal } from "../contract";
import { internalsOf } from "./bridge";
import { isObject, ownerId, type Registrations } from "./util";

export function createItemTreeManager(zotero: ZoteroGlobal, host: PluginHostServices, regs: Registrations) {
	const ids = new Map<string, string>(); // full id -> plugin id

	function register(options: unknown): string | false {
		if (!isObject(options)) return false;
		const { pluginID, dataKey, label, dataProvider } = options;
		if (typeof pluginID !== "string" || typeof dataKey !== "string" || !dataKey) {
			host.log("warn", "ItemTreeManager.registerColumn: pluginID and dataKey are required", String(pluginID ?? ""));
			return false;
		}
		const id = `${PLUGIN_COLUMN_PREFIX}${pluginID}:${dataKey}`;
		const width = Number.parseFloat(String(options.width ?? options.minWidth ?? ""));
		registerItemColumn({
			id,
			pluginId: pluginID,
			label: typeof label === "string" && label ? label : dataKey,
			width: Number.isFinite(width) && width >= 28 ? Math.round(width) : undefined,
			value(row) {
				if (typeof dataProvider !== "function") return "";
				try {
					const v = dataProvider(internalsOf(zotero).itemFromRow(row), dataKey);
					// a promise (async dataProvider) cannot be awaited while painting
					return v == null || typeof (v as Promise<unknown>).then === "function" ? "" : String(v);
				} catch {
					return "";
				}
			},
		});
		ids.set(id, pluginID);
		regs.add(ownerId(host, pluginID, options), () => unregister(id));
		return id;
	}

	/** Accepts the id register returned, or the plain dataKey. */
	function unregister(key: string): boolean {
		const id = ids.has(key) ? key : [...ids.keys()].find((k) => k.endsWith(`:${key}`));
		if (!id) return false;
		ids.delete(id);
		unregisterItemColumn(id);
		return true;
	}

	return {
		registerColumn: register,
		registerColumns: (list: unknown) => (Array.isArray(list) ? list.map(register) : []),
		unregisterColumn: unregister,
		unregisterColumns: (list: unknown) => (Array.isArray(list) ? list.map((k) => unregister(String(k))) : []),
		getColumnKeys: () => [...ids.keys()],
	};
}
