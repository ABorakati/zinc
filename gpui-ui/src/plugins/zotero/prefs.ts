// Zotero.Prefs over the host's pref store. Names follow Zotero: without `global` the key is under "extensions.zotero.", with it the
// name is taken as given ("extensions.<plugin>.<key>"). Plugin prefs thus live in the app's prefs under extensions.* keys.
import type { PluginHostServices, PrefValue } from "../contract";

const ZOTERO_BRANCH = "extensions.zotero.";

export function createPrefs(host: PluginHostServices) {
	const full = (name: string, global?: boolean) => (global ? name : ZOTERO_BRANCH + name);
	const observers = new Map<string, () => void>();
	let seq = 0;
	return {
		get: (name: string, global?: boolean): PrefValue | undefined => host.prefs.get(full(name, global)),
		set(name: string, value: PrefValue, global?: boolean): void {
			if (!["string", "number", "boolean"].includes(typeof value)) throw new TypeError(`Invalid pref value type for ${name}`);
			host.prefs.set(full(name, global), value);
		},
		clear: (name: string, global?: boolean): void => host.prefs.clear(full(name, global)),
		/** handler(value) after the pref changes; returns an id for unregisterObserver */
		registerObserver(name: string, handler: (value: PrefValue | undefined, name: string) => void, global?: boolean): string {
			const key = full(name, global);
			const id = `pref-observer-${++seq}`;
			const off = host.prefs.observe(key, (changed) => {
				if (changed !== key) return;
				try {
					handler(host.prefs.get(key), key);
				} catch (e) {
					host.log("error", `pref observer for ${key} threw: ${(e as Error)?.message ?? e}`);
				}
			});
			observers.set(id, off);
			return id;
		},
		unregisterObserver(id: string): void {
			observers.get(id)?.();
			observers.delete(id);
		},
	};
}
